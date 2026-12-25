//! The platform-free half of mouse selection + clipboard paste, factored out of
//! the GTK event handlers so it unit-tests without a running GTK/Xvfb loop.
//!
//! The pure functions here are:
//!
//! - [`pixel_to_cell`]: GLArea pixel → grid `(col, row)`. The GTK gesture
//!   handlers translate a pointer position into a cell here, then hand the cell
//!   to the reused [`qwertty_term::gesture::SelectionGesture`] +
//!   [`qwertty_term::engine::Engine`] selection API. Mirrors upstream's
//!   pixel→grid mapping in `class/surface.zig` (`cursorPosCallback` /
//!   `mouseButtonCallback` compute `x / cell_width`, `y / cell_height`); this
//!   host has no window padding yet, so it is a bare floor+clamp.
//!
//! - [`describe_paste`]: what to show before an unsafe paste.
//!
//! - [`Wheel`]: the scroll position, and what the wheel does.
//!
//! Paste encoding and safety (multiline / smuggled end sequence) reuse
//! [`qwertty_term::paste`] directly; the selection gestures reuse
//! [`qwertty_term::gesture`]; the menu model reuses
//! [`qwertty_term::context_menu`]. This module adds only the two mappings those
//! shared crates don't provide.

use qwertty_term::engine::Engine;
use qwertty_term::input::mouse::MouseContext;
use qwertty_term::scroll::{ScrollMultiplier, WheelOutcome, WheelState, decide};
use qwertty_term_input::key_mods::Mods;
use qwertty_term_input::mouse::{Action, Button};
use qwertty_term_input::mouse_encode::MouseEvent;

/// Map a GLArea pixel coordinate to a grid cell `(col, row)`, clamped into the
/// `cols` × `rows` grid. `cell_w`/`cell_h` are the cell metrics in the same
/// (device) pixel space as `x`/`y`. Negative inputs clamp to 0 (a pointer that
/// left the top/left edge during a drag still maps to the first cell).
///
/// Reduced port of the upstream pixel→grid math (`class/surface.zig`
/// `cursorPosCallback`): no left/top padding is wired into this host, so the
/// cell is simply `floor(x / cell_w)` clamped to `[0, cols-1]` (likewise for the
/// row). A zero cell size (never happens for a real font) is treated as one
/// pixel so this can't divide by zero.
pub fn pixel_to_cell(
    x: f64,
    y: f64,
    cell_w: usize,
    cell_h: usize,
    cols: usize,
    rows: usize,
) -> (usize, usize) {
    let cw = cell_w.max(1) as f64;
    let ch = cell_h.max(1) as f64;
    let col = if x <= 0.0 { 0 } else { (x / cw) as usize };
    let row = if y <= 0.0 { 0 } else { (y / ch) as usize };
    (
        col.min(cols.saturating_sub(1)),
        row.min(rows.saturating_sub(1)),
    )
}

/// What to tell the user before an unsafe paste: the number of lines, and the start of the text
/// with its control characters made visible.
pub fn describe_paste(text: &str) -> String {
    const LINES: usize = 5;
    const COLUMNS: usize = 80;
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let count = text.lines().count();
    let mut out = match count {
        1 => "Pasting it may run commands.".to_string(),
        _ => format!("It has {count} lines. Pasting it may run commands."),
    };
    out.push('\n');
    for line in text.lines().take(LINES) {
        out.push('\n');
        out.extend(line.chars().take(COLUMNS).map(|c| match c {
            '\t' => ' ',
            '\0'..='\x1f' => char::from_u32(0x2400 + c as u32).unwrap_or(' '),
            '\x7f'..='\u{9f}' => '\u{2421}',
            c => c,
        }));
        if line.chars().nth(COLUMNS).is_some() {
            out.push('\u{2026}');
        }
    }
    if count > LINES {
        out.push_str("\n\u{2026}");
    }
    out
}

/// Where a tab is scrolled to, and what is left of the last wheel movement.
#[derive(Default)]
pub struct Wheel {
    state: WheelState,
    /// How many rows above the bottom the view is.
    offset: usize,
    last_cell: Option<(i64, i64)>,
}

/// One wheel movement.
pub struct WheelEvent {
    /// Ticks of a wheel, or pixels of a touchpad. Positive is up.
    pub distance: f64,
    /// Whether it is from a touchpad.
    pub precise: bool,
    pub mods: Mods,
    /// Where the pointer is, in pixels.
    pub position: (f64, f64),
    /// The size of a cell in pixels.
    pub cell: (usize, usize),
}

impl Wheel {
    /// How many rows above the bottom the view is.
    pub fn offset(&self) -> usize {
        self.offset
    }

    /// Go back to the bottom, as typing and pasting do.
    pub fn reset(&mut self) {
        self.state = WheelState::default();
        self.offset = 0;
    }

    /// Keep showing the same rows after the history went from `before` rows to `after`.
    pub fn history_changed(&mut self, before: usize, after: usize) {
        if self.offset > 0 {
            self.offset = (self.offset + after.saturating_sub(before)).min(after);
        }
    }

