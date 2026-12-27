//! Per-surface terminal render state — the platform-free core the GTK GLArea
//! drives each frame.
//!
//! Owns the vt [`Terminal`] (fed VT bytes), the font [`Grid`] (shape +
//! rasterize), and the [`Engine<OpenGL>`] that renders the terminal into the
//! GLArea's framebuffer via the on-screen present seam
//! ([`Engine::draw_and_present`] → [`OpenGL::present`]). This is the Linux
//! analog of the core the macOS host owns; it mirrors the pieces upstream
//! initializes lazily on a surface's first resize (`class/surface.zig:3419`,
//! so the terminal gets correct initial dimensions) and draws in `glareaRender`
//! (`class/surface.zig:3347`).
//!
//! A live [`Terminal`] is fed either directly (the headless text smoke feeds
//! known bytes) or from a pty running the user's shell ([`crate::pty::Pty::spawn`], the
//! interactive path).

use crate::mouse::{Wheel, WheelEvent};
use qwertty_term::engine::Engine as TermEngine;
use qwertty_term::selection::{SelectionColors, tint_selection};
use qwertty_term_font::grid::Grid;
use qwertty_term_font::{CodepointResolver, Collection, Metrics};
use qwertty_term_renderer::engine::{Engine, FrameOptions};
use qwertty_term_renderer::opengl::OpenGL;
use qwertty_term_renderer::snapshot::FullSnapshot;

/// The `(cols, rows)` grid that fits a `width_px × height_px` GLArea with
/// `cell_w × cell_h` cells (reduced cut: no window padding). Always at least
/// 1×1 so a zero-size GLArea still yields a valid grid. Shared by
/// [`SurfaceState::new`] and [`SurfaceState::resize`] so init and re-grid can
/// never drift apart.
fn grid_dims(width_px: i32, height_px: i32, cell_w: usize, cell_h: usize) -> (usize, usize) {
    let cols = (width_px.max(1) as usize / cell_w.max(1)).max(1);
    let rows = (height_px.max(1) as usize / cell_h.max(1)).max(1);
    (cols, rows)
}

/// The built-in fonts, as no font settings are read here yet.
fn load_grid(font_size: f64) -> Option<Grid> {
    let collection = Collection::load(None, font_size).ok()?;
    let metrics = Metrics::calc(collection.primary().face_metrics());
    Grid::new(CodepointResolver::new(collection), metrics).ok()
}

/// The per-surface renderer core: GPU engine + font grid + the terminal
/// [`TermEngine`], sized to the GLArea.
///
/// The vt terminal is the macOS app crate's [`qwertty_term::engine::Engine`]
/// wrapper (not the raw vt [`Stream`](qwertty_term_vt::stream::Stream)) so the
/// GTK host reuses its whole platform-free selection surface: `select_*` /
/// `screen_range` / `selection_string` / `bracketed_paste`, and the
/// `snapshot_window` → [`tint_selection`] → [`FullSnapshot::from_window`] render
/// path that draws highlighted selected cells (the same path the macOS view
/// uses — `qwertty-term/src/app.rs:765-798`). This is the reuse the P4 selection
/// slice is built on.
pub struct SurfaceState {
    /// The GPU renderer (`Engine<OpenGL>`), renamed from `engine` so it doesn't
    /// collide with the terminal [`TermEngine`].
    renderer: Engine<OpenGL>,
    grid: Grid,
    /// The terminal + selection state (app-crate wrapper over the vt terminal).
    engine: TermEngine,
    cols: usize,
    rows: usize,
    cell_w: usize,
    cell_h: usize,
    /// Whether the shell has marked a prompt (OSC 133), so that the marks can be relied on.
    prompt_seen: bool,
    /// The scroll position.
    pub wheel: Wheel,
}

