//! Cell style value type and its ref-counted set. Port of `src/terminal/style.zig`.
//!
//! A [`Style`] bundles fg/bg/underline colors and [`Flags`]. The
//! **default style is ID 0 by convention** ([`DEFAULT_ID`]) — default-styled
//! cells never touch the set. [`StyleSet`] deduplicates and ref-counts styles.
//!
//! [`Style::bits`] packs the field-based Rust representation into the canonical
//! 1.1 `u128` for hashing and interchange. Inactive enum payloads and padding
//! are never read from memory.

use std::fmt;

use crate::color::{BRIGHT_BLACK_OFFSET, Palette, Rgb};
use crate::sgr::{self, Attribute};

use super::ref_set::{RefCountedSet, SetContext};
use super::size::StyleCountInt;

/// The unique identifier for a style. Port of `style.zig` `Id`.
pub type Id = StyleCountInt;

/// The ID used for default styling. Port of `style.zig` `default_id`.
pub const DEFAULT_ID: Id = 0;

/// The underline style. Port of `sgr.zig` `Attribute.Underline` (`enum(u3)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Underline {
    #[default]
    None = 0,
    Single = 1,
    Double = 2,
    Curly = 3,
    Dotted = 4,
    Dashed = 5,
}

/// A source-tracked SGR color. Port of `style.zig` `Style.Color`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Color {
    #[default]
    None,
    Palette(u8),
    Rgb(Rgb),
}

impl Color {
    /// The tag occupies the low byte. Unused payload bytes must be zero.
    const fn bits(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Palette(index) => u32::from_le_bytes([1, index, 0, 0]),
            Self::Rgb(rgb) => u32::from_le_bytes([2, rgb.r, rgb.g, rgb.b]),
        }
    }

    fn from_bits(bits: u32) -> Option<Self> {
        match bits.to_le_bytes() {
            [0, 0, 0, 0] => Some(Self::None),
            [1, index, 0, 0] => Some(Self::Palette(index)),
            [2, r, g, b] => Some(Self::Rgb(Rgb::new(r, g, b))),
            _ => None,
        }
    }
}

/// On/off (and underline) style attributes. Port of `style.zig` `Style.Flags`
/// (`packed struct(u16)`), encoded LSB-first to match the Zig bit layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Flags {
    pub bold: bool,
    pub italic: bool,
    pub faint: bool,
    pub blink: bool,
    pub inverse: bool,
    pub invisible: bool,
    pub strikethrough: bool,
    pub overline: bool,
    pub underline: Underline,
}

impl Flags {
    const fn bits(self) -> u16 {
        (self.bold as u16)
            | (self.italic as u16) << 1
            | (self.faint as u16) << 2
            | (self.blink as u16) << 3
            | (self.inverse as u16) << 4
            | (self.invisible as u16) << 5
            | (self.strikethrough as u16) << 6
            | (self.overline as u16) << 7
            | (self.underline as u16) << 8
    }

    fn from_bits(bits: u32) -> Option<Self> {
        // Include the high padding in the match to reject noncanonical styles.
        let underline = match bits >> 8 {
            0 => Underline::None,
            1 => Underline::Single,
            2 => Underline::Double,
            3 => Underline::Curly,
            4 => Underline::Dotted,
            5 => Underline::Dashed,
            _ => return None,
        };
        Some(Self {
            bold: bits & 1 != 0,
            italic: bits & 2 != 0,
            faint: bits & 4 != 0,
            blink: bits & 8 != 0,
            inverse: bits & 16 != 0,
            invisible: bits & 32 != 0,
            strikethrough: bits & 64 != 0,
            overline: bits & 128 != 0,
            underline,
        })
    }
}

/// The style attributes for a cell. Port of `style.zig` `Style`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Style {
    pub fg_color: Color,
    pub bg_color: Color,
    pub underline_color: Color,
    pub flags: Flags,
}

/// The color to use for bold text. Port of `style.zig` `BoldColor`.
#[derive(Debug, Clone, Copy)]
pub enum BoldColor {
    Color(Rgb),
    Bright,
}

