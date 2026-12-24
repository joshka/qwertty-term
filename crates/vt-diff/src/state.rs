//! Terminal state as a list of named aspects that can be compared one at a time.
//!
//! Comparing aspects separately means that a difference in one, such as how the formatter
//! writes blanks, does not hide a difference in another, such as which cells were erased.

use std::fmt;

use crate::case::{Case, Difference, Step};

macro_rules! aspects {
    ($($(#[$doc:meta])* $variant:ident = $name:literal, $lane:literal;)*) => {
        /// One separately compared part of a terminal's state.
        #[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub enum Aspect {
            $($(#[$doc])* $variant,)*
        }

        impl Aspect {
            /// Every aspect.
            pub const ALL: &'static [Aspect] = &[$(Aspect::$variant,)*];

            /// The name used in baselines and reports.
            pub fn name(self) -> &'static str {
                match self { $(Aspect::$variant => $name,)* }
            }

            /// The lane that owns the code behind it (`docs/plans/vt-1.1/README.md`).
            pub fn lane(self) -> &'static str {
                match self { $(Aspect::$variant => $lane,)* }
            }
        }
    };
}

aspects! {
    /// The Rust engine panicked.
    Panic = "panic", "any";
    /// Stored cells: text, width, style, hyperlink, protection and semantic content.
    Cells = "cells", "core";
    /// Stored row flags: wrapping, semantic prompt, Kitty placeholders.
    Rows = "rows", "core";
    /// Cursor position and pending wrap.
    Cursor = "cursor", "core";
    /// The style applied to the next printed character.
    Pen = "pen", "core";
    /// Active screen.
    Screen = "screen", "core";
    /// Row counts and scrollbar.
    Scrollback = "scrollback", "memory";
    /// Tab stops, margins, saved and default modes, and other terminal-wide settings.
    Settings = "settings", "core";
    /// Per-screen settings such as the saved cursor and charsets, and the screen not showing.
    Screens = "screens", "core";
    /// Every terminal mode the reference knows.
    Modes = "modes", "stream";
    /// Kitty keyboard flags, mouse shape and tracking, and what some keys and clicks send.
    Input = "input", "stream";
    /// Palette, foreground, background and cursor colors.
    Colors = "colors", "stream";
    /// Title and working directory.
    Metadata = "metadata", "protocols";
    /// Bytes written back to the program.
    Reply = "reply", "stream";
    /// Callbacks, in order: bells, resets, held frames, and changes of title and directory.
    Events = "events", "stream";
    /// Kitty images and placements.
    Images = "images", "graphics";
    /// Image storage of both screens: order, counters, animation, half-sent images and placements.
    ImageStorage = "image-storage", "graphics";
    /// What there is to draw, as the render state has it.
    Render = "render", "output";
    /// What each update of the render state said had changed.
    Dirty = "dirty", "output";
    /// What there is to draw after scrolling, selecting and resizing.
    View = "view", "output";
    /// Which rows kept their identity in each update of the render state.
    RowIds = "row-ids", "core";
    /// Formatter output as plain text.
    Plain = "format-plain", "output";
    /// Formatter output as escape sequences.
    Vt = "format-vt", "output";
    /// Formatter output as HTML.
    Html = "format-html", "output";
    /// Formatter output untrimmed, unwrapped, and for some selections, in every format.
    Options = "format-options", "output";
    /// Formatter output as escape sequences that also restore the terminal's other state.
    Extras = "format-extras", "output";
}

impl fmt::Display for Aspect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Captured state: one printable value per aspect.
///
/// Values are text so that a difference can be shown line by line without a printer per type.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct State(Vec<(Aspect, String)>);

impl State {
    /// Record the value of `aspect`.
    pub fn set(&mut self, aspect: Aspect, value: impl Into<String>) {
        self.0.push((aspect, value.into()));
    }

    /// The value of `aspect`, if it was captured.
    pub fn get(&self, aspect: Aspect) -> Option<&str> {
        self.0
            .iter()
            .find(|(a, _)| *a == aspect)
            .map(|(_, value)| value.as_str())
    }

    /// Every aspect on which `rust` differs from this reference state.
    pub fn differences(&self, rust: &State) -> Vec<Difference> {
        Aspect::ALL
            .iter()
            .filter(|aspect| self.get(**aspect) != rust.get(**aspect))
            .map(|&aspect| Difference {
                aspect,
                reference: self.get(aspect).unwrap_or("(not captured)").to_string(),
                rust: rust.get(aspect).unwrap_or("(not captured)").to_string(),
            })
            .collect()
    }
}

/// A stored cell in the form both engines print it.
#[derive(Debug, Clone, Default)]
pub(crate) struct CellText {
    /// 0 for codepoint, 1 for grapheme, 2 for palette background, 3 for RGB background.
    pub content: u32,
    /// All codepoints, or the background color.
    pub value: Vec<u32>,
    /// 0 for narrow, 1 for wide, 2 for spacer tail, 3 for spacer head.
    pub wide: u32,
    /// Protected from selective erase.
    pub protected: bool,
    /// 0 for output, 1 for input, 2 for prompt.
    pub semantic: u32,
    /// Style, empty for the default one.
    pub style: String,
    /// Hyperlink URI.
    pub link: Option<Vec<u8>>,
}

impl CellText {
    /// Write the cell at `x` to `out`; an unused cell writes nothing.
    pub fn write(&self, x: usize, out: &mut String) {
        use fmt::Write as _;
        let blank = self.value.iter().all(|v| *v == 0) && self.content < 2;
        if blank
            && self.wide == 0
            && !self.protected
            && self.semantic == 0
            && self.style.is_empty()
            && self.link.is_none()
        {
            return;
        }
        let _ = write!(out, " {x}:");
        match self.content {
            0 | 1 if blank => out.push('_'),
            0 | 1 => {
                for cp in &self.value {
                    match char::from_u32(*cp) {
                        Some(ch) => out.extend(ch.escape_debug()),
                        None => {
                            let _ = write!(out, "<{cp:x}>");
                        }
                    }
                }
            }
            tag => {
                let _ = write!(out, "bg{tag}{:?}", self.value);
            }
        }
        match self.wide {
            0 => {}
            1 => out.push_str("/wide"),
            2 => out.push_str("/tail"),
            _ => out.push_str("/head"),
        }
        if self.protected {
            out.push_str("/protected");
        }
        if self.semantic != 0 {
            let _ = write!(out, "/semantic{}", self.semantic);
        }
        if !self.style.is_empty() {
            let _ = write!(out, "[{}]", self.style);
        }
        if let Some(link) = &self.link {
            let _ = write!(out, "<{}>", crate::encode_escaped_stream(link));
        }
    }
}

/// A color in a style.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StyleColor {
    None,
    Palette(u8),
    Rgb(u8, u8, u8),
}

