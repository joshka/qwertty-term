//! Cells of several codepoints on fallback fonts: skin tones, joined emoji,
//! flags, variation selectors and accents must all reach the screen.

#![cfg(target_os = "macos")]

use qwertty_term_font::coretext::Face;
use qwertty_term_font::{CodepointResolver, Collection, Grid, Metrics};
use qwertty_term_renderer::engine::{Engine, FrameOptions};
use qwertty_term_renderer::metal::Metal;
use qwertty_term_renderer::snapshot::FullSnapshot;
use qwertty_term_vt::stream::{Stream, TerminalHandler};
use qwertty_term_vt::terminal::{Options, Terminal};

struct Screen {
    engine: Engine,
    grid: Grid,
    opts: FrameOptions,
}

impl Screen {
    fn new() -> Option<Screen> {
        let backend = match Metal::new() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("SKIP: no Metal device ({e})");
                return None;
            }
        };
        let face = Face::load_embedded(24.0).expect("embedded font");
        let metrics = Metrics::calc(face.face_metrics());
        let faces = Collection::new_with_default_fallbacks(face, 24.0).expect("fallbacks");
        let grid = Grid::new(CodepointResolver::new(faces), metrics).expect("grid");
        Some(Screen {
            engine: Engine::with_backend_for_grid(backend, &grid).expect("engine"),
            grid,
            opts: FrameOptions {
                cursor_blink_visible: false,
                ..FrameOptions::default()
            },
        })
    }

    /// Draw `text` on a fresh one-row terminal, with or without mode 2027.
    fn draw(&mut self, text: &str, clusters: bool) -> Vec<u8> {
        let mut stream = Stream::new(TerminalHandler::new(Terminal::new(Options {
            cols: 8,
            rows: 1,
            ..Default::default()
        })));
        // Hide the cursor, so that only the text can differ.
        stream.feed(b"\x1b[?25l");
        stream.feed(if clusters { b"\x1b[?2027h" } else { b"\x1b[?2027l" });
        stream.feed(text.as_bytes());
        let snapshot = FullSnapshot::capture(&stream.handler.terminal, 0);
        self.engine
            .update_frame(&snapshot, &mut self.grid, self.opts);
        self.engine.sync_atlas(&self.grid).expect("sync atlas");
        self.engine.draw_frame().expect("draw frame")
    }

    /// Whether any pixel from column `from` on differs from the background.
    fn has_ink_from(&self, pixels: &[u8], from: usize) -> bool {
        let (w, _) = self.engine.screen_size();
        let x0 = from * self.grid.metrics().cell_width as usize;
        let bg = &pixels[(w - 1) * 4..w * 4];
        pixels
            .chunks_exact(w * 4)
            .any(|row| row[x0 * 4..].chunks_exact(4).any(|p| p != bg))
    }
}

#[test]
fn every_part_of_a_cell_is_drawn() {
    let Some(mut screen) = Screen::new() else {
        return;
    };
    for (whole, first) in [
        ("👍🏽", "👍"),
        ("👨‍👩‍👧", "👨"),
        ("🇦🇺", "🇦"),
        ("❤\u{FE0F}", "❤\u{FE0E}"),
        // Accents on fonts other than the primary one: Devanagari and Thai.
        ("कि", "क"),
        ("ก้", "ก"),
    ] {
        let whole_px = screen.draw(whole, true);
        let first_px = screen.draw(first, true);
        assert!(whole_px != first_px, "{whole} looks like {first}");
        assert!(
            !screen.has_ink_from(&whole_px, 2),
            "{whole} is wider than two cells"
        );
    }
}

/// The run cache must tell apart the same codepoints in one cell and in several.
#[test]
fn clustering_changes_what_is_drawn() {
    let Some(mut screen) = Screen::new() else {
        return;
    };
    let family = "👨‍👩‍👧";
    let separate = screen.draw(family, false);
    let together = screen.draw(family, true);
    assert!(screen.has_ink_from(&separate, 2));
    assert!(!screen.has_ink_from(&together, 2));
}

/// Upstream draws U+FFFD for a cell that no font can draw.
#[test]
fn an_undrawable_cell_shows_the_replacement_character() {
    let Some(mut screen) = Screen::new() else {
        return;
    };
    // A noncharacter-adjacent private codepoint that no font has.
    let missing = screen.draw("e\u{10FFFD}\u{301}", true);
    let blank = screen.draw("e", true);
    assert!(missing != blank);
}