/// Options for [`Style::fg`]. Port of `style.zig` `Style.Fg`.
pub struct Fg<'a> {
    /// Default fg color if the style specifies none.
    pub default: Rgb,
    /// The active palette for mapping palette indices.
    pub palette: &'a Palette,
    /// Optional bold-text color.
    pub bold: Option<BoldColor>,
}

impl Style {
    /// Canonical 1.1 packed representation (style.zig:23-46).
    pub const fn bits(self) -> u128 {
        self.fg_color.bits() as u128
            | (self.bg_color.bits() as u128) << 32
            | (self.underline_color.bits() as u128) << 64
            | (self.flags.bits() as u128) << 96
    }

    /// Decode a packed style, rejecting unknown tags and nonzero unused bits.
    pub fn from_bits(bits: u128) -> Option<Self> {
        Some(Self {
            fg_color: Color::from_bits(bits as u32)?,
            bg_color: Color::from_bits((bits >> 32) as u32)?,
            underline_color: Color::from_bits((bits >> 64) as u32)?,
            flags: Flags::from_bits((bits >> 96) as u32)?,
        })
    }

    /// Apply a single SGR attribute. Port of `Style.withAttribute`.
    #[must_use]
    pub fn with_attribute(mut self, attr: Attribute<'_>) -> Self {
        self.apply(attr);
        self
    }

    /// Apply a single SGR attribute in place. Copying the style for every
    /// attribute is slow, because each copy reads what was just written.
    #[inline]
    pub(crate) fn apply(&mut self, attr: Attribute<'_>) {
        match attr {
            Attribute::Unknown(_) => {}
            Attribute::Unset => *self = Self::default(),
            Attribute::Bold => self.flags.bold = true,
            Attribute::ResetBold => {
                self.flags.bold = false;
                self.flags.faint = false;
            }
            Attribute::Italic => self.flags.italic = true,
            Attribute::ResetItalic => self.flags.italic = false,
            Attribute::Faint => self.flags.faint = true,
            Attribute::Underline(v) => {
                self.flags.underline = match v {
                    sgr::Underline::None => Underline::None,
                    sgr::Underline::Single => Underline::Single,
                    sgr::Underline::Double => Underline::Double,
                    sgr::Underline::Curly => Underline::Curly,
                    sgr::Underline::Dotted => Underline::Dotted,
                    sgr::Underline::Dashed => Underline::Dashed,
                }
            }
            Attribute::UnderlineColor(rgb) => self.underline_color = Color::Rgb(rgb),
            Attribute::UnderlineColor256(idx) => self.underline_color = Color::Palette(idx),
            Attribute::ResetUnderlineColor => self.underline_color = Color::None,
            Attribute::Overline => self.flags.overline = true,
            Attribute::ResetOverline => self.flags.overline = false,
            Attribute::Blink => self.flags.blink = true,
            Attribute::ResetBlink => self.flags.blink = false,
            Attribute::Inverse => self.flags.inverse = true,
            Attribute::ResetInverse => self.flags.inverse = false,
            Attribute::Invisible => self.flags.invisible = true,
            Attribute::ResetInvisible => self.flags.invisible = false,
            Attribute::Strikethrough => self.flags.strikethrough = true,
            Attribute::ResetStrikethrough => self.flags.strikethrough = false,
            Attribute::DirectColorFg(rgb) => self.fg_color = Color::Rgb(rgb),
            Attribute::DirectColorBg(rgb) => self.bg_color = Color::Rgb(rgb),
            Attribute::Fg8(n) | Attribute::Fg8Bright(n) => self.fg_color = Color::Palette(n as u8),
            Attribute::Bg8(n) | Attribute::Bg8Bright(n) => self.bg_color = Color::Palette(n as u8),
            Attribute::Fg256(idx) => self.fg_color = Color::Palette(idx),
            Attribute::Bg256(idx) => self.bg_color = Color::Palette(idx),
            Attribute::ResetFg => self.fg_color = Color::None,
            Attribute::ResetBg => self.bg_color = Color::None,
        }
    }

    /// True if this is the default style. Port of `Style.default`.
    pub fn is_default(&self) -> bool {
        *self == Style::default()
    }

