//! A font collection: faces grouped by style and priority, with a fallback
//! list per style.
//!
//! Port of the resolution-relevant surface of Ghostty's `src/font/Collection.zig`
//! (commit `2da015cd6`), per decision 8 of `docs/plans/m3-first-pixels.md`: a
//! slotmap-style arena index (`FontIndex`) instead of the packed `u16`
//! bitfield, while preserving the 4-style grouping, the per-style priority list,
//! the fallback/non-fallback distinction, and the "sprite is a special
//! non-face index" semantics.
//!
//! F5-full extends F5-reduced (one face per style) to a **priority-ordered list
//! per style**: `[user faces…, discovered fallback faces…]`. See
//! `docs/analysis/font-discovery.md` §7 (fallback list + style completion) and
//! `docs/analysis/font-shaping.md` (the reduced index model).
//!
//! Loading model: F5-full loads discovered fallback faces **eagerly** when the
//! resolver adds them (it has the render size in hand), storing a loaded
//! [`Face`]. Deferred faces exist transiently during discovery probing (the
//! resolver probes candidates with the cheap `deferred::DeferredFace`
//! `has_codepoint` and loads only the winner, macOS only). Upstream keeps entries deferred
//! and loads lazily in `getFaceFromEntry`; the eager-on-add reduction keeps the
//! `get_face(index) -> &Face` contract simple while still exercising the
//! deferred probe path.

use crate::presentation::PresentationMode;
use crate::{Face, FaceError, FaceMetrics};

/// Discover a styled member of `family` by system font lookup. macOS uses
/// CoreText discovery; Linux (and any `fontconfig`-feature build) uses
/// fontconfig discovery; without either backend it returns `None`, so
/// `new_with_family_styles` falls through to the synthetic ladder.
#[cfg(all(target_os = "macos", not(feature = "freetype")))]
fn discover_family_style(family: &str, bold: bool, italic: bool, size_px: f64) -> Option<Face> {
    crate::discovery::discover_family_style(family, bold, italic, size_px)
}

#[cfg(feature = "fontconfig")]
fn discover_family_style(family: &str, bold: bool, italic: bool, size_px: f64) -> Option<Face> {
    crate::fontconfig::discover_family_style(family, bold, italic, size_px)
}

#[cfg(all(
    not(all(target_os = "macos", not(feature = "freetype"))),
    not(feature = "fontconfig")
))]
fn discover_family_style(_family: &str, _bold: bool, _italic: bool, _size_px: f64) -> Option<Face> {
    None
}

/// Font style. Same 4-value grouping as upstream `font.Style` (`main.zig:54`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Style {
    Regular,
    Bold,
    Italic,
    BoldItalic,
}

impl Style {
    /// All four styles, in declaration order (for iteration).
    pub const ALL: [Style; 4] = [
        Style::Regular,
        Style::Bold,
        Style::Italic,
        Style::BoldItalic,
    ];
}

/// A handle to a font within a [`Collection`], or the sprite pseudo-font.
///
/// The slotmap-style replacement (decision 8) for upstream's packed
/// `Collection.Index`. `Face { style, slot }` is the analog of the upstream
/// `{ style, idx }` pair (`slot` is the position in that style's priority
/// list); [`FontIndex::Sprite`] is the analog of `Index.initSpecial(.sprite)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FontIndex {
    /// A real font face at `slot` within the priority list for `style`.
    Face { style: Style, slot: usize },
    /// The sprite pseudo-font (box drawing, block elements, etc.).
    Sprite,
}

impl FontIndex {
    /// True if this is the special sprite index (upstream `Index.special()`).
    pub fn is_sprite(self) -> bool {
        matches!(self, FontIndex::Sprite)
    }
}

/// Which measure of a fallback face to match with the primary face, so that text in
/// both looks equally large (upstream `SizeAdjustment`, `Collection.zig:572`). A
/// measure that the face doesn't have falls through to the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeAdjustment {
    /// Keep the size of the face.
    None,
    /// The width of an ideograph.
    IcWidth,
    /// The height of a lowercase x.
    ExHeight,
    /// The height of a capital letter.
    CapHeight,
    /// The height of a line.
    LineHeight,
}

impl SizeAdjustment {
    /// What upstream uses for text (`font/main.zig:73`).
    pub const FALLBACK: SizeAdjustment = SizeAdjustment::IcWidth;

