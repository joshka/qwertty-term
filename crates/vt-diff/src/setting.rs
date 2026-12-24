//! Options that an embedder can change while a terminal runs.

use std::fmt;

/// What an option's C value looks like.
#[cfg(feature = "reference")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Bool,
    U8,
    Enum,
    /// `size_t` or `uint64_t`.
    Size,
    /// `0xrrggbb`.
    Color,
    /// A DEC private mode to set or reset.
    Mode(bool),
}

macro_rules! settings {
    ($($(#[$doc:meta])* $key:ident = $name:literal, $option:literal, $kind:expr, $samples:expr;)*) => {
        /// An option that an embedder can set.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Key {
            $($(#[$doc])* $key,)*
        }

        impl Key {
            /// Every option.
            pub const ALL: &'static [Key] = &[$(Key::$key,)*];

            /// The name in corpus files and reports.
            pub fn name(self) -> &'static str {
                match self { $(Key::$key => $name,)* }
            }

            /// Its `GhosttyTerminalOption`.
            #[cfg(feature = "reference")]
            pub(crate) fn option(self) -> i32 {
                match self { $(Key::$key => $option,)* }
            }

            #[cfg(feature = "reference")]
            pub(crate) fn kind(self) -> Kind {
                match self { $(Key::$key => $kind,)* }
            }

            /// Values for generated cases.
            pub(crate) fn samples(self) -> &'static [u64] {
                match self { $(Key::$key => &$samples,)* }
            }
        }
    };
}

settings! {
    /// Default text color.
    Foreground = "foreground", 12, Kind::Color, [0x102030, 0xffffff];
    /// Default background color.
    Background = "background", 13, Kind::Color, [0x000000, 0xfafafa];
    /// Default cursor color.
    CursorColor = "cursor-color", 14, Kind::Color, [0x00ff00];
    /// Bytes of images to keep.
    ImageLimit = "image-limit", 16, Kind::Size, [0, 3, 7, 1_000_000];
    /// Longest command of any APC protocol.
    ApcMaxBytes = "apc-max-bytes", 20, Kind::Size, [0, 40, 1_000];
    /// Longest Kitty graphics command.
    KittyMaxBytes = "kitty-max-bytes", 21, Kind::Size, [0, 4, 1_000];
    /// Cursor shape after a reset: 0 for a bar, 1 for a block, 2 for an underline, 3 for a frame.
    CursorStyle = "cursor-style", 23, Kind::Enum, [0, 1, 2, 3];
    /// Whether the cursor blinks after a reset.
    CursorBlink = "cursor-blink", 24, Kind::Bool, [0, 1];
    /// Whether programs may register glyphs.
    GlyphProtocol = "glyph-protocol", 25, Kind::Bool, [0, 1, 1];
    /// Bytes of history to keep.
    ScrollbackBytes = "scrollback-bytes", 28, Kind::Size, [0, 1, 10_000, 10_000_000, u64::MAX];
    /// Lines of history to keep.
    ScrollbackLines = "scrollback-lines", 29, Kind::Size, [0, 1, 5, 1_000, u64::MAX];
    /// Change what a mode is after a reset, to on.
    DefaultModeOn = "default-mode-on", 34, Kind::Mode(true), [7, 12, 25, 45, 1007, 2004, 2027];
    /// Change what a mode is after a reset, to off.
    DefaultModeOff = "default-mode-off", 34, Kind::Mode(false), [7, 12, 25, 45, 1007, 2004, 2027];
    /// Turn a mode on.
    ModeOn = "mode-on", 35, Kind::Mode(true), [5, 6, 7, 25, 45, 69, 1003, 2004, 2027];
    /// Turn a mode off.
    ModeOff = "mode-off", 35, Kind::Mode(false), [5, 6, 7, 25, 45, 69, 1003, 2004, 2027];
    /// Whether a taller grid takes rows back out of history.
    PullScrollback = "pull-scrollback", 41, Kind::Bool, [0, 1];
    /// Whether programs may ask for checksums of the screen.
    ChecksumReport = "checksum-report", 45, Kind::Bool, [0, 1, 1];
    /// How those are calculated.
    ChecksumExtension = "checksum-extension", 46, Kind::U8, [0, 1, 2, 4, 8, 16, 31, 32];
}

/// An option and its new value, or `None` for the default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    /// Which option.
    pub key: Key,
    /// Its value: a number, 0 or 1, `0xrrggbb`, or the number of a mode.
    pub value: Option<u64>,
}

impl fmt::Display for Setting {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "\\{{set {} ", self.key.name())?;
        match self.value {
            Some(value) => write!(f, "{value}}}"),
            None => write!(f, "default}}"),
        }
    }
}

impl Setting {
    /// Parse the `NAME VALUE` of a `\{set NAME VALUE}` in a corpus file.
    pub(crate) fn parse(text: &str) -> Setting {
        let (name, value) = text.split_once(' ').expect("set NAME VALUE");
        let key = Key::ALL.iter().find(|key| key.name() == name);
        Setting {
            key: *key.unwrap_or_else(|| panic!("unknown setting `{name}`")),
            value: (value != "default").then(|| value.parse().expect("a number or `default`")),
        }
    }
}
