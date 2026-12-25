//! The shell of a tab: a pty, a thread that reads its output, and one that writes its input. Needs
//! no GTK.

use std::fs::File;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use qwertty_term_termio::exec::{current_passwd, inherited_env};
use qwertty_term_termio::shell_integration::{self, EnvMap, ShellIntegrationFeatures};
use qwertty_term_termio::size::{GridSize, ScreenSize};
use qwertty_term_termio::{Command, Config, Subprocess};

/// How much output waits for the main loop, which takes it about 60 times a second. When it is
/// full, the program waits, as it does for any terminal that can't keep up.
const OUTPUT_LIMIT: usize = 512 * 1024;

/// How much input may wait for the program before the terminal's own replies are dropped. A program
/// that sends queries and never reads the answers would use memory without limit.
const REPLY_LIMIT: usize = 1024 * 1024;

/// Output on its way from the reader thread to the main loop.
#[derive(Default)]
struct Output {
    state: Mutex<OutputState>,
    /// Signalled when there is room again, or output isn't kept any more.
    room: Condvar,
}

#[derive(Default)]
struct OutputState {
    bytes: Vec<u8>,
    /// The program has exited, or closed the terminal.
    ended: bool,
    /// The tab is gone, so output isn't kept any more.
    closed: bool,
    /// The shell is gone too, so the reader should stop.
    stopped: bool,
}

impl Output {
    fn lock(&self) -> MutexGuard<'_, OutputState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn read_from(&self, mut source: impl Read) {
        let mut chunk = [0u8; 16 * 1024];
        while let Ok(n @ 1..) = source.read(&mut chunk) {
            let mut state = self
                .room
                .wait_while(self.lock(), |s| s.bytes.len() >= OUTPUT_LIMIT && !s.closed)
                .unwrap_or_else(PoisonError::into_inner);
            if state.stopped {
                return;
            }
            // Go on reading while the shell stops. On macOS, a program can't exit until what it
            // wrote has been read.
            if !state.closed {
                state.bytes.extend_from_slice(&chunk[..n]);
            }
        }
        self.lock().ended = true;
    }
}

/// The shell to start. Port of the choice in `Config.finalize` (`Config.zig:4875-4950` at
/// `44d45fd82`).
fn user_shell() -> String {
    // Port of `probableCliEnvironment` (`Config.zig:5418`).
    let from_terminal = std::env::var_os("TERM_PROGRAM").is_some_and(|v| !v.is_empty())
        || std::env::args_os().len() > 1;
    let variable = std::env::var("SHELL").ok().filter(|_| from_terminal);
    choose_shell(variable, current_passwd().shell)
}

/// `SHELL` comes first if we were started from a terminal. Started from the desktop, it is the shell
/// from when the user logged in, so the account decides. Unlike upstream, this skips a shell that
/// doesn't exist, because the tab would stay empty.
fn choose_shell(variable: Option<String>, account: Option<String>) -> String {
    let usable = |shell: &String| std::path::Path::new(shell).is_file();
    let mut shells = [variable, account].into_iter().flatten();
    shells.find(usable).unwrap_or_else(|| "sh".into())
}

/// How to start `shell`, with our script for it if there is one. Port of `Exec.zig:772-826` at
/// `44d45fd82`.
fn shell_config(shell: &str, env: Vec<(String, String)>) -> Config {
    let mut env = EnvMap::from_pairs(env);
    // Also for shells that load the script themselves.
    shell_integration::setup_features(&mut env, ShellIntegrationFeatures::default(), true);
    let command = Command::Direct(vec![shell.to_owned()]);
    let resources = shell_integration::resources_dir();
    let command = match shell_integration::setup(&resources, &command, &mut env, None) {
        // Without `exec`, `sh` would stay between us and the shell, which would then look like a
        // program running in the foreground (see `is_busy`).
        Some(integration) => match integration.command {
            Command::Shell(line) => {
                Command::Direct(vec!["/bin/sh".into(), "-c".into(), format!("exec {line}")])
            }
            direct => direct,
        },
        None => command,
    };
    Config {
        command: Some(command),
        env: env.into_pairs(),
        ..Config::default()
    }
}