impl SurfaceState {
    /// Lazily initialize the per-surface core once the GLArea has a real pixel
    /// size, over the **GTK-owned, already-current** GL context `gl` (the
    /// context GTK made current for `realize`/`render`). Mirrors upstream's
    /// lazy surface init on first resize (`class/surface.zig:3419`).
    ///
    /// `gl` is consumed by the [`OpenGL`] backend ([`OpenGL::from_glow`]); the
    /// caller keeps its own `glow::Context` for direct GL (querying the draw
    /// framebuffer, readback). Returns `None` if the font substrate or the GL
    /// engine can't be built (treated as "not yet initialized" by the caller).
    pub fn new(gl: glow::Context, width_px: i32, height_px: i32, font_size: f64) -> Option<Self> {
        let grid = load_grid(font_size)?;
        let (cell_w, cell_h) = {
            let m = grid.metrics();
            (m.cell_width as usize, m.cell_height as usize)
        };
        // Grid dims from the GLArea size and cell metrics (reduced cut: no
        // window padding). At least 1×1 so a zero-size GLArea still builds.
        let (cols, rows) = grid_dims(width_px, height_px, cell_w, cell_h);

        let backend = OpenGL::from_glow(gl);
        let renderer = Engine::with_backend_for_grid(backend, &grid).ok()?;

        let mut engine = TermEngine::new(cols, rows);
        engine.set_cell_size(cell_w as u32, cell_h as u32);

        Some(Self {
            renderer,
            grid,
            engine,
            cols,
            rows,
            cell_w,
            cell_h,
            prompt_seen: false,
            wheel: Wheel::default(),
        })
    }

    /// Grid columns/rows.
    pub fn grid_size(&self) -> (usize, usize) {
        (self.cols, self.rows)
    }

    /// Cell width/height in pixels.
    pub fn cell_size(&self) -> (usize, usize) {
        (self.cell_w, self.cell_h)
    }

    /// Re-grid this surface for a new GLArea pixel size. Recomputes cols/rows
    /// from the cached cell metrics; when they change it re-grids the terminal
    /// [`TermEngine`] (which reflows the screen) and updates the stored dims,
    /// returning the new `(cols, rows)` so the caller can `TIOCSWINSZ` the pty.
    /// Returns `None` (no work) when the size maps to the same grid.
    ///
    /// The render engine is *not* touched here: its next
    /// [`render`](Self::render) rebuilds from a snapshot at the new dims, and
    /// [`Engine::update_frame`] detects the grid-size change and resizes both
    /// its CPU contents and the on-screen target FBO
    /// (`qwertty-term-renderer/src/engine.rs:436` + `:1489`) — so a plain
    /// re-grid + repaint is all the host must do.
    ///
    /// Mirrors upstream `glareaResize` → `Surface.resize` (re-grid + pty resize,
    /// `class/surface.zig:3419`) and the macOS host's reflow
    /// (`qwertty-term/src/app.rs:472`).
    pub fn resize(&mut self, width_px: i32, height_px: i32) -> Option<(usize, usize)> {
        let (cols, rows) = grid_dims(width_px, height_px, self.cell_w, self.cell_h);
        if cols == self.cols && rows == self.rows {
            return None;
        }
        self.cols = cols;
        self.rows = rows;
        self.engine.resize(cols, rows);
        Some((cols, rows))
    }

    /// The terminal engine (selection queries, `bracketed_paste`, …).
    pub fn engine(&self) -> &TermEngine {
        &self.engine
    }

    /// The terminal engine, mutably (drive the selection: `select_screen_points`,
    /// `clear_selection`, …).
    pub fn engine_mut(&mut self) -> &mut TermEngine {
        &mut self.engine
    }

    /// Feed raw pty/VT bytes into the terminal. Returns whether anything was
    /// fed (so the caller can `queue_render` only on change).
    pub fn feed(&mut self, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let history = self.engine.scrollback_len();
        self.engine.write(bytes);
        self.wheel
            .history_changed(history, self.engine.scrollback_len());
        self.prompt_seen |= self.engine.cursor_is_at_prompt();
        true
    }

