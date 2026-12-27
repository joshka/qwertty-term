//! Font grid construction for the renderer (macOS only).
//!
//! Builds a `qwertty-term-font` [`Grid`] (shaper + glyph→atlas cache + sprite
//! dispatch) over the fonts of [`Collection::load`], at a given pixel size, honoring the
//! config `font-family` (falling back to the embedded JetBrains Mono). Returns
//! the grid together with its cell metrics — the cell width/height the render
//! [`Engine`](qwertty_term_renderer::engine::Engine) needs and the grid-geometry math
//! uses to map a pixel viewport to cols×rows.
//!
//! Mirrors how `crates/qwertty-term-renderer/tests/first_pixels.rs` builds its grid.

#![cfg(target_os = "macos")]

use qwertty_term_font::grid::Grid;
use qwertty_term_font::{CodepointResolver, Collection, Metrics};

/// Failure building a [`FontGrid`]: either loading the face or constructing the
/// grid (atlas) failed.
#[derive(Debug)]
pub enum FontError {
    /// The CoreText face could not be loaded.
    Face(qwertty_term_font::coretext::Error),
    /// The glyph grid / atlas could not be constructed.
    Grid(qwertty_term_font::grid::Error),
}

impl std::fmt::Display for FontError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FontError::Face(e) => write!(f, "font face load failed: {e:?}"),
            FontError::Grid(e) => write!(f, "font grid build failed: {e:?}"),
        }
    }
}

impl std::error::Error for FontError {}

/// A built font grid plus its cell metrics.
pub struct FontGrid {
    /// The shaping + atlas grid the render engine drives.
    pub grid: Grid,
    /// Cell width in device pixels.
    pub cell_width: u32,
    /// Cell height in device pixels.
    pub cell_height: u32,
}

/// Build a [`FontGrid`] at `size_px` pixels. If `family` is `Some`, load that
/// CoreText family (falling back to the embedded face when it doesn't resolve);
/// otherwise use the embedded JetBrains Mono.
///
/// `size_px` should already account for the display's backing scale
/// (`contentsScale`) so glyphs are rasterized at native resolution. `mods` are
/// the user's `adjust-*` metric nudges (from [`crate::config::Config::metric_modifiers`]);
/// pass an empty set for no adjustments.
pub fn build(
    family: Option<&str>,
    size_px: f64,
    mods: &qwertty_term_font::metrics::ModifierSet,
) -> Result<FontGrid, FontError> {
    let collection = Collection::load(family, size_px).map_err(FontError::Face)?;
    let mut metrics = Metrics::calc(collection.primary().face_metrics());
    // Apply the user's `adjust-*` nudges to the computed cell metrics before the
    // grid is sized (mirrors upstream `SharedGridSet.reload` → `Metrics.apply`).
    metrics.apply(mods);
    let (cell_width, cell_height) = (metrics.cell_width, metrics.cell_height);

    let resolver = CodepointResolver::new(collection);
    let grid = Grid::new(resolver, metrics).map_err(FontError::Grid)?;
    Ok(FontGrid {
        grid,
        cell_width,
        cell_height,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use qwertty_term_font::metrics::{Key, Modifier, ModifierSet};

    /// An `adjust-*` modifier reaches the built grid: a `+4px` cell-width nudge
    /// widens the embedded-font cell by exactly 4, leaving the height untouched.
    #[test]
    fn adjust_cell_width_shifts_the_embedded_grid_cell() {
        let base = build(None, 16.0, &ModifierSet::new()).expect("embedded grid");

        let mut mods = ModifierSet::new();
        mods.insert(Key::CellWidth, Modifier::Absolute(4));
        let widened = build(None, 16.0, &mods).expect("embedded grid");

        assert_eq!(widened.cell_width, base.cell_width + 4);
        assert_eq!(widened.cell_height, base.cell_height);
    }
}
