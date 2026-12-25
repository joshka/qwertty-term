//! A symbol or icon may use the cell after it only if that cell is blank. Otherwise it
//! shrinks, so that it doesn't run into the next character.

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
    stream: Stream<TerminalHandler>,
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
        let grid = Grid::new(CodepointResolver::without_discovery(faces), metrics).expect("grid");
        let mut stream = Stream::new(TerminalHandler::new(
            Terminal::new(Options {
                cols: 6,
                rows: 1,
                ..Default::default()
            })
            .unwrap(),
        ));
        // Hide the cursor, so that only the text can differ.
        stream.feed(b"\x1b[?25l");
        Some(Screen {
            engine: Engine::with_backend_for_grid(backend, &grid).expect("engine"),
            grid,
            stream,
        })
    }

    /// Feed `text` and draw the rows that it changed. Returns the pixels, and how many
    /// columns of pixels in the second cell have ink.
    fn draw(&mut self, text: &str) -> (Vec<u8>, usize) {
        self.stream.feed(text.as_bytes());
        let snapshot = FullSnapshot::capture_tracking(&mut self.stream.handler.terminal, 0);
        self.engine
            .update_frame(&snapshot, &mut self.grid, FrameOptions::default());
        self.engine.sync_atlas(&self.grid).expect("sync atlas");
        let pixels = self.engine.draw_frame().expect("draw frame");
        let (w, _) = self.engine.screen_size();
        let cell = self.grid.metrics().cell_width as usize;
        let bg = pixels[(w - 1) * 4..w * 4].to_vec();
        let ink = (cell..2 * cell)
            .filter(|x| pixels.chunks_exact(w * 4).any(|r| r[x * 4..][..4] != bg))
            .count();
        (pixels, ink)
    }
}

/// An arrow, which has no constraint of its own, and an icon in the Nerd Fonts table.
/// Both are in the embedded fonts.
const SYMBOLS: [&str; 2] = ["\u{2194}", "\u{f015}"];

#[test]
fn a_symbol_uses_the_next_cell_only_if_it_is_blank() {
    for symbol in SYMBOLS {
        let Some(mut screen) = Screen::new() else {
            return;
        };
        let (_, alone) = screen.draw(symbol);
        assert!(alone > 2, "{symbol:?} alone: {alone}");
        // A no-break space is empty, but doesn't count as blank. The edge of the symbol
        // is smooth, which can take one column.
        let (_, before_text) = screen.draw(&format!("\r{symbol}\u{a0}"));
        assert!(before_text <= 1, "{symbol:?} before text: {before_text}");
    }
}

/// The symbol itself doesn't change here, only what is beside it.
#[test]
fn a_symbol_is_drawn_again_when_its_neighbor_changes() {
    for symbol in SYMBOLS {
        let (Some(mut screen), Some(mut fresh)) = (Screen::new(), Screen::new()) else {
            return;
        };
        let (wide, _) = screen.draw(symbol);
        let (narrow, _) = screen.draw("\x1b[1;2Hx");
        assert!(narrow == fresh.draw(&format!("{symbol}x")).0, "{symbol:?}");
        // Both sizes are cached now, and each must be found again.
        let (wide_again, _) = screen.draw("\x1b[1;2H ");
        assert!(wide_again == wide, "{symbol:?}");
        let (narrow_again, _) = screen.draw("\x1b[1;2Hx");
        assert!(narrow_again == narrow, "{symbol:?}");
    }
}