/// A shell on a pty.
pub struct Pty {
    output: Arc<Output>,
    /// Input for the writer thread. It has its own thread because writing blocks while the program
    /// isn't reading, and the program may be waiting for us to take its output.
    input: Sender<Vec<u8>>,
    /// How many bytes of input are waiting.
    waiting: Arc<AtomicUsize>,
    subprocess: Subprocess,
}

impl Pty {
    /// Spawn the user's shell on a pty of `cols`×`rows` (`w`×`h` px). `None` if that fails (the
    /// caller falls back to a static banner so the window still shows real glyphs).
    ///
    /// `cwd` is the working directory the shell starts in (used by the tab
    /// host to inherit the active tab's pwd for a new tab, mirroring upstream's
    /// `working_directory` override in `Window.newTab` → `Tab.new`,
    /// `class/window.zig:434`). `None` inherits the launching process's cwd.
    pub fn spawn(cols: u16, rows: u16, w: u32, h: u32, cwd: Option<&str>) -> Option<Self> {
        // The shell gets exactly this environment, so start from our own.
        let (env, env_os) = inherited_env();
        let config = Config {
            env_os,
            working_directory: cwd.map(str::to_owned),
            ..shell_config(&user_shell(), env)
        };
        Self::start(config, cols, rows, w, h)
    }

    fn start(config: Config, cols: u16, rows: u16, w: u32, h: u32) -> Option<Self> {
        let mut subprocess = Subprocess::init(config);
        subprocess.resize(grid(cols, rows), screen(w, h)).ok()?;
        let master = File::from(subprocess.start().ok()?);
        let mut writer = master.try_clone().ok()?;

        let output = Arc::new(Output::default());
        let reader = Arc::clone(&output);
        std::thread::Builder::new()
            .name("qwertty-gtk-pty-reader".into())
            .spawn(move || reader.read_from(master))
            .ok()?;

        let (input, queue) = channel::<Vec<u8>>();
        let waiting = Arc::new(AtomicUsize::new(0));
        let written = Arc::clone(&waiting);
        std::thread::Builder::new()
            .name("qwertty-gtk-pty-writer".into())
            .spawn(move || {
                // An error means that the program is gone.
                while let Ok(bytes) = queue.recv()
                    && writer.write_all(&bytes).is_ok()
                {
                    written.fetch_sub(bytes.len(), Ordering::Relaxed);
                }
            })
            .ok()?;

        Some(Self {
            output,
            input,
            waiting,
            subprocess,
        })
    }

    /// Resize the pty to `cols`×`rows` (`w`×`h` px) via `TIOCSWINSZ`, so the
    /// child shell and its foreground program get a `SIGWINCH` and re-read the
    /// new window size. Best-effort: a resize error (e.g. the child already
    /// exited) is ignored. Mirrors the pty half of upstream's resize
    /// (`class/surface.zig:3419` → `io.resize`).
    pub fn resize(&mut self, cols: u16, rows: u16, w: u32, h: u32) {
        let _ = self.subprocess.resize(grid(cols, rows), screen(w, h));
    }

    /// The pty's current `(cols, rows)` per `TIOCGWINSZ`. Used by the resize
    /// smoke to prove a [`resize`](Self::resize) actually reached the kernel pty.
    pub fn winsize(&self) -> Option<(u16, u16)> {
        self.subprocess.size().map(|ws| (ws.cols, ws.rows))
    }

    /// Take the output that has arrived since the last call.
    pub fn drain(&self) -> Vec<u8> {
        let bytes = std::mem::take(&mut self.output.lock().bytes);
        self.output.room.notify_one();
        bytes
    }

    /// Send input from the user to the program. Returns at once.
    pub fn write(&self, bytes: &[u8]) {
        self.waiting.fetch_add(bytes.len(), Ordering::Relaxed);
        let _ = self.input.send(bytes.to_vec());
    }

    /// Send the terminal's answer to a query, unless the program has stopped reading them.
    pub fn reply(&self, bytes: &[u8]) {
        if !bytes.is_empty() && self.waiting.load(Ordering::Relaxed) < REPLY_LIMIT {
            self.write(bytes);
        }
    }

