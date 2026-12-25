//! The bash integration reports the exit status of each command (OSC 133;D), and leaves `$?` alone
//! for the prompt commands of the user. Runs each bash that is installed.

#![cfg(unix)]

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use qwertty_term_termio::shell_integration;

/// What an interactive bash prints for `(exit 3)` and `true`, with `prompt_command` set first and
/// the integration sourced `times` times.
fn run(bash: &str, prompt_command: &str, times: usize) -> String {
    let script = Path::new(&shell_integration::resources_dir())
        .join("shell-integration/bash/qwertty-term.bash")
        .canonicalize()
        .unwrap();
    let source = format!("source '{}'\n", script.display()).repeat(times);
    let rc = std::env::temp_dir().join(format!(
        "qt-status-{}-{:?}",
        std::process::id(),
        std::thread::current().id()
    ));
    std::fs::write(&rc, format!("PS1='$ '\n{prompt_command}\n{source}")).unwrap();
    let mut child = Command::new(bash)
        .args(["--noprofile", "--rcfile"])
        .arg(&rc)
        .arg("-i")
        .env("HOME", std::env::temp_dir())
        .env_remove("PROMPT_COMMAND")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    stdin.write_all(b"(exit 3)\ntrue\n").unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    std::fs::remove_file(&rc).unwrap();
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// The numbers after each `prefix`.
fn numbers(text: &str, prefix: &str) -> Vec<u32> {
    let digits = |s: &str| {
        s.chars()
            .take_while(char::is_ascii_digit)
            .collect::<String>()
    };
    text.split(prefix)
        .skip(1)
        .filter_map(|rest| digits(rest).parse().ok())
        .collect()
}

#[test]
fn bash_reports_the_status_of_each_command() {
    // The integration uses other hooks before 4.4. An array needs 5.1.
    let version = |bash: &str| {
        let out = Command::new(bash)
            .args(["-c", "echo $((BASH_VERSINFO[0] * 100 + BASH_VERSINFO[1]))"])
            .output()
            .ok()?;
        String::from_utf8(out.stdout)
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()
    };
    for bash in ["bash", "/bin/bash"] {
        let Some(version) = version(bash) else {
            eprintln!("skipping: {bash} is not installed");
            continue;
        };
        let mut cases = vec![
            "",
            r#"PROMPT_COMMAND='echo "user=$?"; false'"#,
            r#"PROMPT_COMMAND='echo "user=$?"; '"#,
        ];
        if version >= 501 {
            cases.push(r#"PROMPT_COMMAND=('echo "user=$?"; false' 'true')"#);
            cases.push(r#"declare -ax PROMPT_COMMAND=('echo "user=$?"; false')"#);
        }
        for case in cases {
            let out = run(bash, case, 1);
            // Before 4.4, bash-preexec also reports the status of the startup file.
            let statuses = numbers(&out, "\x1b]133;D;");
            assert!(statuses.ends_with(&[3, 0]), "{bash} {case}: {out:?}");
            if !case.is_empty() {
                let seen = numbers(&out, "user=");
                assert!(seen.ends_with(&[3, 0]), "{bash} {case}: {out:?}");
            }
            if version >= 404 {
                assert_eq!(statuses.len(), 2, "{bash} {case}: {out:?}");
                let twice = numbers(&run(bash, case, 2), "\x1b]133;D;");
                assert_eq!(twice, statuses, "{bash} {case}: sourced twice");
            }
        }
    }
}

/// `use` names the module of our script, and the wrappers work without any features set.
#[test]
fn nushell_loads_the_module() {
    let script = Path::new(&shell_integration::resources_dir())
        .join("shell-integration/nushell/vendor/autoload/qwertty-term.nu")
        .canonicalize()
        .unwrap();
    let mut env = shell_integration::EnvMap::new();
    let integration = shell_integration::setup(
        &shell_integration::resources_dir(),
        &qwertty_term_termio::exec::Command::Shell("nu".into()),
        &mut env,
        None,
    )
    .unwrap();
    let qwertty_term_termio::exec::Command::Shell(command) = integration.command else {
        panic!("not a shell command");
    };
    let import = command.split('\'').nth(1).unwrap();
    let output = Command::new("nu")
        .args(["--no-config-file", "--commands"])
        .arg(format!("source '{}'; {import}; ssh -V", script.display()))
        .env_remove("QWERTTY_TERM_SHELL_FEATURES")
        .output();
    let Ok(output) = output else {
        eprintln!("skipping: nu is not installed");
        return;
    };
    assert!(output.status.success(), "{output:?}");
}
