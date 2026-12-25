//! Perf sanity for run-based engine shaping.
//!
//! The reduced engine rebuilds every visible row every frame (full-redraw), so
//! run shaping happens per-frame. The shaped-run cache keeps steady-state cost
//! low: an unchanged row re-uses cached glyphs instead of re-shaping. This test
//! measures `update_frame` throughput over a filled grid and reports the cold
//! (first, cache-empty) vs warm (cached) per-frame cost, so a regression shows
//! up as a slow warm frame.
//!
//! It's a reporting test (asserts only a loose upper bound so CI doesn't flake
//! on a busy machine); the printed numbers are the evidence. Run with
//! `--release --nocapture` for meaningful figures.
//!
//! Skips (`SKIP:`) when no Metal device is present.
#![cfg(target_os = "macos")]

use std::time::Instant;

use qwertty_term_font::coretext::Face;
use qwertty_term_font::grid::Grid;
use qwertty_term_font::{CodepointResolver, Collection, Metrics};
use qwertty_term_renderer::engine::{Engine, FrameOptions};
use qwertty_term_renderer::metal::Metal;
use qwertty_term_renderer::snapshot::FullSnapshot;
use qwertty_term_vt::stream::{Stream, TerminalHandler};
use qwertty_term_vt::terminal::{Options, Terminal};

fn make_grid() -> (Grid, u32, u32) {
    let face = Face::load_embedded(16.0).expect("embedded");
    let metrics = Metrics::calc(face.face_metrics());
    let (cw, ch) = (metrics.cell_width, metrics.cell_height);
    let resolver = CodepointResolver::new(Collection::new(face));
    (Grid::new(resolver, metrics).expect("grid"), cw, ch)
}

#[test]
fn update_frame_throughput() {
    let backend = match Metal::new() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("SKIP: no Metal device ({e})");
            return;
        }
    };

    let (mut grid, cw, ch) = make_grid();

    // A busy 80x24 screen: a repeating mix of letters (runs), a couple of
    // ligature-ish operator pairs, and box-drawing sprites (run breaks).
    let cols = 80u16;
    let rows = 24u16;
    let term = Terminal::new(Options {
        cols,
        rows,
        ..Default::default()
    })
    .unwrap();
    let mut stream = Stream::new(TerminalHandler::new(term));
    for _ in 0..rows {
        // 80 columns of assorted content that segments into several runs.
        stream.feed(b"let x = foo->bar == baz != qux; ");
        stream.feed("\u{2500}\u{2500}\u{2500}\u{2500}".as_bytes()); // box drawing
        stream.feed(b"  end\r\n");
    }
    let term = stream.handler.terminal;
    let snapshot = FullSnapshot::capture(&term, 0);

    let mut engine = Engine::with_backend(backend, cw, ch).expect("engine");
    let opts = FrameOptions::default();

    // Cold frame (cache empty: every run shaped once).
    let t0 = Instant::now();
    engine.update_frame(&snapshot, &mut grid, opts);
    let cold = t0.elapsed();

    // Warm frames (cache populated: runs re-used, no re-shaping).
    const N: u32 = 200;
    let t1 = Instant::now();
    for _ in 0..N {
        engine.update_frame(&snapshot, &mut grid, opts);
    }
    let warm_total = t1.elapsed();
    let warm_each = warm_total / N;

    eprintln!(
        "update_frame throughput ({cols}x{rows}): cold {cold:?}, warm {warm_each:?}/frame \
         ({:.0} frames/s warm)",
        1.0 / warm_each.as_secs_f64()
    );

    // Loose ceiling so CI doesn't flake, but catches a gross regression: a warm
    // full-grid rebuild should be well under 10ms even in debug builds.
    assert!(
        warm_each.as_millis() < 50,
        "warm update_frame unexpectedly slow: {warm_each:?}/frame"
    );
}

/// Feed bytes through a `Stream`, returning the terminal.
fn feed(term: Terminal, bytes: &[u8]) -> Terminal {
    let mut stream = Stream::new(TerminalHandler::new(term));
    stream.feed(bytes);
    stream.handler.terminal
}

/// Fill a fresh terminal with a busy 80x24 grid of shaped content.
fn busy_term(cols: u16, rows: u16) -> Terminal {
    let term = Terminal::new(Options {
        cols,
        rows,
        ..Default::default()
    })
    .unwrap();
    let mut stream = Stream::new(TerminalHandler::new(term));
    for _ in 0..rows {
        stream.feed(b"let x = foo->bar == baz != qux; ");
        stream.feed("\u{2500}\u{2500}\u{2500}\u{2500}".as_bytes());
        stream.feed(b"  end\r\n");
    }
    stream.handler.terminal
}

/// The most common change is one row, such as the echo of a typed character. Only
/// that row may be rebuilt, and the row that the cursor left.
#[test]
fn one_changed_row_rebuilds_one_row() {
    let backend = match Metal::new() {
        Ok(b) => b,
        Err(e) => {
            eprintln!("SKIP: no Metal device ({e})");
            return;
        }
    };
    let (mut grid, cw, ch) = make_grid();
    let (cols, rows) = (80u16, 24u16);
    let mut engine = Engine::with_backend(backend, cw, ch).expect("engine");
    let mut term = busy_term(cols, rows);
    let mut rebuilt = |term: &mut Terminal, tracking: bool| {
        let snapshot = if tracking {
            FullSnapshot::capture_tracking(term, 0)
        } else {
            FullSnapshot::capture(term, 0)
        };
        let before = engine.rows_rebuilt();
        engine.update_frame(&snapshot, &mut grid, FrameOptions::default());
        engine.rows_rebuilt() - before
    };
    let all = u64::from(rows);
    assert_eq!(rebuilt(&mut term, true), all, "the first frame");
    assert_eq!(rebuilt(&mut term, true), 0, "nothing changed");
    for i in 0..2 * rows {
        let row = i % rows + 1;
        term = feed(term, format!("\x1b[{row};1Hchanged{i:03}").as_bytes());
        let n = rebuilt(&mut term, true);
        assert!((1..=2).contains(&n), "row {row}: {n} rows rebuilt");
        term = feed(term, b"x");
        assert_eq!(rebuilt(&mut term, true), 1, "row {row}");
    }
    term = feed(term, b"\x1b[2J");
    assert_eq!(rebuilt(&mut term, true), all, "every row changed");
    assert_eq!(rebuilt(&mut term, false), all, "a capture without tracking");
}