/// Print a style. `flags` uses the bit layout of `GhosttyStyleFlags`.
pub(crate) fn style_text(
    fg: StyleColor,
    bg: StyleColor,
    underline: StyleColor,
    flags: u16,
) -> String {
    use fmt::Write as _;
    if fg == StyleColor::None
        && bg == StyleColor::None
        && underline == StyleColor::None
        && flags == 0
    {
        return String::new();
    }
    const FLAGS: [&str; 8] = [
        "bold",
        "italic",
        "faint",
        "blink",
        "inverse",
        "invisible",
        "strike",
        "overline",
    ];
    let mut out = String::new();
    for (name, color) in [("fg", fg), ("bg", bg), ("ul", underline)] {
        let _ = match color {
            StyleColor::None => Ok(()),
            StyleColor::Palette(i) => write!(out, "{name}={i} "),
            StyleColor::Rgb(r, g, b) => write!(out, "{name}=#{r:02x}{g:02x}{b:02x} "),
        };
    }
    for (i, name) in FLAGS.iter().enumerate() {
        if flags & (1 << i) != 0 {
            let _ = write!(out, "{name} ");
        }
    }
    if flags >> 8 != 0 {
        let _ = write!(out, "underline{} ", flags >> 8);
    }
    out.pop();
    out
}

/// The modes to compare, as (value, is ANSI): every mode in `modes.h`.
pub(crate) const MODES: &[(u16, bool)] = &[
    (2, true),
    (4, true),
    (12, true),
    (20, true),
    (1, false),
    (3, false),
    (4, false),
    (5, false),
    (6, false),
    (7, false),
    (8, false),
    (9, false),
    (12, false),
    (25, false),
    (40, false),
    (45, false),
    (47, false),
    (66, false),
    (67, false),
    (69, false),
    (1000, false),
    (1002, false),
    (1003, false),
    (1004, false),
    (1005, false),
    (1006, false),
    (1007, false),
    (1015, false),
    (1016, false),
    (1035, false),
    (1036, false),
    (1039, false),
    (1045, false),
    (1047, false),
    (1048, false),
    (1049, false),
    (2004, false),
    (2026, false),
    (2027, false),
    (2031, false),
    (2033, false),
    (2048, false),
    (5522, false),
    (9001, false),
];

/// Print mode values, one per line. `None` means the engine does not know the mode.
pub(crate) fn modes_text(get: impl Fn(u16, bool) -> Option<bool>) -> String {
    MODES
        .iter()
        .map(|&(value, ansi)| {
            let kind = if ansi { "" } else { "?" };
            let state = match get(value, ansi) {
                Some(true) => "set",
                Some(false) => "reset",
                None => "unknown",
            };
            format!("{kind}{value} {state}\n")
        })
        .collect()
}

