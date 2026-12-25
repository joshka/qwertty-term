//! Kitty graphics command grammar (port of `graphics_command.zig`, updated to `58deb5fb9`).
//!
//! Parses the key=value control payload of a kitty graphics APC sequence
//! (`ESC _ G <control> ; <base64-payload> ESC \`) into a typed [`Command`] tree, and encodes
//! a [`Response`]. The parser is fed the bytes immediately following the `G`.

use std::fmt::Write as _;
use std::ops::RangeInclusive;

use base64::Engine as _;

use crate::log::Log;

/// All control keys are ASCII letters. A presence mask keeps an omitted
/// key distinct from a zero value without allocating or hashing per command.
/// Signed values (z/H/V) are stored by their two's complement bit pattern.
#[derive(Debug)]
struct Kv {
    values: [u32; 52],
    present: u64,
}

impl Kv {
    fn index(key: u8) -> Option<usize> {
        match key {
            b'a'..=b'z' => Some(usize::from(key - b'a')),
            b'A'..=b'Z' => Some(26 + usize::from(key - b'A')),
            _ => None,
        }
    }

    fn insert(&mut self, key: u8, value: u32) {
        if let Some(i) = Self::index(key) {
            self.values[i] = value;
            self.present |= 1 << i;
        }
    }

    fn get(&self, key: u8) -> Option<u32> {
        let i = Self::index(key)?;
        (self.present & (1 << i) != 0).then_some(self.values[i])
    }

    /// Most numeric keys default to zero.
    fn number(&self, key: u8) -> u32 {
        self.get(key).unwrap_or(0)
    }

    fn flag(&self, key: u8, default: u8) -> Result<u8, Error> {
        u8::try_from(self.get(key).unwrap_or(u32::from(default))).map_err(|_| Error::InvalidFormat)
    }
}

/// Errors the command parser and command-tree builders can produce. Mirrors the Zig error set
/// used across `parse`/`complete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Malformed control data (e.g. ended mid-key, or an out-of-range enum value).
    InvalidFormat,
    /// Payload base64 failed to decode.
    InvalidData,
    /// The data payload exceeded `max_bytes`.
    OutOfMemory,
    /// An integer value overflowed its target type.
    Overflow,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = match self {
            Error::InvalidFormat => "invalid format",
            Error::InvalidData => "invalid data",
            Error::OutOfMemory => "out of memory",
            Error::Overflow => "integer overflow",
        };
        f.write_str(s)
    }
}

impl std::error::Error for Error {}

/// Internal parser state. The `_ignore` variants are in the same phase but drop bytes because
/// we know the current KV pair is invalid. Port of `Parser.State`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    ControlKey,
    ControlKeyIgnore,
    ControlValue,
    ControlValueIgnore,
    Data,
}

/// Command parser: a byte-at-a-time state machine over the kitty graphics control payload.
/// Port of `graphics_command.Parser`.
#[derive(Debug)]
pub struct Parser {
    kv: Kv,
    /// Scratch for the key/value currently being accumulated. Max u32 is 10 digits plus a
    /// sign, so 11 bytes.
    kv_temp: [u8; 11],
    kv_temp_len: usize,
    kv_current: u8,
    /// Raw (still base64-encoded) payload bytes.
    data: Vec<u8>,
    max_bytes: usize,
    state: State,
    /// The last error was a value that isn't a number. Only log messages say so.
    invalid_character: bool,
}

impl Parser {
    /// Initialize the parser with a payload byte cap. Port of `Parser.init`.
    pub fn new(max_bytes: usize) -> Parser {
        Parser {
            kv: Kv {
                values: [0; 52],
                present: 0,
            },
            kv_temp: [0; 11],
            kv_temp_len: 0,
            kv_current: 0,
            data: Vec::new(),
            max_bytes,
            state: State::ControlKey,
            invalid_character: false,
        }
    }

    /// Parse a complete command string. Port of `Parser.parseString`.
    pub fn parse_string(data: &[u8]) -> Result<Command, Error> {
        let mut parser = Parser::new(1024 * 1024);
        parser.feed_slice(data)?;
        parser.complete()
    }

    /// Feed a single byte. The first byte should be the one immediately following the `G` in
    /// the APC sequence. Port of `Parser.feed`.
    pub fn feed(&mut self, c: u8) -> Result<(), Error> {
        match self.state {
            State::ControlKey => match c {
                // '=' finishes the key and moves to the value (only if a single char).
                b'=' => {
                    if self.kv_temp_len != 1 {
                        self.state = State::ControlValueIgnore;
                        self.kv_temp_len = 0;
                    } else {
                        self.kv_current = self.kv_temp[0];
                        self.kv_temp_len = 0;
                        self.state = State::ControlValue;
                    }
                }
                // ';' with no control data means payload-only ("ESC_G;<data>"), valid per kitty.
                b';' => self.state = State::Data,
                _ => self.accumulate_value(c, State::ControlKeyIgnore),
            },

            State::ControlKeyIgnore => {
                if c == b'=' {
                    self.state = State::ControlValueIgnore;
                }
            }

            State::ControlValue => match c {
                b',' => self.finish_value(State::ControlKey)?, // next key
                b';' => self.finish_value(State::Data)?,       // move to data
                _ => self.accumulate_value(c, State::ControlValueIgnore),
            },

            State::ControlValueIgnore => match c {
                b',' => self.state = State::ControlKeyIgnore,
                b';' => self.state = State::Data,
                _ => {}
            },

            State::Data => {
                if self.data.len() >= self.max_bytes {
                    return Err(Error::OutOfMemory);
                }
                self.data.push(c);
            }
        }
        Ok(())
    }

