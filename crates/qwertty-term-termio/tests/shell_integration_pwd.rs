//! A directory name must not be able to send terminal sequences through the working directory
//! report (OSC 7). Runs each shell that is installed, with its integration, in directories whose
//! names try to set the window title.

#![cfg(unix)]

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qwertty_term_termio::exec::{Command, CondvarWaker, Config, Exec, NullNotifier, WriterLoop};
use qwertty_term_termio::mailbox;
use qwertty_term_termio::shell_integration::{self, EnvMap, Shell, ShellIntegrationFeatures};
use qwertty_term_termio::size::{GridSize, ScreenSize};

/// Ends our OSC 7 early and sets the title, as real control bytes.
const RAW: &str = "raw\x07\x1b]2;INJECTED\x07end";
/// The same as text, for a shell that expands backslashes when it prints.
const ESCAPED: &str = r"escaped\a\e]2;INJECTED\aend";

const REPORT: &[u8] = b"\x1b]7;kitty-shell-cwd://";

fn find(shell: &str) -> Option<String> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        // Apple's bash 3.2 doesn't support automatic integration.
        .filter(|dir| shell != "bash" || !cfg!(target_os = "macos") || dir != Path::new("/bin"))
        .map(|dir| dir.join(shell))
        .find(|p| {
            p.metadata()
                .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        })
        .map(|p| p.to_string_lossy().into_owned())
}

struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Start `shell` in `cwd` and return its output up to the end of the first directory report.
fn first_report(shell: Shell, exe: &str, home: &Path, cwd: &Path) -> Vec<u8> {
    let mut env = EnvMap::from_pairs(std::env::vars().collect());
    // Keep the user's own startup files out of it. `login` resets `HOME` on macOS, so this uses
    // each shell's own setting.
    let home = home.to_str().unwrap();
    env.put("XDG_CONFIG_HOME", format!("{home}/.config"));
    env.put("ZDOTDIR", home);
    let mut command = vec![exe.to_string()];
    if shell == Shell::Bash {
        command.extend(["--noprofile".to_string(), "--norc".to_string()]);
    }
    shell_integration::setup_features(&mut env, ShellIntegrationFeatures::default(), true);
    let integration = shell_integration::setup(
        &shell_integration::resources_dir(),
        &Command::Direct(command),
        &mut env,
        Some(shell),
    )
    .expect("integration setup");

    let mut exec = Exec::init(Config {
        command: Some(integration.command),
        env: env.into_pairs(),
        working_directory: Some(cwd.to_str().unwrap().to_string()),
        ..Config::default()
    });
    exec.set_notifier(Arc::new(NullNotifier));
    exec.set_initial_size(
        GridSize {
            columns: 80,
            rows: 24,
        },
        ScreenSize {
            width: 800,
            height: 480,
        },
    );
    let output: Arc<Mutex<Vec<u8>>> = Arc::default();
    let td = exec
        .thread_enter({
            let output = Arc::clone(&output);
            Box::new(move |batch: &[u8]| output.lock().unwrap().extend_from_slice(batch))
        })
        .expect("start shell");
    let mut writer = WriterLoop::new(exec, td);
    let (waker, _wait) = CondvarWaker::new();
    let (_tx, rx) = mailbox::channel(waker);

    let start = Instant::now();
    let found = loop {
        writer.drain(&rx);
        writer.tick_timers();
        let out = output.lock().unwrap().clone();
        // Both names end in "end", so the report is complete once that has arrived.
        let report = out.windows(REPORT.len()).position(|w| w == REPORT);
        if let Some(at) = report
            && let Some(end) = out[at..].windows(4).position(|w| w == b"end\x07")
        {
            break Some(out[..at + end + 4].to_vec());
        }
        if start.elapsed() > Duration::from_secs(15) {
            break None;
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    writer.shutdown();
    found.unwrap_or_else(|| {
        panic!(
            "{exe} did not report its directory: {:?}",
            String::from_utf8_lossy(&output.lock().unwrap())
        )
    })
}

fn check(shell: Shell, name: &str) {
    let Some(exe) = find(name) else {
        eprintln!("skipping: {name} is not installed");
        return;
    };
    let root = TempDir(std::env::temp_dir().join(format!("qt-pwd-{}-{name}", std::process::id())));
    let home = root.0.join("home");
    std::fs::create_dir_all(home.join(".config/elvish")).unwrap();
    std::fs::write(
        home.join(".config/elvish/rc.elv"),
        "use qwertty-term-integration\n",
    )
    .unwrap();
    // An empty file stops zsh's new-user setup.
    std::fs::write(home.join(".zshrc"), "").unwrap();

    for (dir, reported) in [(RAW, "raw]2;INJECTEDend"), (ESCAPED, ESCAPED)] {
        let cwd = root.0.join(dir);
        std::fs::create_dir(&cwd).unwrap();
        let out = first_report(shell, &exe, &home, &cwd);
        let text = String::from_utf8_lossy(&out);
        assert!(
            !text.contains("\x1b]2;INJECTED"),
            "{name}: {dir:?} set the title: {text:?}"
        );
        assert!(
            text.ends_with(&format!("/{reported}\x07")),
            "{name}: {dir:?} was reported wrongly: {text:?}"
        );
    }
}

#[test]
fn zsh_directory_names_cannot_inject_sequences() {
    check(Shell::Zsh, "zsh");
}

#[test]
fn bash_directory_names_cannot_inject_sequences() {
    check(Shell::Bash, "bash");
}

/// The title comes from the prompt, which bash builds in a different way before 5.2. This covers
/// Apple's bash 3.2 as well, with the script sourced from a startup file.
#[test]
fn bash_directory_names_cannot_inject_sequences_through_the_title() {
    let script = Path::new(&shell_integration::resources_dir())
        .join("shell-integration/bash/qwertty-term.bash")
        .canonicalize()
        .unwrap();
    let mut shells: Vec<String> = find("bash").into_iter().collect();
    if Path::new("/bin/bash").exists() {
        shells.push("/bin/bash".into());
    }
    for (i, exe) in shells.iter().enumerate() {
        let root = std::env::temp_dir().join(format!("qt-title-{}-{i}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let root = TempDir(root.canonicalize().unwrap());
        // The system's own prompt can show the directory too, so replace it.
        let rc = root.0.join("rc");
        std::fs::write(&rc, format!("PS1='$ '\nsource '{}'\n", script.display())).unwrap();
        for (n, dir) in [RAW, "$(echo ran)\x1bend", "$(echo ran)end", "plain-end"]
            .iter()
            .enumerate()
        {
            let cwd = root.0.join(dir);
            std::fs::create_dir_all(&cwd).unwrap();
            // An interactive shell with its input at the end prints one prompt and exits.
            let output = std::process::Command::new(exe)
                .args(["--noprofile", "--rcfile"])
                .arg(&rc)
                .arg("-i")
                .current_dir(&cwd)
                .env("QWERTTY_TERM_SHELL_FEATURES", "title")
                .env("HOME", &root.0)
                .stdin(std::process::Stdio::null())
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&output.stderr);
            let title = text.rfind("\x1b]2;").map(|at| &text[at..]);
            let title = title.unwrap_or_else(|| panic!("{exe}: {dir:?} has no title: {text:?}"));
            assert!(!text.contains("\x1b]2;INJECTED"), "{exe}: {text:?}");
            let name = title.split('\x07').next().unwrap();
            assert!(name.ends_with("end"), "{exe}: {title:?}");
            if n == 1 {
                assert!(name.contains("$(echo ran)"), "{exe}: {title:?}");
            }
            if n > 1 {
                assert_eq!(name, format!("\x1b]2;~/{dir}"), "{exe}");
            }
        }
    }
}

#[test]
fn elvish_directory_names_cannot_inject_sequences() {
    check(Shell::Elvish, "elvish");
}
