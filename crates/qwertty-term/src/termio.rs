//! The app's binding to the real termio stack (`qwertty-term-termio`, M2 chunk E).
//!
//! Replaces the interim `portable-pty`-backed `pty.rs`. A [`TabIo`] owns the
//! [`Termio`] hub (the io-writer thread + the two-stage read pipeline + the
//! exit watcher) and the cloneable [`Writer`], plus a channel the io threads
//! push surface events (`child_exited` / `password_input`) onto for the main
//! pace tick to drain.
//!
//! # Threading (see `docs/analysis/termio-hub.md` §3)
//!
//! The tab's engine is shared as `Arc<Mutex<Engine>>`:
//!
//! * the **parse thread** (inside the hub) locks it and applies pty output —
//!   the upstream `processOutput`-under-`renderer_state.mutex` design;
//! * the **main pace tick** locks it to snapshot/render and to drain engine
//!   reply bytes back to the pty.
//!
//! The writer is the main thread (input/paste/mouse/replies), and its send
//! policy is **non-blocking**: [`Writer::send`] never blocks the run loop; a
//! full queue drops the chunk (unreachable in practice — see §3.4). The
//! blocking `send_with_unlock` backpressure path is deliberately unused because
//! the app never holds the engine lock while sending.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};

use qwertty_term_termio::exec::{Command, Config, Notifier, current_passwd, inherited_env};
use qwertty_term_termio::hub::{HubHandler, Termio, Writer};
use qwertty_term_termio::shell_integration::{self, EnvMap, ShellIntegrationFeatures};
use qwertty_term_termio::size::{CellSize, GridSize, ScreenSize, Size};

use crate::engine::Engine;
use crate::launch;

/// A surface event pushed from an io thread to the main pace tick.
#[derive(Debug, Clone, Copy)]
pub enum IoEvent {
    /// The child shell exited (`exit_code`, `runtime_ms`). The tab shows an
    /// exit banner / closes (matching the interim `PtySession::child_exited`
    /// behavior).
    ChildExited { exit_code: u32, runtime_ms: u64 },
    /// The foreground program entered (`true`) or left (`false`) password
    /// input (canonical && !echo). Surfaced as a title suffix / log for M2-E.
    PasswordInput(bool),
}

/// The app's per-tab IO: the hub handle, the writer, and the surface-event
/// receiver. Dropping this joins the io threads (via `Termio`'s `Drop`).
pub struct TabIo {
    termio: Termio,
    writer: Writer,
    events: Receiver<IoEvent>,
    /// Rate-limit counter for dropped-write warnings (a full queue is
    /// pathological; we warn at most occasionally, never per keystroke).
    dropped_writes: AtomicU64,
}

/// Forwards chunk-D `Notifier` callbacks (fired on the io-exit / io-writer
/// threads) into the main-thread event channel. The io threads cannot touch
/// the `Rc<RefCell>` controller directly, so everything crosses here.
struct ChannelNotifier {
    tx: Sender<IoEvent>,
}

impl Notifier for ChannelNotifier {
    fn child_exited(&self, exit_code: u32, runtime_ms: u64) {
        let _ = self.tx.send(IoEvent::ChildExited {
            exit_code,
            runtime_ms,
        });
    }
    fn password_input(&self, active: bool) {
        let _ = self.tx.send(IoEvent::PasswordInput(active));
    }
}

/// The writer-thread terminal-touching seam: on the hub's 1s sync-output
/// reset, force-clear mode 2026 on the shared engine so a wedged program can't
/// freeze rendering (`docs/analysis/termio-hub.md` §4).
struct EngineHandler {
    engine: Arc<Mutex<Engine>>,
}

impl HubHandler for EngineHandler {
    fn on_sync_reset(&mut self) {
        // Poison resilience (app-hardening): if the parse thread poisoned the
        // engine lock, this `if let Ok` simply skips the sync-reset rather than
        // panicking the writer thread — the surface is already dead and the main
        // thread's `Surface::engine` will observe the poison and banner the pane.
        if let Ok(mut e) = self.engine.lock() {
            e.reset_synchronized_output();
        }
    }
}