    /// Parse controls byte by byte, then append the encoded payload in bulk.
    /// An oversized payload slice is rejected before any of its data is appended.
    pub fn feed_slice(&mut self, mut bytes: &[u8]) -> Result<(), Error> {
        while let Some((&byte, rest)) = bytes.split_first() {
            if self.state == State::Data {
                if bytes.len() > self.max_bytes - self.data.len() {
                    return Err(Error::OutOfMemory);
                }
                self.data.extend_from_slice(bytes);
                break;
            }
            self.feed(byte)?;
            bytes = rest;
        }
        Ok(())
    }

    /// Complete parsing after all bytes have been fed. Port of `Parser.complete`.
    pub fn complete(&mut self) -> Result<Command, Error> {
        self.complete_with_log(Log::none())
    }

    pub(crate) fn complete_with_log(&mut self, log: &Log) -> Result<Command, Error> {
        match self.state {
            // Ending in a key state is never valid (e.g. "a=1,b").
            State::ControlKey | State::ControlKeyIgnore => return Err(Error::InvalidFormat),
            // Commands like placements end in the value state (e.g. "a=1,b=2").
            State::ControlValue => self.finish_value(State::Data)?,
            State::ControlValueIgnore => {}
            State::Data => {}
        }

        let control = match self.kv.flag(b'a', b't')? {
            b'q' => Control::Query(Transmission::parse(&self.kv)?),
            b't' => Control::Transmit(Transmission::parse(&self.kv)?),
            b'T' => Control::TransmitAndDisplay {
                transmission: Transmission::parse(&self.kv)?,
                display: Display::parse(&self.kv),
            },
            b'p' => Control::Display(Display::parse(&self.kv)),
            b'd' => Control::Delete(DeleteCommand {
                image_id: self.kv.number(b'i'),
                image_number: self.kv.number(b'I'),
                placement_id: self.kv.number(b'p'),
                action: Delete::parse(&self.kv)?,
            }),
            b'f' => Control::TransmitAnimationFrame(AnimationFrameLoading::parse(&self.kv)?),
            b'a' => Control::ControlAnimation(AnimationControl::parse(&self.kv)),
            b'c' => Control::ComposeAnimation(AnimationFrameComposition::parse(&self.kv)),
            _ => return Err(Error::InvalidFormat),
        };

        let quiet = match self.kv.number(b'q') {
            0 => Quiet::No,
            1 => Quiet::Ok,
            _ => Quiet::Failures,
        };

        let data = self.decode_data(log)?;

        Ok(Command {
            control,
            quiet,
            data,
        })
    }

    /// Decode the base64 payload. Port of `Parser.decodeData`.
    ///
    /// Zig decodes in-place on top of `self.data` (encoded size >= decoded size); the `base64`
    /// crate's slice API can't safely alias input and output, so we decode into a fresh `Vec`.
    fn decode_data(&mut self, log: &Log) -> Result<Vec<u8>, Error> {
        use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

        // Ghostty's simdutf accepts unpadded tails and nonzero trailing bits,
        // but if padding is present it must complete the last quartet.
        const ENGINE: GeneralPurpose = GeneralPurpose::new(
            &base64::alphabet::STANDARD,
            GeneralPurposeConfig::new()
                .with_decode_padding_mode(DecodePaddingMode::Indifferent)
                .with_decode_allow_trailing_bits(true),
        );
        fn decode(bytes: &[u8]) -> Result<Vec<u8>, Error> {
            if bytes.ends_with(b"=") && !bytes.len().is_multiple_of(4) {
                return Err(Error::InvalidData);
            }
            ENGINE.decode(bytes).map_err(|_| Error::InvalidData)
        }

        // Skip ASCII whitespace like simdutf. Keep the common case to a single pass.
        match decode(&self.data) {
            Err(_) if self.data.iter().any(u8::is_ascii_whitespace) => {
                self.data.retain(|b| !b.is_ascii_whitespace());
                decode(&self.data)
            }
            result => result,
        }
        .inspect_err(|_| {
            log.warn(
                super::LOG_SCOPE,
                format_args!("failed to decode base64 payload data: error.Base64Invalid"),
            );
        })
    }

    /// Accumulate a byte into `kv_temp`; on overflow drop to `overflow_state`. Port of
    /// `Parser.accumulateValue`.
    fn accumulate_value(&mut self, c: u8, overflow_state: State) {
        let idx = self.kv_temp_len;
        self.kv_temp_len += 1;
        if self.kv_temp_len > self.kv_temp.len() {
            self.state = overflow_state;
            self.kv_temp_len = 0;
            return;
        }
        self.kv_temp[idx] = c;
    }