    /// The factor for the size of a face with the metrics `face`. Port of
    /// `scaleFactor` (`Collection.zig:593`).
    pub fn scale_factor(self, primary: &FaceMetrics, face: &FaceMetrics) -> f64 {
        // The measures are compared in ems, so the sizes of the faces don't matter.
        let ratio = |primary_px: f64, face_px: f64| {
            (primary_px / primary.px_per_em) / (face_px / face.px_per_em)
        };
        // An estimate, which replaces a missing or invalid measure, isn't used.
        match self {
            SizeAdjustment::None => 1.0,
            SizeAdjustment::IcWidth if face.ic_width == Some(face.ic_width()) => {
                ratio(primary.ic_width(), face.ic_width())
            }
            SizeAdjustment::IcWidth | SizeAdjustment::ExHeight
                if face.ex_height == Some(face.ex_height()) =>
            {
                ratio(primary.ex_height(), face.ex_height())
            }
            SizeAdjustment::IcWidth | SizeAdjustment::ExHeight | SizeAdjustment::CapHeight
                if face.cap_height == Some(face.cap_height()) =>
            {
                ratio(primary.cap_height(), face.cap_height())
            }
            _ => ratio(primary.line_height(), face.line_height()),
        }
    }
}

/// A single face in a collection's priority list.
///
/// Mirrors upstream `Collection.Entry` (`Collection.zig:751`), reduced: the face
/// is always loaded (see the loading-model note in the module docs), plus the
/// `fallback` flag that drives the presentation asymmetry in `has_codepoint`.
struct Entry {
    face: Face,
    /// True for discovery-added fallback faces; false for user/primary faces.
    /// Controls the default-presentation matching rule (Collection.zig:808-814).
    fallback: bool,
}

/// A collection of faces grouped by style, each an append-ordered priority list.
///
/// The regular list always has at least the primary after [`Collection::new`].
pub struct Collection {
    regular: Vec<Entry>,
    bold: Vec<Entry>,
    italic: Vec<Entry>,
    bold_italic: Vec<Entry>,
}

impl Collection {
    /// Create a collection with `primary` as the first (non-fallback) regular
    /// face.
    pub fn new(primary: Face) -> Collection {
        Collection {
            regular: vec![Entry {
                face: primary,
                fallback: false,
            }],
            bold: Vec::new(),
            italic: Vec::new(),
            bold_italic: Vec::new(),
        }
    }

    /// Load the fonts for a terminal: the configured `font-family`, if it is installed, with
    /// the built-in fonts behind it. This is the one to use in an app.
    /// [`Collection::new`] adds no other font, so it has no bold, italic or symbols.
    pub fn load(family: Option<&str>, size_px: f64) -> Result<Collection, FaceError> {
        if let Some(name) = family.filter(|name| !name.is_empty()) {
            let face = Face::load_by_name(name, size_px)?;
            // For a font that isn't installed, `load_by_name` returns the built-in one.
            let got = face.family_name().to_lowercase();
            let want = name.to_lowercase();
            if got.contains(&want) || want.contains(&got) {
                return Collection::new_with_family_styles(face, name, size_px);
            }
        }
        Collection::new_with_default_fallbacks(Face::load_embedded(size_px)?, size_px)
    }

    /// Create the collection for no configured `font-family`. `primary` is the regular
    /// built-in font ([`Face::load_embedded`]), and the rest of the built-in fonts follow.
    ///
    /// Upstream has no configured font in this case, only the built-in ones, which are all
    /// fallbacks (`SharedGridSet.zig:259-366`). So `primary` is one too, and an emoji that
    /// it has as text, such as U+26A1, comes from the emoji font. Use
    /// [`Collection::new_with_family_styles`] for a font that the user chose.
    pub fn new_with_default_fallbacks(
        primary: Face,
        size_px: f64,
    ) -> Result<Collection, FaceError> {
        let mut collection = Collection::new(primary);
        collection.regular[0].fallback = true;
        collection.add_built_in_fallbacks(size_px)?;
        Ok(collection)
    }

    /// Add the built-in fonts behind what the collection has: everything that upstream adds
    /// after `completeStyles`, in its order (`SharedGridSet.zig:259-366`). Every
    /// constructor for real use goes through here, so that none misses a font.
    ///
    /// - JetBrains Mono for each of the four styles. Bold is the `wght=700` instance.
    /// - The Nerd Font symbols, as regular only. Other styles reach them when the resolver
    ///   retries with regular.
    /// - On macOS, Apple Color Emoji. Upstream adds Noto fonts elsewhere, which isn't ported.
    ///
    /// In [`Collection::new_with_default_fallbacks`] the regular face is there twice. The
    /// second one is never reached.
    fn add_built_in_fallbacks(&mut self, size_px: f64) -> Result<(), FaceError> {
        self.add_text_fallback(Style::Regular, Face::load_embedded(size_px)?)?;
        self.add_text_fallback(Style::Bold, Face::load_embedded_bold(size_px)?)?;
        self.add_text_fallback(Style::Italic, Face::load_embedded_italic(size_px)?)?;
        self.add_text_fallback(Style::BoldItalic, Face::load_embedded_bold_italic(size_px)?)?;
        self.add_fallback(
            Style::Regular,
            Face::load_embedded_symbols_nerd_font(size_px)?,
        );
        self.add_apple_emoji_fallback(size_px);
        Ok(())
    }