    /// The background color of `cell`, which has this style. A cell that only holds a background
    /// color has the default style, and its color comes from the cell. Port of `Style.bg`.
    pub fn bg(&self, cell: &super::Cell, palette: &Palette) -> Option<Rgb> {
        match cell.content_tag() {
            super::ContentTag::BgColorPalette => Some(palette[cell.color_palette() as usize]),
            super::ContentTag::BgColorRgb => {
                let (r, g, b) = cell.color_rgb();
                Some(Rgb::new(r, g, b))
            }
            _ => match self.bg_color {
                Color::None => None,
                Color::Palette(idx) => Some(palette[idx as usize]),
                Color::Rgb(rgb) => Some(rgb),
            },
        }
    }

    /// The bg-color-only [`Cell`](super::Cell) representing this style's background, or
    /// `None` if the style has no explicit background. Port of `Style.bgCell`.
    ///
    /// Used by the erase/clear paths to preserve the active background color
    /// when blanking cells (`Screen::blank_cell`).
    pub fn bg_cell(&self) -> Option<super::Cell> {
        match self.bg_color {
            Color::None => None,
            Color::Palette(idx) => {
                let mut c = super::Cell::default();
                c.set_color_palette(idx);
                Some(c)
            }
            Color::Rgb(rgb) => {
                let mut c = super::Cell::default();
                c.set_color_rgb(rgb.r, rgb.g, rgb.b);
                Some(c)
            }
        }
    }

    /// Resolve the underline color. Port of `Style.underlineColor`.
    pub fn underline_color(&self, palette: &Palette) -> Option<Rgb> {
        match self.underline_color {
            Color::None => None,
            Color::Palette(idx) => Some(palette[idx as usize]),
            Color::Rgb(rgb) => Some(rgb),
        }
    }

    /// Resolve the fg color given palette + options. Port of `Style.fg`.
    pub fn fg(&self, opts: &Fg) -> Rgb {
        match self.fg_color {
            Color::None => {
                if self.flags.bold
                    && let Some(bold) = opts.bold
                {
                    match bold {
                        BoldColor::Bright => {}
                        BoldColor::Color(v) => return v,
                    }
                }
                opts.default
            }
            Color::Palette(idx) => {
                if self.flags.bold && opts.bold.is_some() {
                    let bright_offset = BRIGHT_BLACK_OFFSET;
                    if idx < bright_offset {
                        return opts.palette[(idx + bright_offset) as usize];
                    }
                }
                opts.palette[idx as usize]
            }
            Color::Rgb(rgb) => {
                if self.flags.bold
                    && rgb == opts.default
                    && let Some(bold) = opts.bold
                {
                    match bold {
                        BoldColor::Color(v) => return v,
                        BoldColor::Bright => {}
                    }
                }
                rgb
            }
        }
    }

    /// Hash the packed style (style.zig:658). Mixing the high half first
    /// distinguishes the same color in foreground and underline positions.
    pub fn hash(&self) -> u64 {
        let bits = self.bits();
        let high = (bits >> 64) as u64;
        let mut x = bits as u64 ^ high.wrapping_mul(0x9e37_79b9_7f4a_7c15);
        // Zig 0.17.1 std.hash.int(u64), lib/std/hash.zig:91.
        const MIX: u64 = 0xbea2_25f9_eb34_556d;
        x = (x ^ (x >> 32)).wrapping_mul(MIX);
        x = (x ^ (x >> 29)).wrapping_mul(MIX);
        x = (x ^ (x >> 32)).wrapping_mul(MIX);
        x ^ (x >> 29)
    }