    /// Upstream's name for an error, for log messages.
    pub(crate) fn error_name(&self, err: Error) -> &'static str {
        match err {
            Error::InvalidFormat if self.invalid_character => "InvalidCharacter",
            Error::InvalidFormat => "InvalidFormat",
            Error::InvalidData => "InvalidData",
            Error::OutOfMemory => "OutOfMemory",
            Error::Overflow => "Overflow",
        }
    }

    /// Finish the current value and store it. Port of `Parser.finishValue`.
    fn finish_value(&mut self, next_state: State) -> Result<(), Error> {
        self.state = next_state;

        // Single non-digit ASCII char: store its byte directly.
        if self.kv_temp_len == 1 {
            let c = self.kv_temp[0];
            if !c.is_ascii_digit() {
                self.kv.insert(self.kv_current, c as u32);
                self.kv_temp_len = 0;
                return Ok(());
            }
        }

        let digits = &self.kv_temp[..self.kv_temp_len];
        let range = match self.kv_current {
            b'z' | b'H' | b'V' => i64::from(i32::MIN)..=i64::from(i32::MAX),
            _ => 0..=i64::from(u32::MAX),
        };
        let v = parse_int(digits, range).inspect_err(|err| {
            self.invalid_character = *err == Error::InvalidFormat;
        })?;
        // The signed fields keep their bits.
        let v = v as u32;
        self.kv.insert(self.kv_current, v);
        self.kv_temp_len = 0;
        Ok(())
    }
}

/// Parse a decimal number as Zig's `std.fmt.parseInt` does, with a sign, and underscores between
/// digits. A number outside `range` is an `Overflow`, even if a wrong character follows, and
/// anything else is an `InvalidFormat`.
fn parse_int(value: &[u8], range: RangeInclusive<i64>) -> Result<i64, Error> {
    let (sign, digits) = match value {
        [b'-', digits @ ..] => (-1, digits),
        [b'+', digits @ ..] | digits => (1, digits),
    };
    if let [] | [b'_', ..] | [.., b'_'] = digits {
        return Err(Error::InvalidFormat);
    }
    let mut n = 0;
    for &c in digits.iter().filter(|&&c| c != b'_') {
        if !c.is_ascii_digit() {
            return Err(Error::InvalidFormat);
        }
        n = n * 10 + sign * i64::from(c - b'0');
        if !range.contains(&n) {
            return Err(Error::Overflow);
        }
    }
    Ok(n)
}

/// A possible response to a command. Port of `graphics_command.Response`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub id: u32,
    pub image_number: u32,
    pub placement_id: u32,
    /// Assigned 1-based animation frame number, when applicable.
    pub frame: u32,
    pub message: String,
}

impl Default for Response {
    fn default() -> Self {
        Response {
            id: 0,
            image_number: 0,
            placement_id: 0,
            frame: 0,
            message: "OK".to_string(),
        }
    }
}

impl Response {
    /// Encode into `ESC_G...;<message>ESC\`. Emits nothing unless id or image_number is set.
    /// Port of `Response.encode`.
    pub fn encode(&self) -> String {
        let mut out = String::new();
        // Only encode a result if we have either an id or an image number.
        if self.id == 0 && self.image_number == 0 {
            return out;
        }

        out.push_str("\x1b_G");
        let mut separator = "";
        for (key, value) in [
            ('i', self.id),
            ('I', self.image_number),
            ('p', self.placement_id),
            ('r', self.frame),
        ] {
            if value != 0 {
                let _ = write!(out, "{separator}{key}={value}");
                separator = ",";
            }
        }
        out.push(';');
        out.push_str(&self.message);
        out.push_str("\x1b\\");
        out
    }

    /// True if this response is not an error. Port of `Response.ok`.
    pub fn ok(&self) -> bool {
        self.message == "OK"
    }

    /// True if this response is empty (no id and no image number). Port of `Response.empty`.
    pub fn is_empty(&self) -> bool {
        self.id == 0 && self.image_number == 0
    }
}

/// A parsed kitty graphics command. Port of `graphics_command.Command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Command {
    pub control: Control,
    pub quiet: Quiet,
    pub data: Vec<u8>,
}

impl Command {
    /// The transmission data if this command carries any. Port of `Command.transmission`.
    pub fn transmission(&self) -> Option<Transmission> {
        match &self.control {
            Control::Query(t) => Some(*t),
            Control::Transmit(t) => Some(*t),
            Control::TransmitAndDisplay { transmission, .. } => Some(*transmission),
            Control::TransmitAnimationFrame(f) => Some(f.transmission),
            _ => None,
        }
    }

    /// The display data if this command carries any. Port of `Command.display`.
    pub fn display(&self) -> Option<Display> {
        match &self.control {
            Control::Display(d) => Some(*d),
            Control::TransmitAndDisplay { display, .. } => Some(*display),
            _ => None,
        }
    }

    /// Take ownership of the payload data, leaving the command's data empty. Port of
    /// `Command.toOwnedData`.
    pub fn to_owned_data(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.data)
    }
}

/// The action taken by a command. Port of `Command.Action`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Query,
    Transmit,
    TransmitAndDisplay,
    Display,
    Delete,
    TransmitAnimationFrame,
    ControlAnimation,
    ComposeAnimation,
}

/// The quiet mode: which responses to suppress. Port of `Command.Quiet`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quiet {
    /// `q=0`: respond normally.
    No,
    /// `q=1`: suppress success responses.
    Ok,
    /// `q>=2`: suppress all responses.
    Failures,
}

/// The per-action typed control payload. Port of `Command.Control`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Control {
    Query(Transmission),
    Transmit(Transmission),
    TransmitAndDisplay {
        transmission: Transmission,
        display: Display,
    },
    Display(Display),
    Delete(DeleteCommand),
    TransmitAnimationFrame(AnimationFrameLoading),
    ControlAnimation(AnimationControl),
    ComposeAnimation(AnimationFrameComposition),
}

/// The raw identifiers must be available before executing any command,
/// including deletes whose action ignores some of these keys.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Identifiers {
    pub image_id: u32,
    pub image_number: u32,
    pub placement_id: u32,
}