/// Print colors: the three dynamic ones, then each palette entry.
pub(crate) fn colors_text(
    dynamic: [Option<(u8, u8, u8)>; 3],
    palette: impl Iterator<Item = (u8, u8, u8)>,
) -> String {
    use fmt::Write as _;
    let mut out = String::with_capacity(256 * 12);
    for (name, color) in ["foreground", "background", "cursor"].iter().zip(dynamic) {
        let _ = match color {
            Some((r, g, b)) => writeln!(out, "{name} #{r:02x}{g:02x}{b:02x}"),
            None => writeln!(out, "{name} unset"),
        };
    }
    for (i, (r, g, b)) in palette.enumerate() {
        let _ = writeln!(out, "{i} #{r:02x}{g:02x}{b:02x}");
    }
    out
}

/// Cell size in pixels, given to both engines so that images have a size on the grid.
pub(crate) const CELL_SIZE: (u32, u32) = (10, 20);

/// Print a row's flags; a row with none writes nothing.
pub(crate) fn write_row(
    y: usize,
    wrap: bool,
    continuation: bool,
    prompt: u32,
    placeholder: bool,
    out: &mut String,
) {
    use fmt::Write as _;
    if !(wrap || continuation || placeholder) && prompt == 0 {
        return;
    }
    let _ = write!(out, "{y}");
    for (on, name) in [
        (wrap, " wrap"),
        (continuation, " continuation"),
        (placeholder, " placeholder"),
    ] {
        if on {
            out.push_str(name);
        }
    }
    if prompt != 0 {
        let _ = write!(out, " prompt{prompt}");
    }
    out.push('\n');
}

/// A stored Kitty image.
pub(crate) struct ImageText {
    pub id: u32,
    pub number: u32,
    pub size: (u32, u32),
    /// As in `GhosttyKittyImageFormat`.
    pub format: u32,
    pub data: Vec<u8>,
}

/// A Kitty image placement.
pub(crate) struct PlacementText {
    pub image: u32,
    pub placement: u32,
    pub is_virtual: bool,
    pub offset: (u32, u32),
    /// x, y, width and height as the program gave them.
    pub source: [u32; 4],
    /// Columns and rows as the program gave them.
    pub grid: (u32, u32),
    pub z: i32,
    /// Column and row in the whole screen, including scrollback.
    pub position: Option<(i64, i64)>,
    /// Drawn size in pixels.
    pub pixels: Option<(u32, u32)>,
    /// Cells covered.
    pub cells: Option<(u32, u32)>,
}

/// Print images and placements in a stable order.
pub(crate) fn images_text(images: Vec<ImageText>, placements: Vec<PlacementText>) -> String {
    let mut images: Vec<_> = images
        .into_iter()
        .map(|i| {
            let hash = i.data.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, b| {
                (hash ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
            });
            format!(
                "image {} number {} size {:?} format {} bytes {} hash {hash:016x}\n",
                i.id,
                i.number,
                i.size,
                i.format,
                i.data.len()
            )
        })
        .collect();
    images.sort();
    let mut placements: Vec<_> = placements
        .into_iter()
        .map(|p| {
            format!(
                "placement {} {} virtual {} at {:?} offset {:?} source {:?} grid {:?} z {} \
                 pixels {:?} cells {:?}\n",
                p.image,
                p.placement,
                p.is_virtual,
                p.position,
                p.offset,
                p.source,
                p.grid,
                p.z,
                p.pixels,
                p.cells
            )
        })
        .collect();
    placements.sort();
    images.concat() + &placements.concat()
}

/// Image IDs to look for. The C API can only look an image up by ID, so images without a placement
/// are compared for the IDs that the engine assigns and every number that `case` gives as one.
pub(crate) fn image_ids(case: &Case) -> Vec<u32> {
    let mut input = Vec::new();
    for step in &case.steps {
        if let Step::Feed(bytes) = step {
            input.extend_from_slice(bytes);
        }
    }
    let mut ids: Vec<u32> = (0..=64).chain(0x7fff_fff0..=0x8000_0010).collect();
    for (at, _) in input.windows(2).enumerate().filter(|(_, w)| w == b"i=") {
        let digits = input[at + 2..].iter().take_while(|b| b.is_ascii_digit());
        let digits: String = digits.map(|b| char::from(*b)).collect();
        ids.extend(digits.parse::<u32>());
    }
    ids
}

/// Print replies, one sequence per line. The XTVERSION reply names the product, which differs on
/// purpose, so the name is left out.
pub(crate) fn reply_text(bytes: &[u8]) -> String {
    let text = crate::encode_escaped_stream(bytes);
    let mut out = String::new();
    let mut rest = text.as_str();
    while let Some((before, after)) = rest.split_once("\\eP>|") {
        out.push_str(before);
        out.push_str("\\eP>|(name)");
        rest = after.find("\\e").map_or("", |end| &after[end..]);
    }
    out.push_str(rest);
    out.replace("\\e", "\n\\e")
}