    /// Render as VT/SGR sequences (always resets first). Port of `formatterVt`.
    /// `palette`, if set, expands palette colors to RGB.
    pub fn format_vt(&self, palette: Option<&Palette>) -> String {
        // At most 43 bytes of reset and flags plus three 19-byte RGB sequences.
        let mut out = String::with_capacity(100);
        // Always reset; styles are self-contained.
        out.push_str("\x1b[0m");
        if self.flags.bold {
            out.push_str("\x1b[1m");
        }
        if self.flags.faint {
            out.push_str("\x1b[2m");
        }
        if self.flags.italic {
            out.push_str("\x1b[3m");
        }
        if self.flags.blink {
            out.push_str("\x1b[5m");
        }
        if self.flags.inverse {
            out.push_str("\x1b[7m");
        }
        if self.flags.invisible {
            out.push_str("\x1b[8m");
        }
        if self.flags.strikethrough {
            out.push_str("\x1b[9m");
        }
        if self.flags.overline {
            out.push_str("\x1b[53m");
        }
        match self.flags.underline {
            Underline::None => {}
            Underline::Single => out.push_str("\x1b[4m"),
            Underline::Double => out.push_str("\x1b[4:2m"),
            Underline::Curly => out.push_str("\x1b[4:3m"),
            Underline::Dotted => out.push_str("\x1b[4:4m"),
            Underline::Dashed => out.push_str("\x1b[4:5m"),
        }
        Self::format_vt_color(&mut out, "\x1b[38", self.fg_color, palette);
        Self::format_vt_color(&mut out, "\x1b[48", self.bg_color, palette);
        Self::format_vt_color(&mut out, "\x1b[58", self.underline_color, palette);
        out
    }

    fn format_vt_color(out: &mut String, prefix: &str, value: Color, palette: Option<&Palette>) {
        let rgb = match value {
            Color::None => return,
            Color::Palette(idx) => match palette {
                Some(p) => p[idx as usize],
                None => {
                    out.push_str(prefix);
                    out.push_str(";5;");
                    push_decimal(out, idx);
                    out.push('m');
                    return;
                }
            },
            Color::Rgb(rgb) => rgb,
        };
        out.push_str(prefix);
        out.push_str(";2;");
        push_decimal(out, rgb.r);
        out.push(';');
        push_decimal(out, rgb.g);
        out.push(';');
        push_decimal(out, rgb.b);
        out.push('m');
    }

    /// Render as inline CSS properties. Port of `formatterHtml`. `palette`, if
    /// set, expands palette colors to RGB instead of CSS variables.
    pub fn format_html(&self, palette: Option<&Palette>) -> String {
        let mut out = String::new();
        Self::format_html_color(&mut out, "color", self.fg_color, palette);
        Self::format_html_color(&mut out, "background-color", self.bg_color, palette);
        Self::format_html_color(
            &mut out,
            "text-decoration-color",
            self.underline_color,
            palette,
        );

        let has_line = self.flags.underline != Underline::None
            || self.flags.strikethrough
            || self.flags.overline
            || self.flags.blink;
        if has_line {
            out.push_str("text-decoration-line:");
            if self.flags.underline != Underline::None {
                out.push_str(" underline");
            }
            if self.flags.strikethrough {
                out.push_str(" line-through");
            }
            if self.flags.overline {
                out.push_str(" overline");
            }
            if self.flags.blink {
                out.push_str(" blink");
            }
            out.push(';');
        }

        match self.flags.underline {
            Underline::None => {}
            Underline::Single => out.push_str("text-decoration-style: solid;"),
            Underline::Double => out.push_str("text-decoration-style: double;"),
            Underline::Curly => out.push_str("text-decoration-style: wavy;"),
            Underline::Dotted => out.push_str("text-decoration-style: dotted;"),
            Underline::Dashed => out.push_str("text-decoration-style: dashed;"),
        }

        if self.flags.bold {
            out.push_str("font-weight: bold;");
        }
        if self.flags.italic {
            out.push_str("font-style: italic;");
        }
        if self.flags.faint {
            out.push_str("opacity: 0.5;");
        }
        if self.flags.invisible {
            out.push_str("visibility: hidden;");
        }
        if self.flags.inverse {
            out.push_str("filter: invert(100%);");
        }
        out
    }

    fn format_html_color(out: &mut String, property: &str, c: Color, palette: Option<&Palette>) {
        let rgb = match c {
            Color::None => return,
            Color::Palette(idx) => match palette {
                Some(p) => p[idx as usize],
                None => {
                    out.push_str(property);
                    out.push_str(": var(--vt-palette-");
                    push_decimal(out, idx);
                    out.push_str(");");
                    return;
                }
            },
            Color::Rgb(rgb) => rgb,
        };
        out.push_str(property);
        out.push_str(": rgb(");
        push_decimal(out, rgb.r);
        out.push_str(", ");
        push_decimal(out, rgb.g);
        out.push_str(", ");
        push_decimal(out, rgb.b);
        out.push_str(");");
    }
}