impl Control {
    pub fn identifiers(&self) -> Identifiers {
        let (image_id, image_number, placement_id) = match self {
            Self::Query(t)
            | Self::Transmit(t)
            | Self::TransmitAndDisplay {
                transmission: t, ..
            }
            | Self::TransmitAnimationFrame(AnimationFrameLoading {
                transmission: t, ..
            }) => (t.image_id, t.image_number, t.placement_id),
            Self::Display(d) => (d.image_id, d.image_number, d.placement_id),
            Self::Delete(d) => (d.image_id, d.image_number, d.placement_id),
            Self::ControlAnimation(a) => (a.image_id, a.image_number, a.placement_id),
            Self::ComposeAnimation(c) => (c.image_id, c.image_number, c.placement_id),
        };
        Identifiers {
            image_id,
            image_number,
            placement_id,
        }
    }
}

/// Image pixel format. Port of `Transmission.Format`. The `gray`/`gray_alpha` variants are not
/// transmitted directly but are formats a PNG may decode to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Rgb,
    Rgba,
    Png,
    GrayAlpha,
    Gray,
}

/// Transmission medium. Port of `Transmission.Medium`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Medium {
    Direct,
    File,
    TemporaryFile,
    SharedMemory,
}

/// Payload compression. Port of `Transmission.Compression`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    None,
    ZlibDeflate,
}

/// Kitty usage hints. Only bit zero currently affects eviction priority.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Usage {
    pub transient: bool,
}

/// Image transmission parameters. Port of `graphics_command.Transmission`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Transmission {
    pub format: Format, // f
    /// Execution reports EINVAL with the original identifiers for unknown formats.
    pub format_unknown: bool,
    pub usage: Usage,             // N
    pub medium: Medium,           // t
    pub width: u32,               // s
    pub height: u32,              // v
    pub size: u32,                // S
    pub offset: u32,              // O
    pub image_id: u32,            // i
    pub image_number: u32,        // I
    pub placement_id: u32,        // p
    pub compression: Compression, // o
    pub more_chunks: bool,        // m
}

impl Default for Transmission {
    fn default() -> Self {
        Transmission {
            format: Format::Rgba,
            format_unknown: false,
            usage: Usage::default(),
            medium: Medium::Direct,
            width: 0,
            height: 0,
            size: 0,
            offset: 0,
            image_id: 0,
            image_number: 0,
            placement_id: 0,
            compression: Compression::None,
            more_chunks: false,
        }
    }
}

impl Transmission {
    /// Bytes-per-pixel for a format. Panics on `Png` (must be decoded first). Port of
    /// `Transmission.formatBpp`.
    pub fn format_bpp(format: Format) -> u8 {
        match format {
            Format::Gray => 1,
            Format::GrayAlpha => 2,
            Format::Rgb => 3,
            Format::Rgba => 4,
            Format::Png => unreachable!("png must be validated/decoded before formatBpp"),
        }
    }

    fn parse(kv: &Kv) -> Result<Transmission, Error> {
        let (format, format_unknown) = match kv.number(b'f') {
            0 | 32 => (Format::Rgba, false),
            24 => (Format::Rgb, false),
            100 => (Format::Png, false),
            _ => (Format::Rgba, true),
        };
        let medium = match kv.flag(b't', b'd')? {
            b'd' => Medium::Direct,
            b'f' => Medium::File,
            b't' => Medium::TemporaryFile,
            b's' => Medium::SharedMemory,
            _ => return Err(Error::InvalidFormat),
        };
        let compression = match kv.get(b'o') {
            None => Compression::None,
            Some(v) if v == u32::from(b'z') => Compression::ZlibDeflate,
            _ => return Err(Error::InvalidFormat),
        };
        Ok(Self {
            format,
            format_unknown,
            medium,
            width: kv.number(b's'),
            height: kv.number(b'v'),
            size: kv.number(b'S'),
            offset: kv.number(b'O'),
            image_id: kv.number(b'i'),
            image_number: kv.number(b'I'),
            placement_id: kv.number(b'p'),
            compression,
            // mpv relies on Kitty ignoring m for local transfers.
            more_chunks: medium == Medium::Direct && kv.number(b'm') != 0,
            usage: Usage {
                transient: kv.number(b'N') & 1 != 0,
            },
        })
    }
}

/// How the cursor moves after a display. Port of `Display.CursorMovement`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CursorMovement {
    After,
    None,
}

/// Image display (placement) parameters. Port of `graphics_command.Display`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Display {
    pub image_id: u32,                          // i
    pub image_number: u32,                      // I
    pub placement_id: u32,                      // p
    pub x: u32,                                 // x
    pub y: u32,                                 // y
    pub width: u32,                             // w
    pub height: u32,                            // h
    pub x_offset: u32,                          // X
    pub y_offset: u32,                          // Y
    pub columns: u32,                           // c
    pub rows: u32,                              // r
    pub cursor_movement: CursorMovementDefault, // C
    pub virtual_placement: bool,                // U
    pub parent_id: u32,                         // P
    pub parent_placement_id: u32,               // Q
    pub horizontal_offset: i32,                 // H
    pub vertical_offset: i32,                   // V
    pub z: i32,                                 // z
}

/// Newtype so `Display` can derive `Default` (default cursor movement is `After`, not the
/// enum's first variant convention). Purely a Rust-idiom wrapper; not in Zig.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CursorMovementDefault(pub CursorMovement);