    /// Whether closing the tab would end a running program. `at_prompt` is what the shell's prompt
    /// marks say, or `None` if it sends none.
    ///
    /// Upstream asks whenever there are no marks (`needsConfirmQuit`, `Surface.zig:995` at
    /// `44d45fd82`). That would be every time for a shell without a script, such as `sh`, so this
    /// looks at whether something other than the shell is in the foreground.
    pub fn is_busy(&self, at_prompt: Option<bool>) -> bool {
        if self.output.lock().ended {
            return false;
        }
        match at_prompt {
            Some(at_prompt) => !at_prompt,
            None => self.subprocess.foreground_pid() != self.subprocess.child_pid(),
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        {
            let mut state = self.output.lock();
            state.closed = true;
            state.bytes = Vec::new();
        }
        self.output.room.notify_one();
        self.subprocess.stop();
        self.output.lock().stopped = true;
    }
}

fn grid(columns: u16, rows: u16) -> GridSize {
    GridSize { columns, rows }
}

fn screen(width: u32, height: u32) -> ScreenSize {
    ScreenSize { width, height }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use super::*;

    fn sh(script: &str) -> Pty {
        let config = Config {
            command: Some(Command::Direct(
                ["/bin/sh", "-c", script].map(String::from).to_vec(),
            )),
            env: std::env::vars().collect(),
            ..Config::default()
        };
        Pty::start(config, 80, 24, 800, 480).unwrap()
    }

    fn eventually(mut condition: impl FnMut() -> bool) -> bool {
        let start = Instant::now();
        while start.elapsed() < Duration::from_secs(30) {
            if condition() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    fn collect_until(pty: &Pty, end: &str) -> String {
        let mut seen = Vec::new();
        let found = eventually(|| {
            seen.extend(pty.drain());
            seen.windows(end.len()).any(|w| w == end.as_bytes())
        });
        let text = String::from_utf8_lossy(&seen).into_owned();
        assert!(found, "no {end:?} in {} bytes", text.len());
        text
    }

    /// Output that nobody takes stops at the limit, and none of it is lost.
    #[test]
    fn output_is_limited_and_complete() {
        let lines = 300_000;
        let pty = sh(&format!(
            "i=0; while [ $i -lt 30 ]; do head -c 100000 /dev/zero | tr '\\0' x; i=$((i+1)); done; \
             echo e''nd {lines}"
        ));
        assert!(eventually(|| pty.output.lock().bytes.len() >= OUTPUT_LIMIT));
        std::thread::sleep(Duration::from_millis(200));
        assert!(pty.output.lock().bytes.len() < OUTPUT_LIMIT + 16 * 1024);
        let text = collect_until(&pty, "end");
        assert_eq!(text.matches('x').count(), 3_000_000);
    }

    /// After the tab closes, output is still read, so that the shell can exit, but not kept.
    #[test]
    fn output_is_read_until_the_shell_stops() {
        let output = Output::default();
        output.lock().closed = true;
        let mut source = &[b'x'; 100_000][..];
        output.read_from(&mut source);
        assert!(source.is_empty());
        assert!(output.lock().bytes.is_empty());

        output.lock().stopped = true;
        let mut source = &[b'x'; 100_000][..];
        output.read_from(&mut source);
        assert!(!source.is_empty());
    }

    /// Input and output that are both larger than any buffer don't block each other, as when
    /// pasting into `cat`.
    #[test]
    fn large_input_does_not_block() {
        let pty = sh("stty raw -echo; echo rea''dy; head -c 3000000 | tr y x; echo e''nd");
        collect_until(&pty, "ready");
        pty.write(&vec![b'y'; 3_000_000]);
        let text = collect_until(&pty, "end");
        assert_eq!(text.matches('x').count(), 3_000_000);
        assert!(eventually(|| pty.waiting.load(Ordering::Relaxed) == 0));
    }

    /// A program that asks and never reads can't fill memory with the answers.
    #[test]
    fn replies_are_limited() {
        let pty = sh("stty raw -echo; echo rea''dy; sleep 100");
        collect_until(&pty, "ready");
        for _ in 0..3000 {
            pty.reply(&[b'x'; 1024]);
        }
        assert!(pty.waiting.load(Ordering::Relaxed) <= REPLY_LIMIT + 1024);
    }

    #[test]
    fn busy_follows_the_prompt_marks() {
        let pty = sh("sleep 100");
        assert!(pty.is_busy(Some(false)));
        assert!(!pty.is_busy(Some(true)));
        let pty = sh("exit");
        assert!(eventually(|| !pty.is_busy(Some(false))));
    }

    #[test]
    fn shell_choice() {
        let (bin, none) = (|| Some("/bin/sh".to_string()), || None);
        let missing = || Some("/no/such/shell".to_string());
        let env = || Some("/usr/bin/env".to_string());
        assert_eq!(choose_shell(env(), bin()), "/usr/bin/env");
        assert_eq!(choose_shell(none(), bin()), "/bin/sh");
        assert_eq!(choose_shell(missing(), bin()), "/bin/sh");
        assert_eq!(choose_shell(Some(String::new()), Some(String::new())), "sh");
        assert_eq!(choose_shell(none(), none()), "sh");
    }

    /// Every shell that is installed starts with our script and marks its prompt, and isn't busy
    /// while it waits there. `QWERTTY_TERM_TEST_SHELLS` names the shells that must be installed.
    #[test]
    fn shells_mark_their_prompts() {
        let required = std::env::var("QWERTTY_TERM_TEST_SHELLS").unwrap_or_default();
        let home = std::env::temp_dir().join(format!("qwertty-shells-{}", std::process::id()));
        std::fs::create_dir_all(&home).unwrap();
        // An empty one, so that zsh doesn't start its setup for new users.
        std::fs::write(home.join(".zshrc"), "").unwrap();
        // Elvish finds our script, but only loads it if the user says so.
        let elvish = home.join(".config/elvish");
        std::fs::create_dir_all(&elvish).unwrap();
        std::fs::write(elvish.join("rc.elv"), "use qwertty-term-integration\n").unwrap();
        let home_text = home.to_str().unwrap();
        for name in ["bash", "zsh", "fish", "nu", "elvish"] {
            let path = std::env::var_os("PATH").unwrap();
            let shell = std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                // Our script can't load in Apple's bash.
                .find(|p| p.is_file() && !(cfg!(target_os = "macos") && p.starts_with("/bin")));
            let Some(shell) = shell else {
                assert!(!required.contains(name), "{name} is not installed");
                eprintln!("skipping: {name} is not installed");
                continue;
            };
            let (mut env, _) = inherited_env();
            env.retain(|(k, _)| !k.starts_with("XDG_") && !k.starts_with("QWERTTY_TERM_"));
            env.retain(|(k, _)| k != "HOME" && k != "ZDOTDIR" && k != "HISTFILE");
            env.push(("HOME".into(), home_text.into()));
            let config = Config {
                // On macOS, `login` sets its own.
                env_override: vec![("HOME".into(), home_text.into())],
                working_directory: Some(home_text.into()),
                ..shell_config(shell.to_str().unwrap(), env)
            };
            let pty = Pty::start(config, 80, 24, 800, 480).unwrap();
            let mut engine = qwertty_term::engine::Engine::new(80, 24);
            let ready = eventually(|| {
                engine.write(&pty.drain());
                pty.reply(&engine.take_output());
                engine.cursor_is_at_prompt()
            });
            assert!(
                ready,
                "{name}: no prompt marks in {:?}",
                engine.plain_string()
            );
            if cfg!(target_os = "linux") {
                // Also without the marks, as in the moment before the first one.
                assert!(eventually(|| !pty.is_busy(None)), "{name} looks busy");
            }
        }
        let _ = std::fs::remove_dir_all(&home);
    }

    /// Without marks, a shell that waits for a command isn't busy, and one that runs something is.
    /// On macOS, `login` stands between us and the shell.
    #[cfg(target_os = "linux")]
    #[test]
    fn busy_follows_the_foreground_program() {
        let config = shell_config("/bin/sh", inherited_env().0);
        let pty = Pty::start(config, 80, 24, 800, 480).unwrap();
        pty.write(b"echo rea''dy\n");
        collect_until(&pty, "ready");
        assert!(eventually(|| !pty.is_busy(None)));
        pty.write(b"sleep 100\n");
        assert!(eventually(|| pty.is_busy(None)));
        pty.write(b"\x03");
        assert!(eventually(|| !pty.is_busy(None)));
    }
}
