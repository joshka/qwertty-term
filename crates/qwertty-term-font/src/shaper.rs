//! Text-run shaping on rustybuzz.
//!
//! Reduced port of Ghostty's `src/font/shaper/harfbuzz.zig` +
//! `src/font/shaper/run.zig` (commit `2da015cd6`), per decision 1
//! (rustybuzz-first). See `docs/analysis/font-shaping.md` for the cluster→cell
//! mapping semantics.
//!
//! # Cluster → cell mapping
//!
//! Upstream pushes each codepoint into the shaping buffer with its index as
//! the buffer cluster (cluster level `characters`) and keeps a side table of
//! the original terminal cell-X per codepoint. After shaping it walks the
//! output glyphs, resetting a running "cell offset" each time the cluster
//! advances and computing per-glyph pixel offsets from accumulated advances.
//!
//! We do the same in [`place_glyphs`]: the buffer cluster is an index into the
//! run's `(char, cell_x)` list. Positions come back in font design units, scaled
//! here to pixels by `px_per_em / units_per_em`.
//!
//! A face without its bytes (a macOS system font, such as Apple Color Emoji) is
//! shaped by CoreText instead ([`shape_clusters`]).

use rustybuzz::{BufferClusterLevel, UnicodeBuffer};

/// The minimal face contract [`Shaper::new`] needs: enough to build a rustybuzz
/// face over the font's bytes and apply the right variation instance. Both face
/// backends implement it — CoreText (`coretext::Face`, macOS) and FreeType
/// (`freetype::Face`, the Linux/software path) — so the shaper (pure rustybuzz)
/// is platform-agnostic. See the impls below.
pub trait ShapeFace {
    /// The font bytes to shape over, or `None` if unavailable (a synthesized
    /// system face with no file); the caller then renders unshaped.
    fn source_bytes(&self) -> Option<&[u8]>;
    /// Subface index within a `.ttc` collection (`0` for a single face).
    fn face_index(&self) -> u32;
    /// Pixels-per-em, for scaling shaped positions.
    fn size_px(&self) -> f64;
    /// The applied `wght` variation instance, if any — so shaped glyph ids/
    /// advances match the instance the face rasterizes.
    fn wght(&self) -> Option<f32>;
    /// Shape with the platform's own shaper, for a face without
    /// [`source_bytes`](Self::source_bytes). `None` if there is none.
    fn shape_native(&self, _clusters: &[(char, u32)]) -> Option<Vec<ShapedCell>> {
        None
    }
}

#[cfg(target_os = "macos")]
impl ShapeFace for crate::coretext::Face {
    fn source_bytes(&self) -> Option<&[u8]> {
        crate::coretext::Face::source_bytes(self)
    }
    fn face_index(&self) -> u32 {
        crate::coretext::Face::face_index(self)
    }
    fn size_px(&self) -> f64 {
        crate::coretext::Face::size_px(self)
    }
    fn wght(&self) -> Option<f32> {
        crate::coretext::Face::wght(self)
    }
    #[cfg(not(feature = "freetype"))]
    fn shape_native(&self, clusters: &[(char, u32)]) -> Option<Vec<ShapedCell>> {
        self.shape_coretext(clusters)
    }
}

#[cfg(feature = "freetype")]
impl ShapeFace for crate::freetype::Face {
    fn source_bytes(&self) -> Option<&[u8]> {
        crate::freetype::Face::source_bytes(self)
    }
    fn face_index(&self) -> u32 {
        crate::freetype::Face::face_index(self)
    }
    fn size_px(&self) -> f64 {
        crate::freetype::Face::size_px(self)
    }
    fn wght(&self) -> Option<f32> {
        crate::freetype::Face::wght(self)
    }
}

/// One shaped cell: the placement of a single output glyph on the grid.
///
/// Mirrors upstream `font.shape.Cell` (`shape.zig:41`). `cell_x` is the cell
/// column within the run; `glyph_index` is the shaper's **output glyph id**
/// (already the final glyph, not a codepoint), suitable for rasterization via
/// the face; `x_offset`/`y_offset` are pixel nudges applied at render time.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ShapedCell {
    /// Cell column of this glyph within the run.
    pub cell_x: u16,
    /// Horizontal pixel offset to apply when rendering.
    pub x_offset: i16,
    /// Vertical pixel offset to apply when rendering.
    pub y_offset: i16,
    /// Output glyph id for this cell.
    pub glyph_index: u32,
    /// Advance width of this glyph in whole pixels. Not present upstream on the
    /// `Cell` (the terminal tracks cell widths itself), but the reduced cut
    /// exposes it so the caller can verify wide-glyph geometry (advance ≈ 2
    /// cells) without a terminal.
    pub x_advance: u16,
}