impl Default for CursorMovementDefault {
    fn default() -> Self {
        CursorMovementDefault(CursorMovement::After)
    }
}

impl Display {
    fn parse(kv: &Kv) -> Self {
        Self {
            image_id: kv.number(b'i'),
            image_number: kv.number(b'I'),
            placement_id: kv.number(b'p'),
            x: kv.number(b'x'),
            y: kv.number(b'y'),
            width: kv.number(b'w'),
            height: kv.number(b'h'),
            x_offset: kv.number(b'X'),
            y_offset: kv.number(b'Y'),
            columns: kv.number(b'c'),
            rows: kv.number(b'r'),
            cursor_movement: CursorMovementDefault(if kv.number(b'C') == 1 {
                CursorMovement::None
            } else {
                CursorMovement::After
            }),
            virtual_placement: kv.number(b'U') != 0,
            z: kv.number(b'z') as i32,
            parent_id: kv.number(b'P'),
            parent_placement_id: kv.number(b'Q'),
            horizontal_offset: kv.number(b'H') as i32,
            vertical_offset: kv.number(b'V') as i32,
        }
    }
}

/// Composition mode for animation frames. Port of `graphics_command.CompositionMode`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompositionMode {
    AlphaBlend,
    Overwrite,
}

/// Background color for an animation frame. Port of `AnimationFrameLoading.Background`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Background {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Background {
    /// The wire value is 0xRRGGBBAA.
    fn from_u32(v: u32) -> Background {
        let [r, g, b, a] = v.to_be_bytes();
        Self { r, g, b, a }
    }
}

/// Animation frame loading (`f` action). Port of `graphics_command.AnimationFrameLoading`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AnimationFrameLoading {
    pub transmission: Transmission,
    pub x: u32,                                   // x
    pub y: u32,                                   // y
    pub create_frame: u32,                        // c
    pub edit_frame: u32,                          // r
    pub gap_ms: i32,                              // z
    pub composition_mode: CompositionModeDefault, // X
    pub background: Background,                   // Y
}

/// Newtype default wrapper (default is `AlphaBlend`). Not in Zig.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CompositionModeDefault(pub CompositionMode);

impl Default for CompositionModeDefault {
    fn default() -> Self {
        CompositionModeDefault(CompositionMode::AlphaBlend)
    }
}

impl AnimationFrameLoading {
    fn parse(kv: &Kv) -> Result<AnimationFrameLoading, Error> {
        Ok(Self {
            transmission: Transmission::parse(kv)?,
            x: kv.number(b'x'),
            y: kv.number(b'y'),
            create_frame: kv.number(b'c'),
            edit_frame: kv.number(b'r'),
            gap_ms: kv.number(b'z') as i32,
            // Frame loading compares X with 1, while compose checks C for nonzero.
            composition_mode: CompositionModeDefault(if kv.number(b'X') == 1 {
                CompositionMode::Overwrite
            } else {
                CompositionMode::AlphaBlend
            }),
            background: Background::from_u32(kv.number(b'Y')),
        })
    }
}

/// Animation frame composition (`c` action). Port of `graphics_command.AnimationFrameComposition`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AnimationFrameComposition {
    pub image_id: u32,
    pub image_number: u32,
    pub placement_id: u32,
    pub dest_frame: u32,                          // c
    pub source_frame: u32,                        // r
    pub x: u32,                                   // x
    pub y: u32,                                   // y
    pub width: u32,                               // w
    pub height: u32,                              // h
    pub left_edge: u32,                           // X
    pub top_edge: u32,                            // Y
    pub composition_mode: CompositionModeDefault, // C
}

impl AnimationFrameComposition {
    fn parse(kv: &Kv) -> Self {
        Self {
            image_id: kv.number(b'i'),
            image_number: kv.number(b'I'),
            placement_id: kv.number(b'p'),
            dest_frame: kv.number(b'c'),
            source_frame: kv.number(b'r'),
            x: kv.number(b'x'),
            y: kv.number(b'y'),
            width: kv.number(b'w'),
            height: kv.number(b'h'),
            left_edge: kv.number(b'X'),
            top_edge: kv.number(b'Y'),
            composition_mode: CompositionModeDefault(if kv.number(b'C') == 0 {
                CompositionMode::AlphaBlend
            } else {
                CompositionMode::Overwrite
            }),
        }
    }
}

/// Animation control action. Port of `AnimationControl.AnimationAction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimationAction {
    Invalid,
    Stop,
    RunWait,
    Run,
}

/// Animation control (`a` action). Port of `graphics_command.AnimationControl`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimationControl {
    pub image_id: u32,
    pub image_number: u32,
    pub placement_id: u32,
    pub action: AnimationAction, // s
    pub frame: u32,              // r
    pub gap_ms: i32,             // z
    pub current_frame: u32,      // c
    pub loops: u32,              // v
}

impl Default for AnimationControl {
    fn default() -> Self {
        AnimationControl {
            image_id: 0,
            image_number: 0,
            placement_id: 0,
            action: AnimationAction::Invalid,
            frame: 0,
            gap_ms: 0,
            current_frame: 0,
            loops: 0,
        }
    }
}

impl AnimationControl {
    fn parse(kv: &Kv) -> Self {
        Self {
            image_id: kv.number(b'i'),
            image_number: kv.number(b'I'),
            placement_id: kv.number(b'p'),
            action: match kv.number(b's') {
                1 => AnimationAction::Stop,
                2 => AnimationAction::RunWait,
                3 => AnimationAction::Run,
                _ => AnimationAction::Invalid,
            },
            frame: kv.number(b'r'),
            gap_ms: kv.number(b'z') as i32,
            current_frame: kv.number(b'c'),
            loops: kv.number(b'v'),
        }
    }
}