/// Append a color component without invoking the general-purpose formatter.
fn push_decimal(out: &mut String, value: u8) {
    if value >= 100 {
        out.push(char::from(b'0' + value / 100));
    }
    if value >= 10 {
        out.push(char::from(b'0' + (value / 10) % 10));
    }
    out.push(char::from(b'0' + value % 10));
}

impl fmt::Display for Style {
    /// Debug-friendly formatting showing only non-default attributes. Port of
    /// `Style.format`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Style {{ {:?}, {:?}, {:?}, {:?} }}",
            self.fg_color, self.bg_color, self.underline_color, self.flags
        )
    }
}

/// The [`SetContext`] for styles: stateless, hashing via [`Style::hash`].
#[derive(Default)]
pub struct StyleContext;

impl SetContext<Style> for StyleContext {
    fn hash(&self, _base: *const u8, value: &Style) -> u64 {
        value.hash()
    }
    fn eql(&self, _base: *const u8, a: &Style, b: &Style) -> bool {
        a == b
    }
}

/// The deduplicating, ref-counted set of styles. Port of `style.zig` `Set`.
pub type StyleSet = RefCountedSet<Style, Id, StyleContext>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::size::OffsetBuf;

    fn set_with<F: FnOnce(&mut StyleSet, *mut u8)>(cap: usize, f: F) {
        let layout = StyleSet::layout(cap);
        let mut backing = vec![0u8; layout.total_size + StyleSet::base_align()];
        let off = backing.as_ptr().align_offset(StyleSet::base_align());
        let base = unsafe { backing.as_mut_ptr().add(off) };
        // SAFETY: base aligned and layout.total_size bytes available.
        let mut set = unsafe { StyleSet::init(OffsetBuf::new(base), layout, StyleContext) };
        f(&mut set, base);
    }

    // Port of style.zig "Set basic usage".
    #[test]
    fn set_basic_usage() {
        set_with(16, |set, base| unsafe {
            let style = Style {
                flags: Flags {
                    bold: true,
                    ..Default::default()
                },
                ..Default::default()
            };
            let style2 = Style {
                flags: Flags {
                    italic: true,
                    ..Default::default()
                },
                ..Default::default()
            };

            let id = set.add(base, style).unwrap();
            assert!(id > 0);

            let id2 = set.add(base, style).unwrap();
            assert_eq!(id, id2);

            {
                let v = &*set.get(base, id);
                assert!(v.flags.bold);
            }

            let id_b = set.add(base, style2).unwrap();
            {
                let v = &*set.get(base, id_b);
                assert!(v.flags.italic);
            }

            assert_eq!(set.ref_count(base, id), 2);
            assert_eq!(set.ref_count(base, id_b), 1);

            set.release(base, id);
            assert_eq!(set.ref_count(base, id), 1);
            set.release(base, id_b);
            assert_eq!(set.ref_count(base, id_b), 0);

            set.release(base, id);
            assert_eq!(set.ref_count(base, id), 0);
        });
    }

    // Port of style.zig "Set capacities".
    #[test]
    fn set_capacities() {
        let _ = StyleSet::layout(16384);
    }

    // Port of style.zig "Set zero capacity" (upstream e44f5cb0f). A
    // zero-capacity set is a valid special case (`layout(0)`), produced in
    // practice for pages with exact capacities where no cell is styled
    // (`Page::exact_row_capacity`). Lookups must NOT probe the zero-size
    // table: `table[0]` would index a zero-length slice (a bounds panic
    // here; an OOB read in upstream Zig). The backing is filled with 0xFF to
    // simulate the set being embedded in a larger structure (e.g. a Page)
    // where other data — an all-ones grapheme bitmap upstream — follows it.
    #[test]
    fn set_zero_capacity() {
        let layout = StyleSet::layout(0);
        assert_eq!(layout.total_size, 0);

        // Nonzero, 0xFF-filled buffer standing in for adjacent memory.
        let mut backing = vec![0xFFu8; 64 + StyleSet::base_align()];
        let off = backing.as_ptr().align_offset(StyleSet::base_align());
        let base = unsafe { backing.as_mut_ptr().add(off) };
        // SAFETY: base aligned; a zero-capacity layout needs no storage.
        let mut set = unsafe { StyleSet::init(OffsetBuf::new(base), layout, StyleContext) };

        let style = Style {
            flags: Flags {
                bold: true,
                ..Default::default()
            },
            ..Default::default()
        };

        // Lookup must return None without touching the table (no panic/OOB).
        assert_eq!(unsafe { set.lookup(base, &style) }, None);

        // add() looks up first, then correctly reports OutOfMemory for a
        // zero-capacity set (it can hold nothing).
        assert!(matches!(
            unsafe { set.add(base, style) },
            Err(crate::page::ref_set::AddError::OutOfMemory)
        ));
    }

    // Port of style.zig "Style VT formatting *" tests (consolidated).
    #[test]
    fn vt_formatting() {
        let s = |style: Style| style.format_vt(None);
        assert_eq!(s(Style::default()), "\x1b[0m");
        assert_eq!(
            s(Style {
                flags: Flags {
                    bold: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[1m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    faint: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[2m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    italic: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[3m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    blink: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[5m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    inverse: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[7m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    invisible: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[8m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    strikethrough: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[9m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    overline: true,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[53m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    underline: Underline::Single,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[4m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    underline: Underline::Double,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[4:2m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    underline: Underline::Curly,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[4:3m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    underline: Underline::Dotted,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[4:4m"
        );
        assert_eq!(
            s(Style {
                flags: Flags {
                    underline: Underline::Dashed,
                    ..Default::default()
                },
                ..Default::default()
            }),
            "\x1b[0m\x1b[4:5m"
        );
    }

    // Port of style.zig fg/bg/underline VT color tests.
    #[test]
    fn vt_formatting_colors() {
        assert_eq!(
            Style {
                fg_color: Color::Palette(42),
                ..Default::default()
            }
            .format_vt(None),
            "\x1b[0m\x1b[38;5;42m"
        );
        assert_eq!(
            Style {
                fg_color: Color::Rgb(Rgb::new(255, 128, 64)),
                ..Default::default()
            }
            .format_vt(None),
            "\x1b[0m\x1b[38;2;255;128;64m"
        );
        assert_eq!(
            Style {
                bg_color: Color::Palette(7),
                ..Default::default()
            }
            .format_vt(None),
            "\x1b[0m\x1b[48;5;7m"
        );
        assert_eq!(
            Style {
                bg_color: Color::Rgb(Rgb::new(32, 64, 96)),
                ..Default::default()
            }
            .format_vt(None),
            "\x1b[0m\x1b[48;2;32;64;96m"
        );
        assert_eq!(
            Style {
                underline_color: Color::Palette(15),
                ..Default::default()
            }
            .format_vt(None),
            "\x1b[0m\x1b[58;5;15m"
        );
        assert_eq!(
            Style {
                underline_color: Color::Rgb(Rgb::new(200, 100, 50)),
                ..Default::default()
            }
            .format_vt(None),
            "\x1b[0m\x1b[58;2;200;100;50m"
        );
    }

    // Port of style.zig "Style VT formatting multiple flags" / "all flags" /
    // "combined colors and flags" / "all colors rgb" / "all colors palette".
    #[test]
    fn vt_formatting_combinations() {
        assert_eq!(
            Style {
                flags: Flags {
                    bold: true,
                    italic: true,
                    underline: Underline::Single,
                    ..Default::default()
                },
                ..Default::default()
            }
            .format_vt(None),
            "\x1b[0m\x1b[1m\x1b[3m\x1b[4m"
        );
        assert_eq!(
            Style {
                flags: Flags {
                    bold: true,
                    faint: true,
                    italic: true,
                    blink: true,
                    inverse: true,
                    invisible: true,
                    strikethrough: true,
                    overline: true,
                    underline: Underline::Curly,
                },
                ..Default::default()
            }
            .format_vt(None),
            "\x1b[0m\x1b[1m\x1b[2m\x1b[3m\x1b[5m\x1b[7m\x1b[8m\x1b[9m\x1b[53m\x1b[4:3m"
        );
        assert_eq!(
            Style {
                fg_color: Color::Rgb(Rgb::new(255, 0, 0)),
                bg_color: Color::Palette(8),
                underline_color: Color::Rgb(Rgb::new(0, 255, 0)),
                flags: Flags {
                    bold: true,
                    italic: true,
                    underline: Underline::Double,
                    ..Default::default()
                },
            }
            .format_vt(None),
            "\x1b[0m\x1b[1m\x1b[3m\x1b[4:2m\x1b[38;2;255;0;0m\x1b[48;5;8m\x1b[58;2;0;255;0m"
        );
        assert_eq!(
            Style {
                fg_color: Color::Rgb(Rgb::new(10, 20, 30)),
                bg_color: Color::Rgb(Rgb::new(40, 50, 60)),
                underline_color: Color::Rgb(Rgb::new(70, 80, 90)),
                ..Default::default()
            }
            .format_vt(None),
            "\x1b[0m\x1b[38;2;10;20;30m\x1b[48;2;40;50;60m\x1b[58;2;70;80;90m"
        );
        assert_eq!(
            Style {
                fg_color: Color::Palette(1),
                bg_color: Color::Palette(2),
                underline_color: Color::Palette(3),
                ..Default::default()
            }
            .format_vt(None),
            "\x1b[0m\x1b[38;5;1m\x1b[48;5;2m\x1b[58;5;3m"
        );
    }

    // Port of style.zig "Style VT formatting palette with palette set emits rgb"
    // and "all palette colors with palette set".
    #[test]
    fn vt_formatting_palette_expansion() {
        assert_eq!(
            Style {
                fg_color: Color::Palette(1),
                ..Default::default()
            }
            .format_vt(Some(&crate::color::DEFAULT)),
            "\x1b[0m\x1b[38;2;204;102;102m"
        );
        assert_eq!(
            Style {
                fg_color: Color::Palette(1),
                bg_color: Color::Palette(2),
                underline_color: Color::Palette(3),
                ..Default::default()
            }
            .format_vt(Some(&crate::color::DEFAULT)),
            "\x1b[0m\x1b[38;2;204;102;102m\x1b[48;2;181;189;104m\x1b[58;2;240;198;116m"
        );
    }

    // Port of style.zig "Style HTML formatting *" tests.
    #[test]
    fn html_formatting() {
        assert_eq!(
            Style {
                flags: Flags {
                    bold: true,
                    ..Default::default()
                },
                ..Default::default()
            }
            .format_html(None),
            "font-weight: bold;"
        );
        assert_eq!(
            Style {
                fg_color: Color::Rgb(Rgb::new(255, 128, 64)),
                ..Default::default()
            }
            .format_html(None),
            "color: rgb(255, 128, 64);"
        );
        assert_eq!(
            Style {
                bg_color: Color::Palette(7),
                ..Default::default()
            }
            .format_html(None),
            "background-color: var(--vt-palette-7);"
        );

        let combined = Style {
            fg_color: Color::Rgb(Rgb::new(255, 0, 0)),
            bg_color: Color::Rgb(Rgb::new(0, 0, 255)),
            flags: Flags {
                bold: true,
                italic: true,
                ..Default::default()
            },
            ..Default::default()
        }
        .format_html(None);
        assert!(combined.contains("color: rgb(255, 0, 0);"));
        assert!(combined.contains("background-color: rgb(0, 0, 255);"));
        assert!(combined.contains("font-weight: bold;"));
        assert!(combined.contains("font-style: italic;"));

        let single = Style {
            flags: Flags {
                underline: Underline::Single,
                ..Default::default()
            },
            ..Default::default()
        }
        .format_html(None);
        assert!(single.contains("text-decoration-line: underline;"));
        assert!(single.contains("text-decoration-style: solid;"));

        let multi = Style {
            flags: Flags {
                underline: Underline::Curly,
                strikethrough: true,
                overline: true,
                ..Default::default()
            },
            ..Default::default()
        }
        .format_html(None);
        assert!(multi.contains("text-decoration-line: underline line-through overline;"));
        assert!(multi.contains("text-decoration-style: wavy;"));

        assert_eq!(
            Style {
                bg_color: Color::Palette(7),
                ..Default::default()
            }
            .format_html(Some(&crate::color::DEFAULT)),
            "background-color: rgb(197, 200, 198);"
        );
        assert_eq!(
            Style {
                fg_color: Color::Palette(1),
                bg_color: Color::Palette(2),
                underline_color: Color::Palette(3),
                ..Default::default()
            }
            .format_html(Some(&crate::color::DEFAULT)),
            "color: rgb(204, 102, 102);background-color: rgb(181, 189, 104);text-decoration-color: rgb(240, 198, 116);"
        );
    }

    #[test]
    fn color_constructors_leave_unused_bits_zero() {
        assert_eq!(Color::None.bits(), 0);
        assert_eq!(Color::Palette(42).bits(), 0x0000_2a01);
        assert_eq!(Color::Rgb(Rgb::new(1, 2, 3)).bits(), 0x0302_0102);
    }

    #[test]
    fn packed_style_round_trip() {
        assert_eq!(Style::default().bits(), 0);
        let style = Style {
            fg_color: Color::Palette(42),
            bg_color: Color::Rgb(Rgb::new(1, 2, 3)),
            underline_color: Color::Palette(0),
            flags: Flags {
                bold: true,
                overline: true,
                underline: Underline::Curly,
                ..Default::default()
            },
        };
        assert_eq!(style.bits(), 0x0000_0381_0000_0001_0302_0102_0000_2a01);
        // style.zig:658 with Zig 0.17.1 std.hash.int.
        assert_eq!(style.hash(), 0x3dd3_54bf_9aad_f1c5);
        for flags in 0..=0x5ffu128 {
            let bits = (style.bits() & ((1 << 96) - 1)) | flags << 96;
            let decoded = Style::from_bits(bits).unwrap();
            assert_eq!(decoded.bits(), bits);
        }
        assert_eq!(Style::from_bits(style.bits()), Some(style));
    }

    #[test]
    fn packed_style_rejects_invalid_bits() {
        for shift in [0, 32, 64] {
            for color in [3u128, 0x100, 0x1_0001, 0xff00_0001] {
                assert_eq!(Style::from_bits(color << shift), None);
            }
        }
        for flags in [0x600u128, 0x700, 0x800, 0x1_0000, 0x8000_0000] {
            assert_eq!(Style::from_bits(flags << 96), None);
        }
    }

    #[test]
    fn hash_distinguishes_same_value_in_different_fields() {
        let d = Style::default();
        let p = Color::Palette(1);
        let rgb = Color::Rgb(Rgb::new(1, 2, 3));
        let styles = [
            d,
            Style { fg_color: p, ..d },
            Style { bg_color: p, ..d },
            Style {
                underline_color: p,
                ..d
            },
            Style { fg_color: rgb, ..d },
            Style {
                underline_color: rgb,
                ..d
            },
            d.with_attribute(Attribute::Bold),
            d.with_attribute(Attribute::Underline(sgr::Underline::Single)),
            Style {
                fg_color: p,
                underline_color: p,
                ..d
            },
            d.with_attribute(Attribute::Bg256(0))
                .with_attribute(Attribute::Bold),
        ];
        for (i, a) in styles.iter().enumerate() {
            assert_eq!(a.hash(), Style::from_bits(a.bits()).unwrap().hash());
            for b in &styles[i + 1..] {
                assert_ne!(a, b);
                assert_ne!(a.hash(), b.hash());
            }
        }
    }

    #[test]
    fn reset_bold_clears_bold_and_faint_only() {
        let italic = Style::default().with_attribute(Attribute::Italic);
        let style = italic
            .with_attribute(Attribute::Bold)
            .with_attribute(Attribute::Faint);
        assert!(style.flags.bold && style.flags.faint);
        assert_eq!(style.with_attribute(Attribute::ResetBold), italic);
    }

    #[test]
    fn decimal_color_components() {
        for value in 0..=255 {
            let mut out = String::new();
            push_decimal(&mut out, value);
            assert_eq!(out, value.to_string());
        }
    }
}