    /// Handle a wheel movement. Returns the bytes for the program, if it handles the wheel.
    pub fn scroll(&mut self, event: &WheelEvent) -> Vec<u8> {
        self.wheel.scroll(&mut self.engine, event)
    }

    /// What the shell's prompt marks say: whether it is at a prompt, or `None` if it has none.
    pub fn at_prompt(&self) -> Option<bool> {
        self.prompt_seen.then(|| self.engine.cursor_is_at_prompt())
    }

    /// Drain any reply bytes the terminal queued in response to fed input
    /// (DA/DSR/CPR/DECRQSS/…), destined for the pty master. The interactive
    /// path writes these back so query-driven programs (vim, tmux) work.
    pub fn take_pty_replies(&mut self) -> Vec<u8> {
        self.engine.take_output()
    }

    /// Capture the live screen, rebuild this frame's GPU buffers + atlas, and
    /// **present** it into the host default framebuffer `dst` (the GLArea's FBO,
    /// bound + current on the GTK render thread). Port of the render seam
    /// (`glareaRender` → `drawFrame` → `present`).
    ///
    /// `dst` is the framebuffer the present blit targets (the GLArea binds a
    /// fresh FBO before each `render`; the caller passes the current
    /// `GL_DRAW_FRAMEBUFFER_BINDING`). Must run with that framebuffer bound and
    /// the GL context current.
    pub fn render(&mut self, dst: Option<glow::NativeFramebuffer>) -> Result<(), String> {
        // Resolve the selection range first (immutable borrow), then take the
        // window snapshot and overlay the selection tint CPU-side before wrapping
        // it in a `FullSnapshot` — the exact render path the macOS view runs
        // (`qwertty-term/src/app.rs:765-798`).
        let range = self
            .engine
            .selection()
            .and_then(|(start, end, rect)| self.engine.screen_range(start, end, rect));
        // This also moves running Kitty animations on.
        let mut window = self.engine.snapshot_window_tracking(self.wheel.offset());
        if let Some(range) = range {
            // No theme is wired in the GTK host yet, so highlight selected cells
            // with inverse video (the terminal-convention unthemed selection).
            tint_selection(&mut window, range, SelectionColors::Inverse);
        }
        let snap = FullSnapshot::from_window(window);

        self.renderer
            .update_frame(&snap, &mut self.grid, FrameOptions::default());
        self.renderer
            .sync_atlas(&self.grid)
            .map_err(|e| e.to_string())?;
        // Point the OpenGL backend's present at the GLArea's framebuffer, then
        // draw + blit into it in one call.
        self.renderer.backend().set_default_framebuffer(dst);
        self.renderer
            .draw_and_present()
            .map_err(|e| e.to_string())?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use qwertty_term_font::Style;

    /// Bold and italic text have fonts of their own, and icons come from the bundled symbols.
    #[test]
    fn styles_and_symbols_have_fonts() {
        let mut grid = load_grid(16.0).expect("grid");
        let icon = grid
            .get_index_for_cell('\u{e725}', &[], Style::Regular)
            .expect("resolves");
        let icon = grid.resolver().collection().get_face(icon).unwrap();
        assert_eq!(icon.family_name(), "Symbols Nerd Font Mono");

        let mut ink = |style| {
            let index = grid.get_index_for_cell('M', &[], style).expect("resolves");
            let face = grid.resolver().collection().get_face(index).unwrap();
            let bitmap = face.rasterize(face.glyph_index('M').unwrap()).unwrap();
            bitmap.data
        };
        let regular = ink(Style::Regular);
        let weight = |data: &[u8]| data.iter().map(|&b| u64::from(b)).sum::<u64>();
        assert!(weight(&ink(Style::Bold)) > weight(&regular));
        assert_ne!(ink(Style::Italic), regular);
        assert!(weight(&ink(Style::BoldItalic)) > weight(&ink(Style::Italic)));
    }
}