/// Delete identifiers are checked even for actions such as delete-all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DeleteCommand {
    pub image_id: u32,
    pub image_number: u32,
    pub placement_id: u32,
    pub action: Delete,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnimationFrames {
    pub delete: bool,
    pub image_id: u32,
    pub image_number: u32,
    pub frame: u32,
}

/// Delete command. The `delete` flag on each variant (uppercase key) means "also delete the
/// underlying image data if unused", not just the placement. Port of `graphics_command.Delete`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delete {
    /// a/A
    All(bool),
    /// i/I
    Id {
        delete: bool,
        image_id: u32,
        placement_id: u32,
    },
    /// n/N
    Newest {
        delete: bool,
        image_number: u32,
        placement_id: u32,
    },
    /// c/C
    IntersectCursor(bool),
    /// f/F
    AnimationFrames(AnimationFrames),
    /// p/P
    IntersectCell { delete: bool, x: u32, y: u32 },
    /// q/Q
    IntersectCellZ {
        delete: bool,
        x: u32,
        y: u32,
        z: i32,
    },
    /// r/R
    Range { delete: bool, first: u32, last: u32 },
    /// x/X
    Column { delete: bool, x: u32 },
    /// y/Y
    Row { delete: bool, y: u32 },
    /// z/Z
    Z { delete: bool, z: i32 },
}