    /// Scroll, or return the bytes for a program that handles the wheel itself. Port of
    /// `scrollCallback` (`Surface.zig:3678` at `44d45fd82`), without horizontal scrolling.
    pub fn scroll(&mut self, engine: &mut Engine, event: &WheelEvent) -> Vec<u8> {
        let (width, height) = (event.cell.0 as f64, event.cell.1 as f64);
        let speed = ScrollMultiplier::default();
        // `row_delta` rounds ticks up to whole ones, which is only right on macOS. So turn them
        // into pixels here.
        let pixels = if event.precise {
            event.distance
        } else {
            event.distance * height * speed.discrete
        };
        let rows = self.state.row_delta(pixels, true, height, speed);
        let mode = engine.mouse_event();
        let outcome = decide(
            rows,
            mode != MouseEvent::None,
            engine.alt_screen_active(),
            engine.mouse_alternate_scroll(),
        );
        match outcome {
            WheelOutcome::None => Vec::new(),
            WheelOutcome::Viewport { rows_up } => {
                let to = self.offset.saturating_add_signed(rows_up);
                self.offset = to.min(engine.scrollback_len());
                Vec::new()
            }
            WheelOutcome::AltScrollKeys { count, up } => {
                engine.clear_selection();
                let key: &[u8] = match (engine.key_encode_options().cursor_key_application, up) {
                    (true, true) => b"\x1bOA",
                    (true, false) => b"\x1bOB",
                    (false, true) => b"\x1b[A",
                    (false, false) => b"\x1b[B",
                };
                key.repeat(count)
            }
            WheelOutcome::Report { count, up } => {
                engine.clear_selection();
                let context = MouseContext {
                    event_mode: mode,
                    format: engine.mouse_format(),
                    screen_width: engine.cols() as f64 * width,
                    screen_height: engine.rows() as f64 * height,
                    cell_width: width,
                    cell_height: height,
                    any_button_pressed: false,
                };
                let button = if up { Button::Four } else { Button::Five };
                let mut report = || {
                    qwertty_term::input::mouse::encode(
                        Action::Press,
                        Some(button),
                        event.mods,
                        event.position.0 as f32,
                        event.position.1 as f32,
                        &context,
                        &mut self.last_cell,
                    )
                };
                (0..count).flat_map(|_| report()).collect()
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wheel(distance: f64) -> WheelEvent {
        WheelEvent {
            distance,
            precise: false,
            mods: Mods::default(),
            position: (25.0, 45.0),
            cell: (10, 20),
        }
    }

    #[test]
    fn wheel_scrolls_through_the_history() {
        let mut engine = Engine::new(20, 5);
        engine.write("line\r\n".repeat(20).as_bytes());
        let history = engine.scrollback_len();
        let mut state = Wheel::default();
        assert!(state.scroll(&mut engine, &wheel(1.0)).is_empty());
        assert_eq!(state.offset(), 3);
        // A high-resolution wheel sends parts of a tick, which add up.
        for _ in 0..6 {
            state.scroll(&mut engine, &wheel(-0.125));
        }
        assert_eq!(state.offset(), 1);
        state.scroll(&mut engine, &wheel(100.0));
        assert_eq!(state.offset(), history);
        state.scroll(&mut engine, &wheel(-100.0));
        assert_eq!(state.offset(), 0);
    }

    #[test]
    fn view_stays_in_place_when_output_arrives() {
        let mut state = Wheel::default();
        state.history_changed(10, 15);
        assert_eq!(state.offset(), 0);
        state.offset = 4;
        state.history_changed(15, 18);
        assert_eq!(state.offset(), 7);
        // The alternate screen has no history.
        state.history_changed(18, 0);
        assert_eq!(state.offset(), 0);
    }

    #[test]
    fn wheel_goes_to_the_program_that_wants_it() {
        let mut engine = Engine::new(20, 5);
        let mut state = Wheel::default();
        engine.write(b"\x1b[?1049h");
        assert_eq!(
            state.scroll(&mut engine, &wheel(1.0)),
            b"\x1b[A\x1b[A\x1b[A"
        );
        engine.write(b"\x1b[?1h");
        assert_eq!(
            state.scroll(&mut engine, &wheel(-1.0)),
            b"\x1bOB\x1bOB\x1bOB"
        );
        engine.write(b"\x1b[?1000h\x1b[?1006h");
        assert_eq!(
            state.scroll(&mut engine, &wheel(1.0)),
            b"\x1b[<64;3;3M".repeat(3)
        );
        assert_eq!(state.offset(), 0);
    }

    // ---- pixel_to_cell ----------------------------------------------------

    #[test]
    fn pixel_to_cell_maps_coordinates() {
        // 10px-wide, 20px-tall cells over an 80×24 grid.
        assert_eq!(pixel_to_cell(0.0, 0.0, 10, 20, 80, 24), (0, 0));
        // x=25 → col 2 (floor 2.5); y=45 → row 2 (floor 2.25).
        assert_eq!(pixel_to_cell(25.0, 45.0, 10, 20, 80, 24), (2, 2));
        // Exact cell boundary: x=30 → col 3, y=40 → row 2.
        assert_eq!(pixel_to_cell(30.0, 40.0, 10, 20, 80, 24), (3, 2));
    }

    #[test]
    fn pixel_to_cell_clamps_to_grid() {
        // Past the right/bottom edge → last col/row.
        assert_eq!(pixel_to_cell(10_000.0, 10_000.0, 10, 20, 80, 24), (79, 23));
        // Negative (pointer left the top-left during a drag) → first cell.
        assert_eq!(pixel_to_cell(-5.0, -5.0, 10, 20, 80, 24), (0, 0));
    }

    #[test]
    fn pixel_to_cell_zero_cell_size_is_safe() {
        // Never happens for a real font, but must not divide by zero.
        assert_eq!(pixel_to_cell(5.0, 5.0, 0, 0, 80, 24), (5, 5));
    }

    // ---- selection → text (reuses the app-crate Engine selection API) -----

    /// Drive the reused terminal [`Engine`](qwertty_term::engine::Engine)
    /// selection over known content and assert the extracted text — the same
    /// `select_screen_points` → `selection_string` path the GTK copy handler
    /// runs, with no GTK event injection.
    #[test]
    fn selection_extracts_expected_text() {
        let mut engine = qwertty_term::engine::Engine::new(20, 3);
        engine.write(b"hello world");
        // Select cols 0..=4 on row 0 → "hello".
        assert!(engine.select_screen_points((0, 0), (4, 0), false));
        assert_eq!(engine.selection_string().as_deref(), Some("hello"));
        // Extend the selection across the whole word run → "hello world".
        assert!(engine.select_screen_points((0, 0), (10, 0), false));
        assert_eq!(engine.selection_string().as_deref(), Some("hello world"));
        // Clearing drops the selection text.
        engine.clear_selection();
        assert_eq!(engine.selection_string(), None);
    }

    // ---- paste ------------------------------------------------------------

    #[test]
    fn paste_description_shows_what_is_hidden() {
        assert_eq!(
            describe_paste("ls\x1b[201~\rrm -rf x\r\n"),
            "It has 2 lines. Pasting it may run commands.\n\nls\u{241b}[201~\nrm -rf x"
        );
        assert_eq!(
            describe_paste("x\x1b[201~"),
            "Pasting it may run commands.\n\nx\u{241b}[201~"
        );
        let long = describe_paste(&"y".repeat(100).replace('y', "yes\n"));
        assert!(long.starts_with("It has 100 lines."));
        assert_eq!(long.lines().count(), 2 + 5 + 1);
        assert!(describe_paste(&"z".repeat(500)).ends_with("z\u{2026}"));
    }

    /// Prove the encoded paste bytes actually traverse the pty write side — the
    /// transport end of the copy/paste path, exercised against a real pty the
    /// same way the keyboard round-trip test does. The exact *bracketed* framing
    /// is asserted by the tests of [`qwertty_term::paste`];
    /// here we send the plain (unbracketed) encoding of a printable payload and
    /// read it back through the pty's line-discipline echo, so the assertion
    /// isn't confused by control-byte (`^[`) echo rendering.
    #[test]
    fn paste_bytes_reach_pty() {
        use qwertty_term_termio::pty::{Pty, Winsize};
        use std::io::{Read, Write};
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};

        let pty = Pty::open(Winsize::default()).expect("openpty");
        let (master, slave) = pty.into_parts();
        let master_read = master.try_clone().expect("clone master");
        let mut writer = std::fs::File::from(master);

        let buf = Arc::new(Mutex::new(Vec::<u8>::new()));
        let reader_buf = Arc::clone(&buf);
        let reader = std::thread::spawn(move || {
            let mut f = std::fs::File::from(master_read);
            let mut chunk = [0u8; 1024];
            loop {
                match f.read(&mut chunk) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => reader_buf.lock().unwrap().extend_from_slice(&chunk[..n]),
                }
            }
        });

        // Non-bracketed paste of a printable payload → raw bytes on the pty.
        let payload = qwertty_term::paste::encode("echo hi", false);
        assert_eq!(payload, b"echo hi".to_vec());
        writer.write_all(&payload).expect("write to pty");
        writer.flush().ok();

        let want = b"echo hi";
        let deadline = Instant::now() + Duration::from_secs(5);
        let found = loop {
            if buf.lock().unwrap().windows(want.len()).any(|w| w == want) {
                break true;
            }
            if Instant::now() >= deadline {
                break false;
            }
            std::thread::sleep(Duration::from_millis(20));
        };

        let got = buf.lock().unwrap().clone();
        drop(slave);
        let _ = reader.join();

        assert!(found, "pty did not carry the paste bytes (got {got:?})");
    }
}