    /// macOS-only: discover the system **Apple Color Emoji** font by family name
    /// and add it as a `.regular`, `fallback = true` entry.
    ///
    /// Direct port of upstream `SharedGridSet.zig:335-354`: "On macOS, always
    /// search for and add the Apple Emoji font as our preferred emoji font for
    /// fallback … in case people add other emoji fonts to their system, we
    /// always want to prefer the official one." This is the load-bearing fix for
    /// the field bug where U+1F980 (🦀) etc. resolved to a user-installed Noto
    /// Color Emoji (more glyphs → wins the discovery Score tiebreak) instead of
    /// Apple Color Emoji. A no-op if the font can't be discovered (never expected
    /// on macOS, where it ships with the OS).
    #[cfg(all(target_os = "macos", not(feature = "freetype")))]
    fn add_apple_emoji_fallback(&mut self, size_px: f64) {
        const FAMILY: &str = "Apple Color Emoji";
        let face = crate::discovery::load_exact_family(FAMILY, size_px)
            .or_else(|| crate::discovery::discover_family(FAMILY, size_px));
        if let Some(face) = face {
            self.add_fallback(Style::Regular, face);
        }
    }

    /// Without the CoreText backend: no system Apple emoji font to pre-seed
    /// (upstream adds the embedded Noto emoji fonts there instead). No-op.
    #[cfg(not(all(target_os = "macos", not(feature = "freetype"))))]
    fn add_apple_emoji_fallback(&mut self, _size_px: f64) {}

