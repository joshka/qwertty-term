//! Attaches the tmux viewer to a real tmux server, and compares every pane with what tmux itself
//! shows. Skipped if tmux isn't installed.
//!
//! The viewer's unit tests answer its commands by hand, so they can't tell what `capture-pane`
//! returns for a pane that is on its alternate screen, or has no history.

use std::io::{Read, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{Receiver, RecvTimeoutError, channel};
use std::time::{Duration, Instant};

use qwertty_term_vt::point::Tag;
use qwertty_term_vt::terminal::{Colors, ScreenKey};
use qwertty_term_vt::tmux::ControlParser;
use qwertty_term_vt::tmux::viewer::{Action, Viewer};

/// A private server, which is stopped when this is dropped.
struct Server(PathBuf);

impl Server {
    fn command(&self) -> Command {
        let mut command = Command::new("tmux");
        command.args(["-f", "/dev/null", "-S"]).arg(&self.0);
        command
    }

    fn run(&self, args: &[&str]) -> String {
        let output = self.command().args(args).output().unwrap();
        assert!(output.status.success(), "tmux {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    /// Wait until a pane shows some text.
    fn wait_for(&self, pane: &str, text: &str) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !self.run(&["capture-pane", "-p", "-t", pane]).contains(text) {
            assert!(Instant::now() < deadline, "{pane} never showed {text:?}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.command().arg("kill-server").output();
        let _ = std::fs::remove_file(&self.0);
    }
}

/// A control mode client that runs the viewer.
struct Client {
    child: Child,
    stdin: ChildStdin,
    output: Receiver<Vec<u8>>,
    parser: ControlParser,
    viewer: Viewer,
}

impl Client {
    fn attach(server: &Server) -> Self {
        let mut child = server
            .command()
            .args(["-C", "attach"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut stdout = child.stdout.take().unwrap();
        let (sender, output) = channel();
        std::thread::spawn(move || {
            let mut buffer = [0; 4096];
            while let Ok(n @ 1..) = stdout.read(&mut buffer) {
                if sender.send(buffer[..n].to_vec()).is_err() {
                    break;
                }
            }
        });
        Client {
            stdin: child.stdin.take().unwrap(),
            child,
            output,
            parser: ControlParser::new(),
            viewer: Viewer::new(Colors::default()),
        }
    }

    fn pump_until(&mut self, what: &str, done: impl Fn(&Viewer) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done(&self.viewer) {
            assert!(Instant::now() < deadline, "timed out: {what}");
            let bytes = match self.output.recv_timeout(Duration::from_millis(100)) {
                Ok(bytes) => bytes,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => panic!("tmux exited: {what}"),
            };
            for byte in bytes {
                let Some(notification) = self.parser.put(byte).unwrap() else {
                    continue;
                };
                for action in self.viewer.next(notification) {
                    match action {
                        Action::Command(command) => self.stdin.write_all(&command).unwrap(),
                        Action::Exit => panic!("the viewer gave up: {what}"),
                        Action::WindowsChanged | Action::ActiveWindow(_) => {}
                    }
                }
            }
        }
    }

    /// Compare a pane's text and cursor with tmux's.
    #[track_caller]
    fn assert_same(&self, server: &Server, id: usize) {
        let target = format!("%{id}");
        let terminal = self.viewer.pane(id).unwrap().terminal();
        let screen = terminal.screen();
        let expected = server.run(&["capture-pane", "-p", "-t", &target]);
        assert_eq!(
            screen.dump_string(Tag::Active, false).trim_end(),
            expected.trim_end(),
            "pane {id}"
        );
        let format = "#{cursor_x} #{cursor_y} #{history_size}";
        assert_eq!(
            format!(
                "{} {} {}",
                screen.cursor().x,
                screen.cursor().y,
                terminal.scrollback_len()
            ),
            server
                .run(&["display-message", "-p", "-t", &target, format])
                .trim_end(),
            "cursor and history of pane {id}"
        );
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn attached_panes_match_tmux() {
    if Command::new("tmux").arg("-V").output().is_err() {
        eprintln!("skipped: tmux isn't installed");
        return;
    }
    // A Unix socket's path must be short.
    let name = format!("qwertty-attach-{}.sock", std::process::id());
    let server = Server(std::env::temp_dir().join(name));

    let history = "i=1; while [ $i -le 60 ]; do echo line $i; i=$((i+1)); done; printf 'ready> '";
    let short = "printf 'first\\nsecond\\n\\033[31mthird'";
    let editor = "printf 'one\\ntwo\\n$ vim'; printf '\\033[?1049h\\033[Heditor\\n\\nfoot'; \
                  read x; printf '\\033[?1049l'";
    let new = |args: &[&str], script: &str| {
        let script = format!("{script}; exec cat");
        server.run(&[args, &["sh", "-c", &script]].concat());
    };
    new(&["new-session", "-d", "-x", "80", "-y", "24"], history);
    new(&["split-window", "-d"], short);
    // In another window, so not the current one.
    new(&["new-window", "-d"], editor);
    server.wait_for("%0", "ready>");
    server.wait_for("%1", "third");
    server.wait_for("%2", "foot");

    let mut client = Client::attach(&server);
    client.pump_until("attaching", |v| {
        v.pane_count() == 3 && (0..3).all(|id| v.pane(id).unwrap().state().is_some())
    });
    for id in 0..3 {
        client.assert_same(&server, id);
    }
    let active_key = |v: &Viewer| v.pane(2).unwrap().terminal().screens.active_key();
    assert_eq!(active_key(&client.viewer), ScreenKey::Alternate);

    // Leaving the alternate screen shows the one from before the client attached.
    server.run(&["send-keys", "-t", "%2", "Enter"]);
    server.wait_for("%2", "$ vim");
    client.pump_until("leaving the alternate screen", |v| {
        active_key(v) == ScreenKey::Primary
    });
    client.assert_same(&server, 2);
}
