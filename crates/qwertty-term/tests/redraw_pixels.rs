//! A pane that is only drawn when needed must always show what a pane shows
//! that is drawn in full every time.

#![cfg(target_os = "macos")]

use qwertty_term::engine::Engine;
use qwertty_term::redraw::{Overlay, Redraw, Shown};
use qwertty_term::selection::{
    DimColors, MatchColors, ScreenRange, SelectionColors, dim_window, tint_matches, tint_selection,
};
use qwertty_term_font::coretext::Face;
use qwertty_term_font::{CodepointResolver, Collection, Grid, Metrics};
use qwertty_term_renderer::engine::{Engine as RenderEngine, FrameOptions};
use qwertty_term_renderer::metal::Metal;
use qwertty_term_renderer::snapshot::{FullSnapshot, Preedit};
use qwertty_term_renderer::sync_output::Hold;
use qwertty_term_vt::color::Rgb;

const COLS: usize = 20;
const ROWS: usize = 6;

struct Pane {
    engine: Engine,
    render: RenderEngine,
    grid: Grid,
    shown: Shown,
    hold: Hold,
    pixels: Vec<u8>,
    draws: usize,
}

impl Pane {
    fn new() -> Option<Pane> {
        let backend = match Metal::new() {
            Ok(b) => b,
            Err(e) => {
                eprintln!("SKIP: no Metal device ({e})");
                return None;
            }
        };
        let face = Face::load_embedded(16.0).expect("embedded font");
        let metrics = Metrics::calc(face.face_metrics());
        let faces = Collection::new_with_default_fallbacks(face, 16.0).expect("fallbacks");
        let grid = Grid::new(CodepointResolver::new(faces), metrics).expect("grid");
        let mut engine = Engine::new(COLS, ROWS);
        engine.set_cell_size(metrics.cell_width, metrics.cell_height);
        Some(Pane {
            engine,
            render: RenderEngine::with_backend_for_grid(backend, &grid).expect("engine"),
            grid,
            shown: Shown::default(),
            hold: Hold::default(),
            pixels: Vec::new(),
            draws: 0,
        })
    }

    /// The same steps as `Surface::render` in the app, without a layer.
    fn draw(&mut self, overlay: Overlay, matches: &[ScreenRange], always: bool) {
        let now = std::time::Instant::now();
        let Some(revision) = self.engine.prepare_frame(&mut self.hold, now) else {
            return;
        };
        let redraw = if always {
            Redraw::Everything
        } else {
            self.shown.check(revision, &overlay)
        };
        if redraw == Redraw::No {
            return;
        }
        let range = self
            .engine
            .selection()
            .and_then(|(start, end, rect)| self.engine.screen_range(start, end, rect));
        let mut window = self
            .engine
            .snapshot_window_tracking(overlay.scrollback_offset);
        if let Some(range) = range {
            tint_selection(&mut window, range, overlay.selection_colors);
        }
        if let Some((_, current)) = overlay.search {
            tint_matches(&mut window, matches, current, overlay.match_colors);
        }
        if overlay.is_split && !overlay.focused {
            dim_window(&mut window, overlay.dim_colors);
        }
        let snapshot = FullSnapshot::from_window(window).with_preedit(overlay.preedit.clone());
        let opts = FrameOptions {
            focused: overlay.focused,
            hovered_cell: overlay.hovered_cell,
            osc8_links: overlay.link_osc8,
            force_full_rebuild: redraw == Redraw::Everything,
            ..FrameOptions::default()
        };
        self.render.update_frame(&snapshot, &mut self.grid, opts);
        self.render.sync_atlas(&self.grid).expect("sync atlas");
        self.pixels = self.render.draw_frame().expect("draw frame");
        self.shown.drawn(revision, overlay);
        self.draws += 1;
    }
}

fn overlay() -> Overlay {
    Overlay {
        scrollback_offset: 0,
        focused: true,
        is_split: false,
        hovered_cell: None,
        link_osc8: true,
        selection_colors: SelectionColors::Inverse,
        match_colors: MatchColors::default(),
        dim_colors: DimColors {
            fill: Rgb::new(0x18, 0x18, 0x18),
            overlay_alpha: 0.3,
            default_fg_fallback: Rgb::new(0xd8, 0xd8, 0xd8),
            default_bg_fallback: Rgb::new(0x18, 0x18, 0x18),
        },
        search: None,
        preedit: None,
    }
}