    /// Create a collection for a **configured `font-family`** (`primary`), whose
    /// bold/italic/bold-italic slots are filled from the family's *own* styled
    /// members when they exist, then completed with upstream's synthetic ladder,
    /// with the embedded default style chain + nerd-symbols behind them.
    ///
    /// This is the named-family analog of [`Collection::new_with_default_fallbacks`].
    /// It mirrors the two-phase upstream construction in
    /// `SharedGridSet.collection` (`SharedGridSet.zig:157-330`):
    ///
    /// 1. **Per-style discovery of the configured family** (`SharedGridSet.zig:191-247`):
    ///    for each styled slot, discover a descriptor carrying `family` + the
    ///    style's bold/italic symbolic traits and take the top-ranked member of
    ///    that same family. For FiraCode Nerd Font Mono this yields a real
    ///    **FiraCode Bold** for the bold slot (family name stays FiraCode, never
    ///    JetBrains Mono). Added as **non-fallback** (upstream
    ///    `addDeferred(..., .fallback = false)`).
    ///
    /// 2. **`completeStyles` synthetic ladder** (`Collection.zig:319-465`) for any
    ///    slot the family didn't provide (FiraCode has no italic / bold-italic):
    ///    - **italic** absent → synthetic italic via the `ITALIC_SKEW` matrix
    ///      (`Collection.zig:373-393` → `face/coretext.zig:174-178`), falling back
    ///      to an **alias to regular** if the skew copy fails.
    ///    - **bold** absent → synthetic bold via the stroke mechanism
    ///      (`Collection.zig:398-421` → `syntheticBold`), else alias to regular.
    ///    - **bold-italic** absent → synthesize italic on top of a discovered bold,
    ///      else synthesize bold on top of italic (`Collection.zig:424-465`).
    ///
    /// Then, **behind** those, the built-in fonts, so that a codepoint the configured family
    /// lacks still resolves the same way on every machine.
    ///
    /// (`ITALIC_SKEW` = `coretext::ITALIC_SKEW` on macOS.)
    pub fn new_with_family_styles(
        primary: Face,
        family: &str,
        size_px: f64,
    ) -> Result<Collection, FaceError> {
        let mut collection = Collection::new(primary);

        // --- Phase 1: discover the configured family's own styled members. ---
        // A real discovered styled member is a non-fallback (user) face: it is
        // the configured font, just a different weight/slant. On Linux (no
        // system discovery yet) these all return None and Phase 2's synthetic
        // ladder fills every styled slot.
        if let Some(face) = discover_family_style(family, true, false, size_px) {
            collection.add(Style::Bold, face);
        }
        if let Some(face) = discover_family_style(family, false, true, size_px) {
            collection.add(Style::Italic, face);
        }
        if let Some(face) = discover_family_style(family, true, true, size_px) {
            collection.add(Style::BoldItalic, face);
        }

        // --- Phase 2: complete missing styles with the synthetic ladder. ---
        // The base for synthesis is the primary (first regular) face.
        let line_width = Face::synthetic_bold_line_width(size_px);

        // Italic: skew the regular; alias-to-regular (a plain regular clone) on
        // failure. We clone by re-copying the primary's CTFont at the same size.
        let have_italic = !collection.italic.is_empty();
        if !have_italic {
            match collection.primary().synthetic_italic() {
                Ok(face) => {
                    collection.add(Style::Italic, face);
                }
                Err(_) => {
                    // alias-to-regular: a straight copy of the primary.
                    let alias = collection.primary_clone(size_px)?;
                    collection.add(Style::Italic, alias);
                }
            }
        }

        // Bold: synthetic-bold stroke of the regular.
        let have_bold = !collection.bold.is_empty();
        if !have_bold {
            let base = collection.primary_clone(size_px)?;
            collection.add(Style::Bold, base.synthetic_bold(line_width));
        }

        // Bold-italic: skew a real bold, else embolden the italic (Collection.zig:424-465).
        // A synthetic bold must not be skewed: the copy loses its stroke, so it isn't bold.
        if collection.bold_italic.is_empty() {
            let skewed_bold = collection
                .face_for_style(Style::Bold)
                .filter(|_| have_bold)
                .and_then(|bold| bold.synthetic_italic().ok());
            let face = match skewed_bold {
                Some(face) => face,
                None => {
                    let italic = match collection.face_for_style(Style::Italic) {
                        Some(italic) if have_italic => italic.try_clone(size_px)?,
                        // `try_clone` drops the skew with FreeType, so skew again.
                        _ => collection
                            .primary()
                            .synthetic_italic()
                            .or_else(|_| collection.primary_clone(size_px))?,
                    };
                    italic.synthetic_bold(line_width)
                }
            };
            collection.add(Style::BoldItalic, face);
        }

        collection.add_built_in_fallbacks(size_px)?;
        Ok(collection)
    }

    /// Append a user (non-fallback) face for `style`, returning its
    /// [`FontIndex`] (upstream `add`, Collection.zig:112).
    pub fn add(&mut self, style: Style, face: Face) -> FontIndex {
        self.push(
            style,
            Entry {
                face,
                fallback: false,
            },
        )
    }

    /// Append a discovery-found fallback face for `style`, returning its
    /// [`FontIndex`] (upstream `addDeferred` with `fallback = true`,
    /// Collection.zig:164). The face is already loaded (see module docs).
    pub fn add_fallback(&mut self, style: Style, face: Face) -> FontIndex {
        self.push(
            style,
            Entry {
                face,
                fallback: true,
            },
        )
    }

    /// Like [`Collection::add_fallback`], for a font with text: the face is resized to
    /// look as large as the primary face. Symbols and emoji keep their size, as they
    /// are fitted to the cell (`SharedGridSet.zig:332`).
    pub fn add_text_fallback(&mut self, style: Style, face: Face) -> Result<FontIndex, FaceError> {
        let primary = self.primary().face_metrics();
        let factor = SizeAdjustment::FALLBACK.scale_factor(&primary, &face.face_metrics());
        let size = self.primary().size_px() * factor;
        Ok(self.add_fallback(style, face.resized(size)?))
    }

    fn push(&mut self, style: Style, entry: Entry) -> FontIndex {
        let list = self.list_mut(style);
        list.push(entry);
        FontIndex::Face {
            style,
            slot: list.len() - 1,
        }
    }

    fn list(&self, style: Style) -> &[Entry] {
        match style {
            Style::Regular => &self.regular,
            Style::Bold => &self.bold,
            Style::Italic => &self.italic,
            Style::BoldItalic => &self.bold_italic,
        }
    }

    fn list_mut(&mut self, style: Style) -> &mut Vec<Entry> {
        match style {
            Style::Regular => &mut self.regular,
            Style::Bold => &mut self.bold,
            Style::Italic => &mut self.italic,
            Style::BoldItalic => &mut self.bold_italic,
        }
    }