/// Shape one run of `(char, cell_x)` with `face`: with rustybuzz if the face has
/// its bytes, else with the platform's shaper. `None` if neither is possible.
///
/// Codepoints of one grapheme share a `cell_x`.
pub fn shape_clusters<F: ShapeFace + ?Sized>(
    face: &F,
    clusters: &[(char, u32)],
) -> Option<Vec<ShapedCell>> {
    match Shaper::new(face) {
        Some(mut shaper) => Some(shaper.shape_run_with_clusters(clusters.iter().copied())),
        None => face.shape_native(clusters),
    }
}

/// One glyph as a shaper returns it, before it is assigned to a cell.
pub(crate) struct RawGlyph {
    /// The glyph id, or `None` for a glyph that only moves the pen.
    pub glyph: Option<u32>,
    /// Index of the glyph's codepoint in the run.
    pub index: usize,
    /// Position in the run, in pixels.
    pub x: f64,
    pub y: f64,
    pub advance: f64,
}

/// Assign shaped glyphs to cells. Port of the loop shared by upstream's shapers
/// (`shaper/coretext.zig` and `shaper/harfbuzz.zig`, `shape`).
///
/// Each cell starts at the pen position of its first glyph, so that text stays
/// on the grid. The exception is a cluster whose first codepoint gave no glyph,
/// or whose glyph comes out of order. It was very likely merged with an earlier
/// cluster, so its marks stay relative to that one.
pub(crate) fn place_glyphs(
    clusters: &[(char, u32)],
    glyphs: impl Iterator<Item = RawGlyph>,
) -> Vec<ShapedCell> {
    let (mut run_x, mut run_cluster) = (0.0f64, 0u32);
    let (mut cell_x, mut cell_cluster) = (0.0f64, 0u32);
    let mut cells = Vec::with_capacity(glyphs.size_hint().0);
    for g in glyphs {
        let cluster = clusters[g.index].1;
        if cell_cluster != cluster {
            let first_in_cluster = g.index == 0 || clusters[g.index - 1].1 != cluster;
            if first_in_cluster && cluster > run_cluster {
                cell_cluster = cluster;
                cell_x = run_x;
            }
        }
        if let Some(glyph_index) = g.glyph {
            cells.push(ShapedCell {
                cell_x: cell_cluster as u16,
                x_offset: round_half_up(g.x - cell_x) as i16,
                y_offset: round_half_up(g.y) as i16,
                glyph_index,
                x_advance: round_half_up(g.advance).max(0) as u16,
            });
        }
        run_x += g.advance;
        run_cluster = run_cluster.max(cluster);
    }
    cells
}

/// A rustybuzz-backed shaper for one face's runs.
///
/// Holds a `rustybuzz::Face` built over the primary face's bytes (decision 1:
/// "rustybuzz::Face over the same font bytes"). Shaping a run reuses the
/// buffer via `take`/return, matching rustybuzz's ownership model.
pub struct Shaper<'a> {
    face: rustybuzz::Face<'a>,
    /// Pixels per em for scaling design-unit positions to pixels.
    px_per_em: f64,
    /// Reusable buffer (rustybuzz consumes and returns it on each shape call).
    buf: Option<UnicodeBuffer>,
}

