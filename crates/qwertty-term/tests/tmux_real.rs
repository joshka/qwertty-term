//! Integration test against a **real `tmux -CC`** — the coverage gap that let
//! tmux regressions reach manual testing instead of the suite.
//!
//! `smoke_tmux` (see `tmux_smoke.rs`) drives a *synthetic* control-mode server:
//! it proves our parser/Viewer/reconciler agree with bytes we hand-wrote. It
//! cannot catch a disagreement with what tmux actually emits, nor a break in the
//! live pty path. Every tmux bug found by hand so far lived in exactly that gap:
//! the DCS passthrough terminating on real UTF-8 payload bytes, and pane
//! terminals not being resized to the layout tmux reports (garbled panes).
//!
//! This test spawns a real `tmux -CC` on a real pty via [`TabIo`] — the same
//! spawn path the app uses — feeds its output through a real [`Engine`], and
//! drives the resulting notifications through a real [`TmuxSession`], writing
//! the session's commands back to the control pty. That is the app's whole pump
//! loop minus AppKit.
//!
//! It asserts the two invariants that make panes render correctly, which is
//! where both garbling bugs lived:
//!
//! 1. **tmux lays out at *our* control client's grid.** The session is created
//!    at a deliberately different size, so this proves we actively drive tmux
//!    (via `refresh-client -C`) rather than passively matching it.
//! 2. **Every pane terminal is sized to the pane rect tmux reports.** Checked
//!    for the initial window *and after a split*, which is where the reflow bug
//!    lived (only newly-created panes were being sized).
//!
//! It also fails on an unexpected control-session exit — the shape of the
//! DCS-break class of bug.
//!
//! Skipped (not failed) when tmux isn't installed, so it stays CI-portable, and
//! it cleans up its own socket so a run leaves nothing behind.

use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use qwertty_term::engine::Engine;
use qwertty_term::termio::TabIo;
use qwertty_term::tmux_session::TmuxSession;
use qwertty_term_vt::terminal::Colors;

const COLS: u16 = 80;
const ROWS: u16 = 24;
/// The session is created at a size deliberately *different* from our control
/// client's, so the test proves we actively drive tmux to our grid rather than
/// passively lucking into a match. A control client owns the window size; if
/// tmux keeps the session's own size instead, every pane terminal is sized to a
/// grid the UI never draws at — which is exactly what renders panes garbled.
const SESSION_COLS: u16 = 140;
const SESSION_ROWS: u16 = 40;
/// Cell pixel size handed to the pty; only the cols/rows matter to tmux.
const CELL_W: u32 = 10;
const CELL_H: u32 = 20;