    /// The index of the first face in `style`'s priority list that satisfies
    /// `cp` under `p_mode`, or `None` (upstream `getIndex`, Collection.zig:272).
    ///
    /// Searches in priority (append) order; the per-entry `fallback` flag drives
    /// the default-presentation matching rule.
    pub fn get_index(&self, cp: u32, style: Style, p_mode: PresentationMode) -> Option<FontIndex> {
        let list = self.list(style);
        for (slot, entry) in list.iter().enumerate() {
            if entry.face.has_codepoint(cp, p_mode, entry.fallback) {
                return Some(FontIndex::Face { style, slot });
            }
        }
        None
    }

    /// True if `index` has `cp` under `p_mode` (upstream `hasCodepoint`,
    /// Collection.zig:299).
    pub fn has_codepoint(&self, index: FontIndex, cp: u32, p_mode: PresentationMode) -> bool {
        let FontIndex::Face { style, slot } = index else {
            return false;
        };
        self.list(style)
            .get(slot)
            .is_some_and(|e| e.face.has_codepoint(cp, p_mode, e.fallback))
    }

    /// Get the face for a real (non-sprite) [`FontIndex`], or `None` if the slot
    /// is empty or the index is [`FontIndex::Sprite`].
    pub fn get_face(&self, index: FontIndex) -> Option<&Face> {
        let FontIndex::Face { style, slot } = index else {
            return None;
        };
        self.list(style).get(slot).map(|e| &e.face)
    }

    /// The face for `style`'s first (highest-priority) entry, or `None` if the
    /// style list is empty.
    pub fn face_for_style(&self, style: Style) -> Option<&Face> {
        self.list(style).first().map(|e| &e.face)
    }

    /// The primary (first regular) face. Always present.
    pub fn primary(&self) -> &Face {
        &self.regular[0].face
    }

    /// An independent copy of the primary face at `size_px` (used as the base
    /// for synthetic styled faces, so the stored primary is not consumed).
    fn primary_clone(&self, size_px: f64) -> Result<Face, FaceError> {
        self.primary().try_clone(size_px)
    }

    /// True if every style list has at least one entry.
    pub fn all_styles_populated(&self) -> bool {
        Style::ALL.iter().all(|&s| !self.list(s).is_empty())
    }
}

#[cfg(all(test, target_os = "macos", not(feature = "freetype")))]
mod tests {
    use super::*;
    use crate::presentation::PresentationMode;

    /// Analog of the upstream `Collection.zig` `init` + basic add/get tests: a
    /// regular face round-trips through the collection and the primary is
    /// always reachable.
    #[test]
    fn regular_face_round_trips() {
        let face = Face::load_embedded(16.0).expect("load embedded");
        let col = Collection::new(face);

        let idx = FontIndex::Face {
            style: Style::Regular,
            slot: 0,
        };
        assert!(col.get_face(idx).is_some());
        assert!(col.primary().glyph_index('A').is_some());
    }

    /// Style grouping: bold is stored in a separate list from regular; an
    /// unpopulated style list resolves to `None`.
    #[test]
    fn styles_are_grouped_separately() {
        let regular = Face::load_embedded(16.0).expect("load regular");
        let mut col = Collection::new(regular);

        assert!(col.face_for_style(Style::Bold).is_none());
        assert!(col.face_for_style(Style::Italic).is_none());

        let bold = Face::load_embedded(16.0).expect("load bold");
        let idx = col.add(Style::Bold, bold);
        assert_eq!(
            idx,
            FontIndex::Face {
                style: Style::Bold,
                slot: 0
            }
        );
        assert!(col.face_for_style(Style::Bold).is_some());
        assert!(col.face_for_style(Style::Regular).is_some());
    }

    /// The sprite index is a non-face index (`get_face` returns `None`).
    #[test]
    fn sprite_index_is_special() {
        let face = Face::load_embedded(16.0).expect("load embedded");
        let col = Collection::new(face);

        assert!(FontIndex::Sprite.is_sprite());
        assert!(col.get_face(FontIndex::Sprite).is_none());
        assert!(
            !FontIndex::Face {
                style: Style::Regular,
                slot: 0
            }
            .is_sprite()
        );
    }

    /// Text in a fallback font looks as large as in the primary font, whatever sizes the
    /// fonts were loaded at (upstream "adjusted sizes", `Collection.zig:1271`).
    #[test]
    fn text_fallbacks_match_the_primary_face() {
        let mut col = Collection::new(Face::load_embedded(30.0).expect("primary"));
        let primary = col.primary().face_metrics();
        let other = Face::load_embedded_italic(17.0).expect("fallback");
        let index = col.add_text_fallback(Style::Regular, other).unwrap();
        let fallback = col.get_face(index).unwrap().face_metrics();
        assert!((primary.ex_height() - fallback.ex_height()).abs() < 0.5);
    }