impl TabIo {
    /// Spawn a shell for `engine` at the given grid + cell size, optionally in
    /// `cwd`. The parse sink locks `engine` and applies pty output; the
    /// notifier + handler are wired to the shared engine / event channel.
    pub fn spawn(
        engine: Arc<Mutex<Engine>>,
        cols: u16,
        rows: u16,
        cell_width: u32,
        cell_height: u32,
        cwd: Option<&std::path::Path>,
    ) -> std::io::Result<TabIo> {
        let (tx, events) = channel();

        // TERM/COLORTERM are set by Exec; inherit cwd when it exists (matches the
        // interim path's `spawn_in_dir`). As upstream, this is a login shell. Only
        // those read `~/.zprofile` and the like, which often set the PATH, and an app
        // started from Finder has no useful PATH to inherit.
        let command = launch::choose_shell(
            std::env::var("SHELL").ok(),
            current_passwd().shell,
            launch::from_desktop(),
        )
        .map(Command::Shell);
        let working_directory = cwd
            .filter(|p| p.is_dir())
            .map(|p| p.to_string_lossy().into_owned());

        // Shell integration (M2 chunk G, `docs/analysis/shell-integration.md`):
        // OSC 133 prompt marks, OSC 7 cwd reporting, and (feature `cursor`,
        // on by default) the DECSCUSR bar-cursor-at-prompt all come from the
        // vendored scripts in `qwertty-term-termio/resources/shell-integration/`,
        // auto-sourced by mutating the child's env/command the same way
        // `Exec.Subprocess.init`'s `shell:` block does upstream. The shell is
        // told by the name of its program, as with upstream's `detect`.
        let (env, env_os) = inherited_env();
        let mut si_env = EnvMap::from_pairs(env);
        shell_integration::setup_features(&mut si_env, ShellIntegrationFeatures::default(), true);
        let command = command.map(|cmd| {
            match shell_integration::setup(
                &shell_integration::resources_dir(),
                &cmd,
                &mut si_env,
                None,
            ) {
                Some(integration) => integration.command,
                None => {
                    // Not a shell we have a script for (Apple's own bash can't
                    // load ours), or the scripts are missing: fall back to the
                    // unmodified command. QWERTTY_TERM_SHELL_FEATURES is still
                    // set above for anyone who sources the integration
                    // manually.
                    cmd
                }
            }
        });

        // Bench-lane override (`scripts/bench-vtebench.sh`): if
        // `QWERTTY_TERM_COMMAND` is set, spawn `/bin/sh -c <value>` instead of
        // the interactive `$SHELL`, skipping the zsh shell-integration
        // wrapping above (it targets interactive zsh, not one-shot commands).
        // Deliberately an env var rather than a config key to keep this diff
        // minimal — the app crate is owned by a sibling chunk.
        let command = match std::env::var("QWERTTY_TERM_COMMAND") {
            Ok(cmd) => Some(Command::Direct(vec!["/bin/sh".into(), "-c".into(), cmd])),
            Err(_) => command,
        };

        let config = Config {
            command,
            working_directory,
            // Inherit the full process environment (PATH, HOME, ...) as the
            // base; Exec overlays TERM/COLORTERM/GHOSTTY_* on top. Config's
            // default is an EMPTY env -- omitting this spawns a shell that
            // can't find `ls`/`git`/anything (field-found: oh-my-zsh init
            // spewing "command not found" and the shell dying, which closed
            // the tab and looked like an app crash). shell_integration::setup
            // has already layered ZDOTDIR/QWERTTY_TERM_SHELL_FEATURES/etc. on top
            // of this same base.
            env: si_env.into_pairs(),
            env_os,
            ..Config::default()
        };

        // Seed the pty winsize from the grid + cell metrics.
        let grid = GridSize {
            columns: cols,
            rows,
        };
        let screen = ScreenSize {
            width: u32::from(cols) * cell_width,
            height: u32::from(rows) * cell_height,
        };

        let notifier: Arc<dyn Notifier> = Arc::new(ChannelNotifier { tx });
        let exec = Termio::build_exec(config, grid, screen, notifier);

        // The parse sink: lock the shared engine, apply the batch. This runs on
        // the io-reader thread at line rate (§3.3).
        let sink: qwertty_term_termio::exec::Sink = {
            let engine = Arc::clone(&engine);
            Box::new(move |batch: &[u8]| {
                // Poison resilience (app-hardening): this closure runs on the
                // io-reader/parse thread. If a PRIOR batch's `e.write` panicked
                // (the field-observed cascade), the lock is poisoned and this
                // `if let Ok` skips applying further output rather than
                // re-panicking here. The main thread's `Surface::engine` recovers
                // the poisoned guard, marks the surface dead, and banners it — so
                // the crash degrades to one dead pane, never a dead app. Note the
                // panic that poisons the lock is the ORIGINAL bug; this path just
                // stops it from cascading across threads/tabs.
                if let Ok(mut e) = engine.lock() {
                    e.write(batch);
                }
            })
        };

        let handler = EngineHandler {
            engine: Arc::clone(&engine),
        };
        let termio = Termio::spawn(exec, sink, handler)?;
        let writer = termio.writer();

        Ok(TabIo {
            termio,
            writer,
            events,
            dropped_writes: AtomicU64::new(0),
        })
    }

    /// Queue bytes to the pty (input, paste, mouse reports, engine replies).
    /// Non-blocking; a full write queue drops the chunk with a rate-limited
    /// warning rather than blocking the run loop (§3.4).
    pub fn write(&self, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        if !self.writer.write(bytes) {
            // Full queue: the writer loop is a full ring behind (64 undrained
            // writes). Pathological and effectively unreachable — a human can't
            // outrun a 60Hz-draining loop. Warn occasionally, never per key.
            let n = self.dropped_writes.fetch_add(1, Ordering::Relaxed);
            if n.is_multiple_of(64) {
                eprintln!(
                    "qwertty-term: pty write queue full, dropped {} input chunk(s)",
                    n + 1
                );
            }
        }
    }

    /// Post a resize to the hub (coalesced 25ms). `cell_*` are the current cell
    /// pixel metrics so the hub can derive the pty winsize.
    pub fn resize(&self, cols: u16, rows: u16, cell_width: u32, cell_height: u32) {
        let size = Size {
            screen: ScreenSize {
                width: u32::from(cols) * cell_width,
                height: u32::from(rows) * cell_height,
            },
            cell: CellSize {
                width: cell_width,
                height: cell_height,
            },
            ..Default::default()
        };
        let _ = self.writer.resize(size);
    }

    /// Post a focus change (starts/stops the 200ms termios password poll).
    pub fn focus(&self, focused: bool) {
        let _ = self.writer.focus(focused);
    }

    /// Drain any pending surface events (child-exit / password) for the pace
    /// tick to act on. Returns them in arrival order.
    pub fn drain_events(&self) -> Vec<IoEvent> {
        self.events.try_iter().collect()
    }

    /// Explicitly tear down the io threads. Also happens on `Drop`.
    pub fn shutdown(&mut self) {
        self.termio.shutdown();
    }
}