fn tmux_available() -> bool {
    Command::new("tmux")
        .arg("-V")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Run a `tmux` CLI command against our private socket. We use `-S <path>`
/// rather than `-L <name>` so the socket lives at a path we chose and can
/// delete — `-L` leaves its socket file behind in tmux's shared tmp dir after
/// `kill-server`, which would litter one file per CI run.
fn tmux(sock: &std::path::Path, args: &[&str]) -> bool {
    Command::new("tmux")
        .arg("-S")
        .arg(sock)
        .args(args)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

/// Kill the server and remove its socket file, so a run leaves nothing behind.
fn cleanup(sock: &std::path::Path) {
    tmux(sock, &["kill-server"]);
    let _ = std::fs::remove_file(sock);
}

/// Pump engine → session → control-pty until `done` holds, or time out.
/// This mirrors the app's per-tick drain (`take_tmux_notifications` → `ingest`
/// → write `commands` back to the same pty; control mode is in-band).
fn pump_until(
    engine: &Arc<Mutex<Engine>>,
    io: &TabIo,
    session: &mut TmuxSession,
    secs: u64,
    mut done: impl FnMut(&TmuxSession) -> bool,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(secs);
    while Instant::now() < deadline {
        let notes = {
            let mut e = engine.lock().expect("engine lock");
            e.take_tmux_notifications()
        };
        if !notes.is_empty() {
            let update = session.ingest(notes);
            for cmd in &update.commands {
                io.write(cmd);
            }
            assert!(
                !update.exit,
                "tmux control session exited unexpectedly — the control stream \
                 broke (e.g. the DCS was terminated mid-session)"
            );
        }
        if done(session) {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

/// Every tracked pane's terminal must be sized to the pane rect tmux reports.
/// A mismatch is exactly what renders a pane garbled: its content wraps at the
/// terminal's width while the UI draws it at the layout's width.
fn assert_panes_match_layout(session: &TmuxSession, ctx: &str) {
    let viewer = session.viewer();
    let mut checked = 0;
    for w in viewer.windows() {
        for r in viewer.pane_rects(w.id) {
            let pane = viewer
                .pane(r.pane_id)
                .unwrap_or_else(|| panic!("{ctx}: pane %{} in layout but untracked", r.pane_id));
            let pages = &pane.terminal().screen().pages;
            assert_eq!(
                (pages.cols() as usize, pages.rows() as usize),
                (r.width, r.height),
                "{ctx}: pane %{} terminal is {}x{} but tmux's layout says {}x{}",
                r.pane_id,
                pages.cols(),
                pages.rows(),
                r.width,
                r.height,
            );
            checked += 1;
        }
    }
    assert!(checked > 0, "{ctx}: no panes to check");
}

/// tmux must lay the window out at *our* control client's grid. A control client
/// drives the window size; if tmux keeps the session's own size, the pane
/// terminals are sized to a grid the UI doesn't draw at (garbled panes).
fn assert_layout_matches_client_grid(session: &TmuxSession, ctx: &str) {
    let viewer = session.viewer();
    assert!(!viewer.windows().is_empty(), "{ctx}: no windows");
    for w in viewer.windows() {
        assert_eq!(
            (w.width, w.height),
            (COLS as usize, ROWS as usize),
            "{ctx}: tmux laid window @{} out at {}x{}, but our control client is \
             {COLS}x{ROWS} — tmux is not tracking the client size",
            w.id,
            w.width,
            w.height,
        );
    }
}

fn pane_count(session: &TmuxSession) -> usize {
    session.viewer().pane_count()
}

#[test]
fn real_tmux_panes_track_layout_across_split() {
    if !tmux_available() {
        eprintln!("skipping real-tmux test: tmux not installed");
        return;
    }
    let sock = std::env::temp_dir().join(format!("qwertty-it-{}.sock", std::process::id()));
    // Make sure we start clean and always tear the server down.
    cleanup(&sock);

    let image = sock.with_extension("image");
    std::fs::write(
        &image,
        "\x1b_Ga=T,f=24,s=1,v=1,i=1,c=4,r=2,q=2;/wAA\x1b\\\
         \x1b_Ga=f,i=1,f=24,s=1,v=1,z=300,q=2;AAD/\x1b\\\
         \x1b_Ga=a,i=1,r=1,z=300,s=3,q=2\x1b\\",
    )
    .expect("write the image");

    // Spawn a real `tmux -CC` through the app's own pty spawn path.
    // SAFETY: this test binary is single-threaded at this point (one #[test] in
    // this file), so no other thread can be reading the environment concurrently.
    unsafe {
        std::env::set_var(
            "QWERTTY_TERM_COMMAND",
            format!(
                "tmux -S {} -CC new-session -x {SESSION_COLS} -y {SESSION_ROWS}",
                sock.display()
            ),
        );
    }

    let engine = Arc::new(Mutex::new(Engine::new(COLS as usize, ROWS as usize)));
    let io = TabIo::spawn(Arc::clone(&engine), COLS, ROWS, CELL_W, CELL_H, None)
        .expect("spawn tmux -CC on a pty");
    let mut session = TmuxSession::new(Colors::default());
    // Declare our grid, exactly as the app does on the control-mode Enter. tmux
    // must lay out at this size, not the session's own.
    for cmd in session.set_client_size(COLS as usize, ROWS as usize) {
        io.write(&cmd);
    }

    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // 1. Come up: control mode must parse against *real* tmux bytes and the
        //    reconcile must produce a window with a pane that has content.
        let up = pump_until(&engine, &io, &mut session, 15, |s| {
            pane_count(s) >= 1
                && s.viewer()
                    .pane(0)
                    .map(|p| !p.terminal().plain_string().trim().is_empty())
                    .unwrap_or(false)
        });
        assert!(
            up,
            "real tmux -CC never reached a pane with content — the control-mode \
             path is broken against real tmux"
        );
        assert_layout_matches_client_grid(&session, "initial window");
        assert_panes_match_layout(&session, "initial window");

        // 2. Split: tmux re-lays-out, so the *existing* pane must be resized too,
        //    not just the new one. This is the reflow bug's exact shape.
        assert!(tmux(&sock, &["split-window", "-h"]), "split-window failed");
        let split = pump_until(&engine, &io, &mut session, 15, |s| pane_count(s) >= 2);
        assert!(split, "split never reconciled into a second pane");
        // Let the follow-up layout/capture traffic settle.
        pump_until(&engine, &io, &mut session, 2, |_| false);
        assert_panes_match_layout(&session, "after split-window -h");

        // 3. Window lifecycle: a *second* window (what Cmd-T redirects to), then
        //    closing it, must leave the first window alone and keep the session
        //    alive. Reported repro: "tmux -CC, Cmd+T, closed the second pane —
        //    BOTH closed, leaving an uncontrollable tmux -CC window".
        let first = session.viewer().windows()[0].id;
        assert!(tmux(&sock, &["new-window"]), "new-window failed");
        let two = pump_until(&engine, &io, &mut session, 15, |s| {
            s.viewer().windows().len() >= 2
        });
        assert!(two, "new-window never reconciled into a second window");

        let second = session
            .viewer()
            .windows()
            .iter()
            .map(|w| w.id)
            .find(|id| *id != first)
            .expect("a second window id");
        assert!(
            tmux(&sock, &["kill-window", "-t", &format!("@{second}")]),
            "kill-window failed"
        );
        let survived = pump_until(&engine, &io, &mut session, 15, |s| {
            s.viewer().windows().len() == 1
        });
        assert!(
            survived,
            "closing the second window left {} window(s), expected exactly 1 — \
             closing one window must not tear down the others",
            session.viewer().windows().len()
        );
        assert_eq!(
            session.viewer().windows()[0].id,
            first,
            "the surviving window should be the first one"
        );
        assert_panes_match_layout(&session, "after closing the second window");
        // `pump_until` fails if the session exits after all.
        pump_until(&engine, &io, &mut session, 1, |_| false);
        assert_eq!(pane_count(&session), 2, "the first window keeps its panes");

        // 4. A program in a pane shows an animated Kitty image, 4x2 cells large.
        let surface = session.surface_of(0).expect("a surface for pane 0");
        let show = format!("cat '{}'; sleep 60", image.display());
        assert!(
            tmux(&sock, &["respawn-pane", "-k", "-t", "%0", &show]),
            "respawn-pane failed"
        );
        let mut colors: Vec<Vec<u8>> = Vec::new();
        pump_until(&engine, &io, &mut session, 15, |_| true);
        let deadline = Instant::now() + Duration::from_secs(15);
        while colors.len() < 3 && Instant::now() < deadline {
            pump_until(&engine, &io, &mut session, 1, |_| true);
            session.prepare_pane(surface, CELL_W, CELL_H);
            let window = session.pane_terminal(surface).unwrap().snapshot_window(0);
            if let ([place], [image]) = (&window.kitty_placements[..], &window.kitty_images[..]) {
                assert_eq!(
                    (place.dest_width, place.dest_height),
                    (4 * CELL_W, 2 * CELL_H)
                );
                if colors.last().map(|c| &c[..]) != Some(&image.rgba[..]) {
                    colors.push(image.rgba.to_vec());
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let (red, blue) = (vec![255, 0, 0, 255], vec![0, 0, 255, 255]);
        assert_eq!(colors, [red.clone(), blue, red], "the animation's frames");

        // 5. A program in a pane copies text with OSC 52.
        let copy = r"printf '\033]52;c;aGVsbG8=\007'; sleep 60";
        assert!(
            tmux(&sock, &["respawn-pane", "-k", "-t", "%0", copy]),
            "respawn-pane failed"
        );
        let mut copied = None;
        let deadline = Instant::now() + Duration::from_secs(15);
        while copied.is_none() && Instant::now() < deadline {
            pump_until(&engine, &io, &mut session, 1, |_| true);
            copied = session.take_clipboard();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(copied.map(|(_, text)| text).as_deref(), Some("hello"));
    }));

    cleanup(&sock);
    let _ = std::fs::remove_file(&image);
    if let Err(e) = result {
        std::panic::resume_unwind(e);
    }
}