    #[test]
    fn a_missing_measure_falls_through_to_the_next() {
        let metrics = |px_per_em: f64, ic, ex, cap| FaceMetrics {
            px_per_em,
            cell_width: 10.0,
            ascent: 16.0,
            descent: -4.0,
            line_gap: 0.0,
            underline_position: None,
            underline_thickness: None,
            strikethrough_position: None,
            strikethrough_thickness: None,
            cap_height: cap,
            ex_height: ex,
            ascii_height: None,
            ic_width: ic,
        };
        let primary = metrics(20.0, Some(20.0), Some(10.0), Some(15.0));
        let factor = |face: FaceMetrics| SizeAdjustment::IcWidth.scale_factor(&primary, &face);
        assert_eq!(factor(metrics(20.0, Some(16.0), Some(5.0), None)), 1.25);
        // The size of the face doesn't matter.
        assert_eq!(factor(metrics(40.0, Some(32.0), Some(5.0), None)), 1.25);
        assert_eq!(factor(metrics(20.0, None, Some(8.0), Some(5.0))), 1.25);
        assert_eq!(factor(metrics(20.0, None, Some(-1.0), Some(12.0))), 1.25);
        assert_eq!(factor(metrics(20.0, None, None, None)), 1.0);
        let keep = SizeAdjustment::None;
        let small = metrics(20.0, Some(16.0), None, None);
        assert_eq!(keep.scale_factor(&primary, &small), 1.0);
    }

    /// A second face appended to the same style takes the next slot (priority
    /// list), and `get_index` searches in append order.
    #[test]
    fn priority_list_appends() {
        let primary = Face::load_embedded(16.0).expect("primary");
        let mut col = Collection::new(primary);
        let second = Face::load_embedded(16.0).expect("second");
        let idx = col.add_fallback(Style::Regular, second);
        assert_eq!(
            idx,
            FontIndex::Face {
                style: Style::Regular,
                slot: 1
            }
        );

        // 'A' is in the primary (slot 0), so get_index returns slot 0 first.
        let found = col
            .get_index('A' as u32, Style::Regular, PresentationMode::Any)
            .expect("A resolves");
        assert_eq!(
            found,
            FontIndex::Face {
                style: Style::Regular,
                slot: 0
            }
        );
    }

    // --- The built-in fonts behind the configured one ---
    //
    // These tests need no installed font, so that they can't be skipped.

    /// A stand-in for a configured font that lacks letters and most symbols.
    fn sparse_primary() -> Face {
        Face::load_from_bytes(crate::embedded::EMOJI_TEXT, 16.0).expect("load Noto Emoji")
    }

    const NOT_INSTALLED: &str = "ThisFontDoesNotExist98765";

    fn families(col: &Collection, style: Style) -> Vec<String> {
        let entries = col.list(style).iter();
        entries.map(|entry| entry.face.family_name()).collect()
    }

    /// The fonts of each style, in the order of `SharedGridSet.zig:259-366`. A character
    /// takes the first font that has it, so a missing or misplaced font shows.
    #[test]
    fn family_chain_matches_upstream_order() {
        let col = Collection::new_with_family_styles(sparse_primary(), NOT_INSTALLED, 16.0)
            .expect("build chain");
        assert_eq!(
            families(&col, Style::Regular),
            [
                "Noto Emoji",
                "JetBrains Mono",
                "Symbols Nerd Font Mono",
                "Apple Color Emoji",
            ]
        );
        for style in [Style::Bold, Style::Italic, Style::BoldItalic] {
            assert_eq!(families(&col, style), ["Noto Emoji", "JetBrains Mono"]);
        }
        for style in Style::ALL {
            let fallbacks: Vec<bool> = col.list(style).iter().map(|e| e.fallback).collect();
            assert!(!fallbacks[0], "{style:?}: the configured font comes first");
            assert!(fallbacks[1..].iter().all(|&f| f), "{style:?}");
        }
    }