#[test]
fn a_pane_drawn_only_when_needed_is_never_stale() {
    let (Some(mut lazy), Some(mut eager)) = (Pane::new(), Pane::new()) else {
        return;
    };
    let output: [&[u8]; 16] = [
        b"plain text ",
        b"\r\n",
        b"\x1b[31;44mcolor\x1b[m ",
        b"\x1b[H",
        b"\x1b[3;5H",
        b"\x1b[2J",
        b"\x1b[K",
        b"\x1b[?25l",
        b"\x1b[?25h",
        b"\x1b[4 q",
        b"\x1b]8;;http://example.com\x07link\x1b]8;;\x07",
        b"\x1b]4;1;#12a456\x07",
        b"\x1b]11;#203040\x07",
        b"\x1b[?1049h",
        b"\x1b[?1049l",
        "👍🏽 界 ".as_bytes(),
    ];
    let mut overlay = overlay();
    let mut matches = Vec::new();
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut random = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 32) as usize % n
    };
    for step in 0..400 {
        let kind = random(16);
        let (a, b, c) = (random(COLS), random(ROWS), random(output.len()));
        match kind {
            // Nothing happens in many of the frames.
            0..3 => {}
            3 => overlay.preedit = Preedit::new(["", "n", "にほんご"][c % 3]),
            4..9 => {
                lazy.engine.write(output[c]);
                eager.engine.write(output[c]);
            }
            9 => overlay.focused = !overlay.focused,
            10 => overlay.is_split = !overlay.is_split,
            11 => overlay.hovered_cell = (c % 3 != 0).then_some((a, b)),
            12 => {
                overlay.scrollback_offset = c % 4;
            }
            13 => {
                for pane in [&mut lazy, &mut eager] {
                    match (pane.engine.pin_at(0, 0), pane.engine.pin_at(a, b)) {
                        (Some(start), Some(end)) if c % 3 != 0 => {
                            pane.engine.select(start, end, c % 2 == 0);
                        }
                        _ => pane.engine.clear_selection(),
                    }
                }
            }
            14 => {
                matches = (0..c % 3)
                    .map(|i| ScreenRange {
                        top_left: (i, b),
                        bottom_right: (i + 1, b),
                        rectangle: false,
                    })
                    .collect();
                overlay.search = Some((matches.len(), (!matches.is_empty()).then_some(0)));
                // The app sets `search_highlight_dirty` for a new needle.
                lazy.shown.forget();
            }
            // The pane is hidden, and seen again.
            _ => {
                lazy.render.release_gpu_resources().expect("release");
                lazy.shown.forget();
            }
        }
        lazy.draw(overlay.clone(), &matches, false);
        eager.draw(overlay.clone(), &matches, true);
        assert!(lazy.pixels == eager.pixels, "step {step}, kind {kind}");
    }
    assert_eq!(eager.draws, 400);
    assert!(lazy.draws < 330, "{} draws", lazy.draws);
}

/// What a second of an idle window with 20 panes costs, before and after.
/// `cargo test -p qwertty-term --release --test redraw_pixels -- --ignored --nocapture`
#[test]
#[ignore = "a measurement"]
fn idle_panes() {
    let mut panes: Vec<Pane> = (0..20).map_while(|_| Pane::new()).collect();
    for always in [true, false] {
        for pane in &mut panes {
            pane.engine.write(b"some text\r\n$ ");
            pane.draw(overlay(), &[], false);
            pane.draws = 0;
        }
        let start = std::time::Instant::now();
        for _ in 0..60 {
            for pane in &mut panes {
                pane.draw(overlay(), &[], always);
            }
        }
        let draws: usize = panes.iter().map(|p| p.draws).sum();
        let time = start.elapsed();
        eprintln!("always={always}: {draws} frames, {time:?} for 60 ticks");
    }
}