impl Delete {
    fn parse(kv: &Kv) -> Result<Delete, Error> {
        let what = kv.flag(b'd', b'a')?;
        let delete = what.is_ascii_uppercase();
        let x = kv.number(b'x');
        let y = kv.number(b'y');
        let z = kv.number(b'z') as i32;
        Ok(match what.to_ascii_lowercase() {
            b'a' => Self::All(delete),
            b'i' => Self::Id {
                delete,
                image_id: kv.number(b'i'),
                placement_id: kv.number(b'p'),
            },
            b'n' => Self::Newest {
                delete,
                image_number: kv.number(b'I'),
                placement_id: kv.number(b'p'),
            },
            b'c' => Self::IntersectCursor(delete),
            b'f' => Self::AnimationFrames(AnimationFrames {
                delete,
                image_id: kv.number(b'i'),
                image_number: kv.number(b'I'),
                frame: kv.number(b'r'),
            }),
            b'p' => Self::IntersectCell { delete, x, y },
            b'q' => Self::IntersectCellZ { delete, x, y, z },
            // Inverted ranges are valid and simply match no images.
            b'r' => Self::Range {
                delete,
                first: x,
                last: y,
            },
            b'x' => Self::Column { delete, x },
            b'y' => Self::Row { delete, y },
            b'z' => Self::Z { delete, z },
            _ => return Err(Error::InvalidFormat),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(input: &str) -> Result<Command, Error> {
        let mut p = Parser::new(1024 * 1024);
        for &c in input.as_bytes() {
            p.feed(c)?;
        }
        p.complete()
    }

    #[test]
    fn transmission_command() {
        let command = parse("f=24,s=10,v=20").unwrap();
        let Control::Transmit(v) = command.control else {
            panic!("expected transmit");
        };
        assert_eq!(v.format, Format::Rgb);
        assert_eq!(v.width, 10);
        assert_eq!(v.height, 20);
        assert!(!v.usage.transient);
    }

    #[test]
    fn transmission_ignores_m_if_medium_is_not_direct() {
        let command = parse("a=t,t=t,m=1").unwrap();
        let Control::Transmit(v) = command.control else {
            panic!("expected transmit");
        };
        assert_eq!(v.medium, Medium::TemporaryFile);
        assert!(!v.more_chunks);
    }

    #[test]
    fn transmission_respects_m_if_medium_is_direct() {
        let command = parse("a=t,t=d,m=1").unwrap();
        let Control::Transmit(v) = command.control else {
            panic!("expected transmit");
        };
        assert_eq!(v.medium, Medium::Direct);
        assert!(v.more_chunks);
    }

    #[test]
    fn query_command() {
        let command = parse("i=31,s=1,v=1,a=q,t=d,f=24;QUFBQQ").unwrap();
        let Control::Query(v) = command.control else {
            panic!("expected query");
        };
        assert_eq!(v.medium, Medium::Direct);
        assert_eq!(v.width, 1);
        assert_eq!(v.height, 1);
        assert_eq!(v.image_id, 31);
        assert_eq!(command.data, b"AAAA");
    }

    #[test]
    fn display_command() {
        let command = parse("a=p,U=1,i=31,c=80,r=120").unwrap();
        let Control::Display(v) = command.control else {
            panic!("expected display");
        };
        assert_eq!(v.columns, 80);
        assert_eq!(v.rows, 120);
        assert_eq!(v.image_id, 31);
    }

    #[test]
    fn delete_command() {
        let command = parse("a=d,d=p,x=3,y=4").unwrap();
        let Control::Delete(v) = command.control else {
            panic!("expected delete");
        };
        let Delete::IntersectCell { delete, x, y } = v.action else {
            panic!("expected intersect_cell");
        };
        assert!(!delete);
        assert_eq!(x, 3);
        assert_eq!(y, 4);
    }

    #[test]
    fn no_control_data() {
        let command = parse(";QUFBQQ").unwrap();
        assert!(matches!(command.control, Control::Transmit(_)));
        assert_eq!(command.data, b"AAAA");
    }

    #[test]
    fn ignore_unknown_keys_long() {
        let command = parse("f=24,s=10,v=20,hello=world").unwrap();
        let Control::Transmit(v) = command.control else {
            panic!("expected transmit");
        };
        assert_eq!(v.format, Format::Rgb);
        assert_eq!(v.width, 10);
        assert_eq!(v.height, 20);
    }

    #[test]
    fn ignore_very_long_values() {
        let command = parse("f=24,s=10,v=2000000000000000000000000000000000000000").unwrap();
        let Control::Transmit(v) = command.control else {
            panic!("expected transmit");
        };
        assert_eq!(v.format, Format::Rgb);
        assert_eq!(v.width, 10);
        assert_eq!(v.height, 0);
    }

    #[test]
    fn ensure_very_large_negative_values_dont_get_skipped() {
        let command = parse("a=p,i=1,z=-2000000000").unwrap();
        let Control::Display(v) = command.control else {
            panic!("expected display");
        };
        assert_eq!(v.image_id, 1);
        assert_eq!(v.z, -2000000000);
    }

    #[test]
    fn ensure_proper_overflow_error_for_u32() {
        let mut p = Parser::new(1024 * 1024);
        for &c in b"a=p,i=10000000000" {
            p.feed(c).unwrap();
        }
        assert_eq!(p.complete().unwrap_err(), Error::Overflow);
    }

    #[test]
    fn ensure_proper_overflow_error_for_i32() {
        let mut p = Parser::new(1024 * 1024);
        for &c in b"a=p,i=1,z=-9999999999" {
            p.feed(c).unwrap();
        }
        assert_eq!(p.complete().unwrap_err(), Error::Overflow);
    }

    #[test]
    fn all_i32_values() {
        // 'z' (z-axis)
        {
            let command = parse("a=p,i=1,z=-1").unwrap();
            let Control::Display(v) = command.control else {
                panic!("expected display");
            };
            assert_eq!(v.image_id, 1);
            assert_eq!(v.z, -1);
        }
        // 'H' (horizontal offset)
        {
            let command = parse("a=p,i=1,H=-1").unwrap();
            let Control::Display(v) = command.control else {
                panic!("expected display");
            };
            assert_eq!(v.image_id, 1);
            assert_eq!(v.horizontal_offset, -1);
        }
        // 'V' (vertical offset)
        {
            let command = parse("a=p,i=1,V=-1").unwrap();
            let Control::Display(v) = command.control else {
                panic!("expected display");
            };
            assert_eq!(v.image_id, 1);
            assert_eq!(v.vertical_offset, -1);
        }
    }

    #[test]
    fn response_encode_nothing_without_id_or_image_number() {
        let r = Response::default();
        assert_eq!(r.encode(), "");
    }

    #[test]
    fn response_encode_with_only_image_id() {
        let r = Response {
            id: 4,
            ..Default::default()
        };
        assert_eq!(r.encode(), "\x1b_Gi=4;OK\x1b\\");
    }

    #[test]
    fn response_encode_with_only_image_number() {
        let r = Response {
            image_number: 4,
            ..Default::default()
        };
        assert_eq!(r.encode(), "\x1b_GI=4;OK\x1b\\");
    }

    #[test]
    fn response_encode_with_image_id_and_number() {
        let r = Response {
            id: 12,
            image_number: 4,
            ..Default::default()
        };
        assert_eq!(r.encode(), "\x1b_Gi=12,I=4;OK\x1b\\");
    }

    #[test]
    fn transmission_command_with_transient_hint() {
        let t = parse("f=24,s=10,v=20,N=1").unwrap().transmission().unwrap();
        assert_eq!((t.format, t.width, t.height), (Format::Rgb, 10, 20));
        assert!(t.usage.transient);
        assert!(
            !parse("N=2")
                .unwrap()
                .transmission()
                .unwrap()
                .usage
                .transient
        );
        assert!(
            parse("N=3")
                .unwrap()
                .transmission()
                .unwrap()
                .usage
                .transient
        );
    }

    #[test]
    fn feed_slice_matches_per_byte_feed() {
        let input = "f=24,s=10,v=20;aGVsbG8gd29ybGQ=";
        let expected = parse(input).unwrap();
        assert_eq!(Parser::parse_string(input.as_bytes()).unwrap(), expected);
    }

    #[test]
    fn feed_slice_across_slice_boundaries() {
        let input = b"f=24,s=10,v=20;aGVsbG8gd29ybGQ=";
        for boundary in 0..=input.len() {
            let mut parser = Parser::new(16);
            parser.feed_slice(&input[..boundary]).unwrap();
            parser.feed_slice(&input[boundary..]).unwrap();
            let command = parser.complete().unwrap();
            assert!(matches!(command.control, Control::Transmit(_)));
            assert_eq!(command.data, b"hello world");
        }
    }

    #[test]
    fn feed_slice_respects_max_bytes() {
        let mut p = Parser::new(4);
        p.feed_slice(b"f=24;ab").unwrap();
        assert_eq!(p.feed_slice(b"cde"), Err(Error::OutOfMemory));
        p.feed_slice(b"cd").unwrap();
        assert_eq!(p.data, b"abcd");
    }

    #[test]
    fn ignore_unknown_keys_non_letter() {
        assert_eq!(parse("f=24,s=10,v=20,!=1"), parse("f=24,s=10,v=20"));
    }

    #[test]
    fn delete_range_commands() {
        for (input, delete, first, last) in [
            ("a=d,d=r,x=3,y=4", false, 3, 4),
            ("a=d,d=R,x=5,y=11", true, 5, 11),
            ("a=d,d=R,x=5,y=4", true, 5, 4),
            ("a=d,d=R,x=5", true, 5, 0),
            ("a=d,d=R,y=5", true, 0, 5),
            ("a=d,d=r", false, 0, 0),
        ] {
            let Control::Delete(d) = parse(input).unwrap().control else {
                panic!("expected delete");
            };
            assert_eq!(
                d.action,
                Delete::Range {
                    delete,
                    first,
                    last
                },
                "{input}"
            );
        }
    }

    #[test]
    fn unknown_format_value_is_deferred_to_execution() {
        let t = parse("a=t,f=42,i=31,s=1,v=1")
            .unwrap()
            .transmission()
            .unwrap();
        assert!(t.format_unknown);
        assert_eq!(t.image_id, 31);
    }

    #[test]
    fn known_format_values() {
        for (input, format) in [
            ("a=t,f=0,i=31,s=1,v=1", Format::Rgba),
            ("f=24", Format::Rgb),
            ("f=32", Format::Rgba),
            ("f=100", Format::Png),
        ] {
            let t = parse(input).unwrap().transmission().unwrap();
            assert!(!t.format_unknown);
            assert_eq!(t.format, format);
        }
    }

    #[test]
    fn quiet_value_above_two_suppresses_all_responses() {
        assert_eq!(
            parse("a=t,q=3,i=31,s=1,v=1").unwrap().quiet,
            Quiet::Failures
        );
    }

    #[test]
    fn out_of_range_display_values() {
        let display = parse("a=p,i=31,C=2,U=2").unwrap().display().unwrap();
        assert_eq!(display.cursor_movement.0, CursorMovement::After);
        assert!(display.virtual_placement);
    }

    #[test]
    fn animation_frame_loading_values() {
        let command = parse("a=f,i=31,X=2,Y=4278190335,z=-5,s=4,v=2,m=1").unwrap();
        let t = command.transmission().unwrap();
        assert_eq!(
            (t.image_id, t.width, t.height, t.more_chunks),
            (31, 4, 2, true)
        );
        let Control::TransmitAnimationFrame(f) = command.control else {
            panic!("expected frame");
        };
        assert_eq!(f.composition_mode.0, CompositionMode::AlphaBlend);
        assert_eq!(
            f.background,
            Background {
                r: 255,
                g: 0,
                b: 0,
                a: 255
            }
        );
        assert_eq!(f.gap_ms, -5);
    }

    #[test]
    fn animation_compose_value_above_one_overwrites() {
        let Control::ComposeAnimation(c) = parse("a=c,i=31,C=2,c=4,r=3").unwrap().control else {
            panic!("expected compose");
        };
        assert_eq!(c.composition_mode.0, CompositionMode::Overwrite);
        assert_eq!((c.dest_frame, c.source_frame), (4, 3));
    }

    #[test]
    fn animation_control_action_above_three_is_ignored() {
        let Control::ControlAnimation(a) = parse("a=a,i=31,s=4,z=-1").unwrap().control else {
            panic!("expected control");
        };
        assert_eq!(a.action, AnimationAction::Invalid);
        assert_eq!(a.gap_ms, -1);
    }

    #[test]
    fn unknown_flag_key_values_still_fail_parsing() {
        for input in ["a=z,i=31", "a=d,d=w,i=31", "a=t,t=q,i=31", "a=t,o=q,i=31"] {
            assert_eq!(parse(input), Err(Error::InvalidFormat), "{input}");
        }
    }

    #[test]
    fn identifiers_survive_every_action() {
        for action in ["q", "t", "T", "p", "d", "f", "a", "c"] {
            let command = parse(&format!("a={action},i=5,I=7,p=8")).unwrap();
            assert_eq!(
                command.control.identifiers(),
                Identifiers {
                    image_id: 5,
                    image_number: 7,
                    placement_id: 8
                }
            );
        }
    }

    #[test]
    fn delete_animation_frame() {
        let Control::Delete(d) = parse("a=d,d=F,I=5,r=3").unwrap().control else {
            panic!("expected delete");
        };
        assert_eq!(
            d.action,
            Delete::AnimationFrames(AnimationFrames {
                delete: true,
                image_id: 0,
                image_number: 5,
                frame: 3
            })
        );
    }

    #[test]
    fn response_encode_frame() {
        let r = Response {
            id: 5,
            image_number: 7,
            placement_id: 8,
            frame: 3,
            ..Default::default()
        };
        assert_eq!(r.encode(), "\x1b_Gi=5,I=7,p=8,r=3;OK\x1b\\");
    }

    #[test]
    fn payload_matches_simdutf_whitespace_and_padding_rules() {
        for input in [";YQ", ";YQ==", ";Y Q= =", ";Y\t\r\n\x0cQ== "] {
            assert_eq!(parse(input).unwrap().data, b"a", "{input:?}");
        }
        assert_eq!(parse(";///").unwrap().data, [255, 255]);
        for input in [";YQ=", ";YQ===", ";Y\x0bQ==", ";A", ";AAAA="] {
            assert_eq!(parse(input), Err(Error::InvalidData), "{input:?}");
        }
    }
}