    /// What the configured font lacks comes from the built-in font in every style, and not
    /// from whichever installed font the system suggests.
    #[test]
    fn built_in_font_backs_every_style() {
        let col = Collection::new_with_family_styles(sparse_primary(), NOT_INSTALLED, 16.0)
            .expect("build chain");
        let mut resolver = crate::CodepointResolver::new(col);
        for style in Style::ALL {
            // U+1EA1 is Vietnamese.
            for c in ['A', '\u{1ea1}'] {
                let index = resolver.get_index(c as u32, style).expect("resolves");
                let face = resolver.collection().get_face(index).unwrap();
                assert_eq!(face.family_name(), "JetBrains Mono", "{c} in {style:?}");
                assert!(matches!(index, FontIndex::Face { style: s, .. } if s == style));
            }
        }
    }

    /// Bold italic is bold for a font that has only a regular face
    /// (`Collection.zig:424-465`).
    #[test]
    fn synthetic_bold_italic_is_bold() {
        let primary = Face::load_embedded(16.0).expect("primary");
        let col = Collection::new_with_family_styles(primary, NOT_INSTALLED, 16.0).unwrap();
        let ink = |style| ink_coverage(col.face_for_style(style).unwrap(), 'M');
        assert!(ink(Style::BoldItalic) > ink(Style::Italic));
        let width = |style| {
            let face = col.face_for_style(style).unwrap();
            face.rasterize(face.glyph_index('M').unwrap())
                .unwrap()
                .width
        };
        assert!(width(Style::BoldItalic) > width(Style::Bold), "slanted");
    }

    /// Without a font, or with one that isn't installed, the built-in fonts are all there.
    #[test]
    fn load_without_a_usable_family_has_the_built_in_fonts() {
        for family in [None, Some(""), Some(NOT_INSTALLED)] {
            let col = Collection::load(family, 16.0).expect("load");
            assert_eq!(col.primary().family_name(), "JetBrains Mono", "{family:?}");
            assert!(col.regular[0].fallback, "{family:?}");
            assert!(col.all_styles_populated(), "{family:?}");
            let symbols = "Symbols Nerd Font Mono".to_string();
            assert!(families(&col, Style::Regular).contains(&symbols));
        }
    }

    /// The built-in font has U+26A1 as text, which is an emoji by default. Without a
    /// configured font, it is an emoji as in Ghostty.
    #[test]
    fn default_font_leaves_emoji_to_the_emoji_font() {
        let primary = Face::load_embedded(16.0).expect("primary");
        assert!(primary.glyph_index('\u{26a1}').is_some());
        let col = Collection::new_with_default_fallbacks(primary, 16.0).expect("build chain");
        let mut resolver = crate::CodepointResolver::new(col);
        let index = resolver
            .get_index(0x26a1, Style::Regular)
            .expect("resolves");
        let face = resolver.collection().get_face(index).unwrap();
        assert_eq!(face.family_name(), "Apple Color Emoji");
    }

    // --- Named-family styled-face completion (family-styles chunk) ---

    const FIRA: &str = "FiraCode Nerd Font Mono";

    /// Total ink coverage of a glyph in a face (sum of Alpha8 bytes). Heavier
    /// (bolder) strokes cover more, so bold > regular for the same glyph.
    fn ink_coverage(face: &Face, c: char) -> u64 {
        let gid = face.glyph_index(c).expect("glyph exists");
        let bmp = face.rasterize(gid).expect("rasterize");
        bmp.data.iter().map(|&b| u64::from(b)).sum()
    }

    /// True if FiraCode Nerd Font Mono is installed (its regular member is
    /// discoverable). Tests that need the family SKIP gracefully otherwise.
    fn fira_installed() -> bool {
        crate::discovery::discover_family_style(FIRA, false, false, 16.0).is_some()
    }

    /// The configured-family chain resolves `Style::Bold` to FiraCode's *own*
    /// bold member — family name FiraCode, never JetBrains Mono. This is the
    /// core regression the family-styles chunk fixes.
    #[test]
    fn fira_bold_is_fira_not_jetbrains() {
        if !fira_installed() {
            eprintln!("SKIP: {FIRA} not installed; family-styled bold test skipped");
            return;
        }
        let primary = Face::load_by_name(FIRA, 16.0).expect("load FiraCode primary");
        assert!(
            primary.family_name().to_lowercase().contains("fira"),
            "primary should be FiraCode, got {:?}",
            primary.family_name()
        );

        let col = Collection::new_with_family_styles(primary, FIRA, 16.0).expect("build chain");

        // Bold slot 0 is FiraCode's own bold, not the embedded JetBrains Mono.
        let bold = col.face_for_style(Style::Bold).expect("bold populated");
        let bold_family = bold.family_name().to_lowercase();
        assert!(
            bold_family.contains("fira"),
            "bold face family should be FiraCode, got {:?}",
            bold.family_name()
        );
        assert!(
            !bold_family.contains("jetbrains"),
            "bold face must NOT be JetBrains Mono, got {:?}",
            bold.family_name()
        );

        // Every style is populated, and the embedded default chain sits behind
        // the configured faces (bold list has both the FiraCode bold and the
        // embedded fallback).
        assert!(col.all_styles_populated());
        assert!(
            col.bold.len() >= 2,
            "bold list should carry the FiraCode bold plus the embedded fallback"
        );
        assert!(
            !col.bold[0].fallback,
            "FiraCode bold is a non-fallback face"
        );
        assert!(
            col.bold.last().unwrap().fallback,
            "embedded bold is a fallback behind it"
        );
    }