impl<'a> Shaper<'a> {
    /// Build a shaper over any [`ShapeFace`], which must have source bytes
    /// available ([`ShapeFace::source_bytes`]). Returns `None` only for faces
    /// whose backing bytes couldn't be obtained (e.g. a synthesized system face
    /// with no file URL); the caller then renders unshaped per-codepoint. The
    /// shaper borrows the face's bytes for `'a`, so `face` must outlive it (it
    /// always does — the shaper is built, used, and dropped within a single
    /// cell-shaping call).
    ///
    /// For a `.ttc` collection the face's recorded [`ShapeFace::face_index`]
    /// selects the correct subface. If `face` carries a `wght` variation instance
    /// (a bold face materialized from a variable font, [`ShapeFace::wght`]), the
    /// same variation is applied to the rustybuzz face so shaped glyph ids match
    /// the instance the face rasterizes. Without this, the shaper would shape
    /// against the default (`wght=400`) instance while the raster is bold — the
    /// ids happen to align for JetBrains Mono's non-ligature glyphs, but applying
    /// the variation keeps positioning (advances) correct for the bold instance
    /// too.
    pub fn new<F: ShapeFace + ?Sized>(face: &'a F) -> Option<Shaper<'a>> {
        let bytes = face.source_bytes()?;
        let mut shaper = Shaper::from_bytes(bytes, face.face_index(), face.size_px())?;
        if let Some(wght) = face.wght() {
            shaper.face.set_variations(&[rustybuzz::Variation {
                tag: ttf_parser::Tag::from_bytes(b"wght"),
                value: wght,
            }]);
        }
        Some(shaper)
    }

    /// Build a shaper directly from font bytes, a face index (for `.ttc`
    /// collections), and a pixels-per-em size.
    ///
    /// The bytes must outlive the shaper (borrowed for `'a`). This is the
    /// primitive [`Shaper::new`] builds on; it is public so callers can shape
    /// from a byte buffer they own (e.g. a fallback font not yet wired into the
    /// reduced `Collection`).
    pub fn from_bytes(bytes: &'a [u8], face_index: u32, px_per_em: f64) -> Option<Shaper<'a>> {
        let rb = rustybuzz::Face::from_slice(bytes, face_index)?;
        Some(Shaper {
            face: rb,
            px_per_em,
            buf: Some(UnicodeBuffer::new()),
        })
    }

    /// Pixels per font unit, for scaling shaped positions.
    fn px_per_unit(&self) -> f64 {
        self.px_per_em / f64::from(self.face.units_per_em())
    }

    /// Shape `text` as a single run, one char per cell starting at cell 0.
    ///
    /// This is the common monospace case: each `char` maps to one cell column
    /// (its index in `text`), so ASCII maps 1:1. For a wide char the single
    /// output glyph's advance will be ~2 cells; the caller is responsible for
    /// treating the following cell as covered (the terminal's spacer_tail).
    pub fn shape_run(&mut self, text: &str) -> Vec<ShapedCell> {
        self.shape_run_with_clusters(text.chars().enumerate().map(|(i, c)| (c, i as u32)))
    }

    /// Shape an explicit `(char, cell_x)` sequence as one run.
    ///
    /// Exposes the cluster == cell-X mapping directly for callers that lay out
    /// cells themselves (e.g. after wide-char cell assignment). Mirrors the
    /// upstream contract that a run never crosses a row and each codepoint
    /// carries its cell X as its cluster.
    pub fn shape_run_with_clusters(
        &mut self,
        chars: impl IntoIterator<Item = (char, u32)>,
    ) -> Vec<ShapedCell> {
        let clusters: Vec<(char, u32)> = chars.into_iter().collect();
        let mut buf = self.buf.take().unwrap_or_default();
        buf.clear();
        // Cluster level `characters` == upstream's `hb_buffer_set_cluster_level`
        // to `CHARACTERS`: report the first codepoint of each output glyph.
        buf.set_cluster_level(BufferClusterLevel::Characters);
        // The grid runs left to right, so force that, as upstream does.
        buf.set_direction(rustybuzz::Direction::LeftToRight);
        // The buffer's cluster is the index into `clusters`, which has the cell.
        for (i, &(ch, _)) in clusters.iter().enumerate() {
            buf.add(ch, i as u32);
        }
        buf.guess_segment_properties();

        let glyphs = rustybuzz::shape(&self.face, &[], buf);

        let px = self.px_per_unit();
        let mut run_x = 0.0;
        let raw = glyphs
            .glyph_infos()
            .iter()
            .zip(glyphs.glyph_positions())
            .map(|(info, pos)| {
                let advance = f64::from(pos.x_advance) * px;
                let x = run_x + f64::from(pos.x_offset) * px;
                run_x += advance;
                RawGlyph {
                    glyph: Some(info.glyph_id),
                    index: info.cluster as usize,
                    x,
                    y: f64::from(pos.y_offset) * px,
                    advance,
                }
            });
        let cells = place_glyphs(&clusters, raw);

        // Return the buffer for reuse.
        self.buf = Some(glyphs.clear());
        cells
    }
}

/// Round half away from zero to the nearest integer (matches upstream's
/// round-half-up on 26.6 positions).
fn round_half_up(v: f64) -> i32 {
    v.round() as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A shaper over the embedded JetBrains Mono bytes. Built via the Face-free
    /// [`Shaper::from_bytes`] primitive so these shaping tests are
    /// platform-agnostic (they exercise the pure rustybuzz path, which is the
    /// same regardless of face backend). The `ShapeFace`-generic `Shaper::new`
    /// path is covered per-backend in `new_*_facetrait` below.
    fn shaper() -> Shaper<'static> {
        Shaper::from_bytes(crate::embedded::JETBRAINS_MONO_VARIABLE, 0, 16.0)
            .expect("embedded shaper")
    }

    /// Latin 1:1 case (analog of upstream's Latin cluster-mapping test): N
    /// ASCII chars produce N glyphs, one per cell, with zero x_offset and
    /// strictly increasing cell X.
    #[test]
    fn ascii_maps_one_to_one() {
        let mut s = shaper();
        let cells = s.shape_run("hello");
        assert_eq!(cells.len(), 5, "expected 5 glyphs for 'hello'");
        for (i, c) in cells.iter().enumerate() {
            assert_eq!(c.cell_x as usize, i, "cell {i} misplaced");
            assert_eq!(c.x_offset, 0, "ASCII should have no x_offset");
            assert!(c.glyph_index > 0, "cell {i} got notdef");
            assert!(c.x_advance > 0, "cell {i} zero advance");
        }
    }

    /// The `ShapeFace`-generic `Shaper::new` works over a real CoreText face
    /// (macOS): proves `coretext::Face: ShapeFace` and that shaping through it
    /// matches the direct byte path.
    #[cfg(target_os = "macos")]
    #[test]
    fn new_coretext_facetrait() {
        let f = crate::coretext::Face::load_embedded(16.0).expect("coretext face");
        let mut s = Shaper::new(&f).expect("shaper over coretext face");
        let cells = s.shape_run("hi");
        assert_eq!(cells.len(), 2);
        assert!(cells.iter().all(|c| c.glyph_index > 0));
    }

    /// The same generic path over a FreeType face — proves `freetype::Face:
    /// ShapeFace` and that OpenType shaping runs on the non-CoreText backend
    /// (the Linux path), verifiable here because FreeType is cross-platform.
    #[cfg(feature = "freetype")]
    #[test]
    fn new_freetype_facetrait() {
        let f = crate::freetype::Face::load_embedded(16.0).expect("freetype face");
        let mut s = Shaper::new(&f).expect("shaper over freetype face");
        let cells = s.shape_run("hi");
        assert_eq!(cells.len(), 2, "two glyphs for 'hi'");
        assert!(cells.iter().all(|c| c.glyph_index > 0), "no notdef");
        assert!(cells.iter().all(|c| c.x_advance > 0), "advances present");
    }

    /// Wide-cell mapping semantics: a caller that lays out a wide glyph at cell
    /// 0 (leaving cell 1 as the spacer, i.e. no char pushed for it) gets a
    /// single glyph at cell X 0. This is the cluster→cell property the reduced
    /// shaper guarantees; "occupies 2 cells" is the caller's grid decision
    /// (upstream marks cell 1 `spacer_tail`), not a font advance ratio.
    ///
    /// The embedded JetBrains Mono has no CJK glyph, so we exercise the mapping
    /// with an ASCII stand-in whose cell X assignment models a wide char: one
    /// char, assigned cell 0, with cell 1 intentionally skipped by the caller.
    /// The real CJK-glyph-into-atlas path is covered end-to-end in the
    /// `first_pixels_font_substrate` integration test using a CJK system font.
    #[test]
    fn wide_char_maps_to_single_cell() {
        let mut s = shaper();
        // One char occupying cell 0; the caller would mark cell 1 as a spacer.
        let cells = s.shape_run_with_clusters([('M', 0)]);
        assert_eq!(cells.len(), 1, "one glyph");
        assert_eq!(cells[0].cell_x, 0, "wide glyph sits at its leading cell");
        assert!(cells[0].glyph_index > 0);
    }

    /// An em dash shapes to a single glyph in a single cell.
    #[test]
    fn em_dash_single_glyph() {
        let mut s = shaper();
        let cells = s.shape_run("—"); // U+2014
        assert_eq!(cells.len(), 1);
        assert_eq!(cells[0].cell_x, 0);
        assert!(cells[0].glyph_index > 0);
    }
}
