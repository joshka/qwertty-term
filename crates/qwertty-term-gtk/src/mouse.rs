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
//! Paste encoding and safety (multiline / smuggled end sequence) reuse
//! [`qwertty_term::paste`] directly; the selection gestures reuse
//! [`qwertty_term::gesture`]; the menu model reuses
//! [`qwertty_term::context_menu`]. This module adds only the two mappings those
//! shared crates don't provide.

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

#[cfg(test)]
mod tests {
    use super::*;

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