    /// The styled *resolver path* (`discover_family_style` directly) returns
    /// FiraCode's bold member, mirroring `SharedGridSet`'s per-style discovery.
    #[test]
    fn fira_styled_resolver_returns_fira_bold() {
        if !fira_installed() {
            eprintln!("SKIP: {FIRA} not installed; styled resolver test skipped");
            return;
        }
        let bold = crate::discovery::discover_family_style(FIRA, true, false, 16.0)
            .expect("FiraCode has a real bold member");
        let name = bold.family_name().to_lowercase();
        assert!(
            name.contains("fira") && !name.contains("jetbrains"),
            "styled bold resolver should return FiraCode bold, got {:?}",
            bold.family_name()
        );
    }

    /// Offscreen ink-coverage: FiraCode's bold 'M' is measurably heavier than
    /// its regular 'M'.
    #[test]
    fn fira_bold_heavier_than_regular() {
        if !fira_installed() {
            eprintln!("SKIP: {FIRA} not installed; ink-coverage test skipped");
            return;
        }
        let primary = Face::load_by_name(FIRA, 16.0).expect("load FiraCode primary");
        let col = Collection::new_with_family_styles(primary, FIRA, 16.0).expect("build chain");

        let regular = ink_coverage(col.face_for_style(Style::Regular).unwrap(), 'M');
        let bold = ink_coverage(col.face_for_style(Style::Bold).unwrap(), 'M');
        eprintln!("FiraCode 'M' ink coverage: regular={regular} bold={bold}");
        assert!(
            bold > regular,
            "bold 'M' ({bold}) should be heavier than regular 'M' ({regular})"
        );
    }

    /// FiraCode has no italic member, so the italic slot is a *synthetic*
    /// (skewed) FiraCode — still FiraCode family, not JetBrains Mono — populated
    /// ahead of the embedded italic fallback.
    #[test]
    fn fira_italic_is_synthetic_fira() {
        if !fira_installed() {
            eprintln!("SKIP: {FIRA} not installed; synthetic-italic test skipped");
            return;
        }
        let primary = Face::load_by_name(FIRA, 16.0).expect("load FiraCode primary");
        let col = Collection::new_with_family_styles(primary, FIRA, 16.0).expect("build chain");

        let italic = col.face_for_style(Style::Italic).expect("italic populated");
        let fam = italic.family_name().to_lowercase();
        assert!(
            fam.contains("fira") && !fam.contains("jetbrains"),
            "synthetic italic should still be FiraCode, got {:?}",
            italic.family_name()
        );
        assert!(
            italic.glyph_index('a').is_some(),
            "synthetic italic renders"
        );
    }

    /// An unknown/uninstalled family name falls back per the ladder without
    /// panicking: discovery finds nothing for the styled slots, so bold is
    /// synthetic-bold of the given primary and every style is populated.
    #[test]
    fn unknown_family_falls_back_without_panic() {
        // `load_by_name` on a nonsense name yields the embedded JetBrains Mono;
        // we feed that as the primary and use a nonsense family for discovery.
        let primary =
            Face::load_by_name("ThisFontDoesNotExist98765", 16.0).expect("embedded fallback");
        let col = Collection::new_with_family_styles(primary, "ThisFontDoesNotExist98765", 16.0)
            .expect("build chain without panic");

        // No discovery match for any style → the synthetic ladder + embedded
        // chain still populate every slot.
        assert!(col.all_styles_populated());
        // Bold 'M' (synthetic-bold of the primary) is heavier than regular 'M'.
        let regular = ink_coverage(col.face_for_style(Style::Regular).unwrap(), 'M');
        let bold = ink_coverage(col.face_for_style(Style::Bold).unwrap(), 'M');
        assert!(
            bold > regular,
            "synthetic bold 'M' ({bold}) should be heavier than regular ({regular})"
        );
    }
}
