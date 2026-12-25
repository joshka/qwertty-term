//! APC (Application Program Command) handler.
//!
//! Port of `src/terminal/apc.zig` (402 lines, ghostty commit `2da015cd6`); see
//! `docs/analysis/dcs-apc.md` for the survey this was ported from.
//!
//! [`Handler`] is meant to be driven by the three APC events the parser emits for
//! APC/SOS/PM strings alike (`docs/analysis/vt-parser.md`, deviation #3):
//! [`Handler::start`] on [`crate::parser::Action::ApcStart`], [`Handler::feed`] per
//! [`crate::parser::Action::ApcPut`] byte, and [`Handler::end`] on
//! [`crate::parser::Action::ApcEnd`].
//!
//! Kitty graphics commands are parsed incrementally. Glyph requests are parsed
//! from their bounded option and payload buffer at the end of the APC.

pub mod glyph;
use crate::kitty;
use crate::log::Log;

/// A completed APC command (mirrors ghostty's `Command` union, `apc.zig:213-231`).
#[derive(Debug, PartialEq, Eq)]
pub enum Command {
    /// Kitty graphics protocol.
    Kitty(kitty::Command),

    Glyph(glyph::Request),

    /// A sequence this handler does not recognize. Only produced when
    /// [`Handler::unknown_max_bytes`] is nonzero.
    Unknown(Unknown),
}

/// An unsupported APC sequence. Port of `apc.zig` `Unknown`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Unknown {
    /// The bytes of the sequence, from the first one after `ESC _`.
    pub content: Vec<u8>,
    /// True if the sequence was longer than [`Handler::unknown_max_bytes`], in
    /// which case `content` is only its beginning.
    pub truncated: bool,
}

impl Unknown {
    fn append(&mut self, bytes: &[u8], max_bytes: usize) {
        let n = bytes
            .len()
            .min(max_bytes.saturating_sub(self.content.len()));
        self.content.extend_from_slice(&bytes[..n]);
        self.truncated |= n < bytes.len();
    }
}

/// Protocols recognized by the APC handler (mirrors `Protocol`, `apc.zig:194-210`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Protocol {
    Kitty,
    Glyph,
}

impl Protocol {
    /// Default maximum bytes for the given protocol (`Protocol.defaultMaxBytes`,
    /// `apc.zig:199-209`).
    pub const fn default_max_bytes(self) -> usize {
        match self {
            // Kitty graphics payloads can be very large (e.g. full images encoded
            // as base64), so the default is set to 65 MiB.
            Protocol::Kitty => 65 * 1024 * 1024,
            // Glyph protocol messages carry single glyf outlines which are small,
            // but base64 encoding inflates them. 1 MiB is generous for any single
            // simple-glyph record.
            Protocol::Glyph => 1024 * 1024,
        }
    }

    /// The largest default limit of any protocol, for consumers that must
    /// retain any unfinished APC. Port of `apc.zig` `Protocol.maxDefaultBytes`.
    pub const fn max_default_bytes() -> usize {
        let (kitty, glyph) = (
            Protocol::Kitty.default_max_bytes(),
            Protocol::Glyph.default_max_bytes(),
        );
        if kitty > glyph { kitty } else { glyph }
    }
}

/// Per-protocol max-bytes overrides (mirrors `Handler.max_bytes:
/// std.EnumMap(Protocol, usize)`, `apc.zig:20-23`).
#[derive(Debug, Clone, Copy)]
struct MaxBytes {
    kitty: usize,
    glyph: usize,
}

impl Default for MaxBytes {
    fn default() -> Self {
        Self {
            kitty: Protocol::Kitty.default_max_bytes(),
            glyph: Protocol::Glyph.default_max_bytes(),
        }
    }
}

impl MaxBytes {
    fn get(&self, protocol: Protocol) -> usize {
        match protocol {
            Protocol::Kitty => self.kitty,
            Protocol::Glyph => self.glyph,
        }
    }
}

/// Per-protocol enabled flags (mirrors `Handler.enabled: std.EnumSet(Protocol)`,
/// default all-enabled, `apc.zig:28`).
#[derive(Debug, Clone, Copy)]
struct Enabled {
    kitty: bool,
    glyph: bool,
}

impl Default for Enabled {
    fn default() -> Self {
        Self {
            kitty: true,
            glyph: true,
        }
    }
}

impl Enabled {
    fn get(&self, protocol: Protocol) -> bool {
        match protocol {
            Protocol::Kitty => self.kitty,
            Protocol::Glyph => self.glyph,
        }
    }

    fn set(&mut self, protocol: Protocol, value: bool) {
        match protocol {
            Protocol::Kitty => self.kitty = value,
            Protocol::Glyph => self.glyph = value,
        }
    }
}

/// APC identifier for the glyph protocol. Port of `glyph.zig` `identifier`.
const GLYPH_IDENTIFIER: &[u8; IDENTIFY_BUF_LEN] = b"25a1";

/// Length of the identify buffer (mirrors `identify.buf`).
const IDENTIFY_BUF_LEN: usize = 4;

/// Internal APC handler state (mirrors ghostty's `State` union, `apc.zig:150-191`).
#[derive(Debug)]
enum State {
    /// Not in the middle of an APC command yet. Feeding a byte in this state is a
    /// caller bug (ghostty marks it `unreachable`, `apc.zig:47`); we mirror that
    /// with a debug assertion in `feed` rather than modeling it in the enum.
    Inactive,

    /// Unrecognized (or since-invalidated) APC sequence -- dropping bytes.
    Ignore,

    /// Waiting to identify the APC sequence (`apc.zig:158-170`).
    Identify {
        len: u8,
        buf: [u8; IDENTIFY_BUF_LEN],
    },

    /// Kitty graphics protocol.
    Kitty(Box<kitty::CommandParser>),

    /// Bounded request buffer, as in glyph.CommandParser.
    Glyph { data: Vec<u8>, max_bytes: usize },

    /// An unsupported APC, kept for the embedder.
    Unknown { unknown: Unknown, max_bytes: usize },
}

impl State {
    /// Start capturing an unsupported APC. Port of `Handler.beginUnknown`.
    fn unknown(max_bytes: usize, prefix: &[u8], suffix: &[u8]) -> State {
        if max_bytes == 0 {
            return State::Ignore;
        }
        let mut unknown = Unknown {
            content: Vec::new(),
            truncated: false,
        };
        unknown.append(prefix, max_bytes);
        unknown.append(suffix, max_bytes);
        State::Unknown { unknown, max_bytes }
    }
}

#[cold]
fn log_kitty(log: &Log, err: &str) {
    log.warn(
        "terminal_apc",
        format_args!("kitty graphics protocol error: error.{err}"),
    );
}

#[cold]
fn log_glyph(log: &Log, err: &str) {
    log.warn(
        "terminal_apc",
        format_args!("glyph protocol error: error.{err}"),
    );
}

/// APC command handler. This should be hooked into a terminal stream handler; the
/// start/feed/end methods are meant to be called from the APC parser events
/// (`apc.zig:10-12`).
#[derive(Debug)]
pub struct Handler {
    state: State,
    max_bytes: MaxBytes,
    enabled: Enabled,

    /// The most bytes to keep from each APC with an unsupported identifier.
    /// Zero, the default, drops them.
    pub unknown_max_bytes: usize,
}

impl Default for Handler {
    fn default() -> Self {
        Self::new()
    }
}

impl Handler {
    /// Construct a new, inactive handler with default max-bytes and all protocols
    /// enabled (`apc.zig:14-28`).
    pub const fn new() -> Self {
        Self {
            state: State::Inactive,
            max_bytes: MaxBytes {
                kitty: Protocol::Kitty.default_max_bytes(),
                glyph: Protocol::Glyph.default_max_bytes(),
            },
            enabled: Enabled {
                kitty: true,
                glyph: true,
            },
            unknown_max_bytes: 0,
        }
    }

    /// Override the max-bytes limit for one protocol. Mirrors constructing
    /// ghostty's `Handler` with a custom `max_bytes` map (e.g. the "kitty max bytes
    /// exceeded" test, `apc.zig:301`).
    pub fn set_max_bytes(&mut self, protocol: Protocol, bytes: usize) {
        match protocol {
            Protocol::Kitty => self.max_bytes.kitty = bytes,
            Protocol::Glyph => self.max_bytes.glyph = bytes,
        }
    }

    /// Enable or disable APC protocol recognition for future APC sequences. Does
    /// not affect any APC command already being parsed (`Handler.enable`,
    /// `apc.zig:41-43`).
    pub fn enable(&mut self, protocol: Protocol, enabled: bool) {
        self.enabled.set(protocol, enabled);
    }

    /// Called on APC start (`Handler.start`, `apc.zig:34-37`).
    pub fn start(&mut self) {
        self.state = State::Identify {
            len: 0,
            buf: [0; IDENTIFY_BUF_LEN],
        };
    }

    /// Feed one byte into the APC handler (`Handler.feed`, `apc.zig:45-114`).
    pub fn feed(&mut self, byte: u8) {
        self.feed_with_log(byte, Log::none());
    }

    pub(crate) fn feed_with_log(&mut self, byte: u8, log: &Log) {
        match &mut self.state {
            State::Inactive => debug_assert!(false, "feed called before start"),

            // Ignoring this APC command -- no need to store the data.
            State::Ignore => {}

            State::Unknown { unknown, max_bytes } => unknown.append(&[byte], *max_bytes),

            State::Identify { len, buf } => {
                // Kitty graphics is detected immediately on the `G` byte, since
                // commands begin immediately after with no termination character
                // (apc.zig:58-70).
                if *len == 0 && byte == b'G' {
                    self.state = if self.enabled.get(Protocol::Kitty) {
                        State::Kitty(Box::new(kitty::CommandParser::new(
                            self.max_bytes.get(Protocol::Kitty),
                        )))
                    } else {
                        State::Ignore
                    };
                    return;
                }

                // On `;`, the accumulated prefix identifies the protocol
                // (apc.zig:72-88).
                if byte == b';' {
                    let prefix = &buf[..*len as usize];
                    self.state = if prefix != GLYPH_IDENTIFIER {
                        State::unknown(self.unknown_max_bytes, prefix, &[byte])
                    } else if self.enabled.get(Protocol::Glyph) {
                        State::Glyph {
                            data: Vec::new(),
                            max_bytes: self.max_bytes.get(Protocol::Glyph),
                        }
                    } else {
                        State::Ignore
                    };
                    return;
                }

                // Out of space, so the identifier is unsupported.
                let i = *len as usize;
                if i >= buf.len() {
                    self.state = State::unknown(self.unknown_max_bytes, &buf[..], &[byte]);
                    return;
                }

                buf[i] = byte;
                *len += 1;

                // The input can no longer become a known identifier.
                if self.unknown_max_bytes > 0 && byte != GLYPH_IDENTIFIER[i] {
                    self.state = State::unknown(self.unknown_max_bytes, &buf[..=i], &[]);
                }
            }

            State::Kitty(parser) => {
                if let Err(err) = parser.feed(byte) {
                    log_kitty(log, parser.error_name(err));
                    self.state = State::Ignore;
                }
            }

            State::Glyph { data, max_bytes } => {
                if data.len() >= *max_bytes {
                    log_glyph(log, "OutOfMemory");
                    self.state = State::Ignore;
                    return;
                }
                data.push(byte);
            }
        }
    }

    /// Bulk analogue of [`Handler::feed`]: feed a run of consecutive APC-string
    /// payload bytes at once, byte-for-byte equivalent to calling
    /// [`Handler::feed`] on each. The identify state machine resolves the
    /// protocol from the leading bytes (only the first few bytes of a command),
    /// then the remainder of the run is appended to the recognized protocol's
    /// buffer with a single `extend_from_slice` instead of a push per byte.
    /// Port of the bulk `feed` path in upstream `apc.zig` (f6f79acce); the
    /// stream drives it via [`crate::stream::Handler::apc_put_slice`].
    pub fn feed_slice(&mut self, bytes: &[u8]) {
        self.feed_slice_with_log(bytes, Log::none());
    }

    pub(crate) fn feed_slice_with_log(&mut self, bytes: &[u8], log: &Log) {
        let mut i = 0;

        // The identify state resolves the protocol from the leading bytes and
        // can change state on any byte (`G`, `;`, or identify-buffer overflow),
        // so drive it one byte at a time until we leave it.
        while i < bytes.len() && matches!(self.state, State::Identify { .. }) {
            self.feed_with_log(bytes[i], log);
            i += 1;
        }

        let rest = &bytes[i..];
        if rest.is_empty() {
            return;
        }

        match &mut self.state {
            // `apc_put_slice` only fires inside SosPmApcString (after `start`),
            // so Inactive is unreachable here; mirror `feed`'s guard defensively.
            State::Inactive => debug_assert!(false, "feed_slice called before start"),

            // Still identifying (ran out of bytes above) or ignoring: no data.
            State::Identify { .. } | State::Ignore => {}

            State::Unknown { unknown, max_bytes } => unknown.append(rest, *max_bytes),

            State::Kitty(parser) => {
                if let Err(err) = parser.feed_slice(rest) {
                    log_kitty(log, parser.error_name(err));
                    self.state = State::Ignore;
                }
            }

            State::Glyph { data, max_bytes } => {
                // Per-byte `feed` sets Ignore on the first byte for which
                // `data.len() >= max_bytes`, dropping that byte and the rest.
                let remaining_cap = max_bytes.saturating_sub(data.len());
                if rest.len() <= remaining_cap {
                    data.extend_from_slice(rest);
                } else {
                    data.extend_from_slice(&rest[..remaining_cap]);
                    log_glyph(log, "OutOfMemory");
                    self.state = State::Ignore;
                }
            }
        }
    }

    /// Called on APC end (`Handler.end`, `apc.zig:116-147`). Always resets to
    /// inactive afterward.
    pub fn end(&mut self) -> Option<Command> {
        self.end_with_log(Log::none())
    }

    pub(crate) fn end_with_log(&mut self, log: &Log) -> Option<Command> {
        let state = std::mem::replace(&mut self.state, State::Inactive);
        match state {
            State::Inactive => {
                debug_assert!(false, "end called before start");
                None
            }
            State::Ignore | State::Identify { .. } => None,
            State::Kitty(mut parser) => parser
                .complete_with_log(log)
                .map_err(|err| log_kitty(log, parser.error_name(err)))
                .ok()
                .map(Command::Kitty),
            State::Glyph { data, .. } => {
                let request = glyph::Request::parse(data);
                if request.is_none() {
                    log_glyph(log, "InvalidFormat");
                }
                request.map(Command::Glyph)
            }
            State::Unknown { unknown, .. } => Some(Command::Unknown(unknown)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port of `apc.zig:233-241`, "unknown APC command".
    #[test]
    fn unknown_apc_command() {
        let mut h = Handler::new();
        h.start();
        for byte in b"Xabcdef1234" {
            h.feed(*byte);
        }
        assert!(h.end().is_none());
    }

    fn feed_each(input: &[u8]) -> Handler {
        let mut h = Handler::new();
        h.start();
        for byte in input {
            h.feed(*byte);
        }
        h
    }

    // Zig: apc.zig "garbage Kitty command", "Kitty command with overflow u32"
    // and "Kitty command with overflow i32".
    #[test]
    fn invalid_kitty_commands() {
        for input in [
            &b"Gabcdef1234"[..],
            b"Ga=p,i=10000000000",
            b"Ga=p,i=1,z=-9999999999",
        ] {
            assert_eq!(feed_each(input).end(), None, "{input:?}");
        }
    }

    // Zig: apc.zig "kitty feed error deinits parser".
    #[test]
    fn kitty_feed_error_falls_back_to_ignore() {
        let mut h = feed_each(b"Ga=p,i=10000000000,");
        assert!(matches!(h.state, State::Ignore));
        assert_eq!(h.end(), None);
    }

    // Zig has no test for these. Keys are not kept past 11 bytes, and the
    // payload limit is the handler's, not a smaller one.
    #[test]
    fn kitty_long_key_and_payload() {
        let long_key = [b"G", "k".repeat(4 << 20).as_bytes()].concat();
        let mut h = feed_each(&long_key);
        assert!(matches!(h.state, State::Kitty(_)));
        h.feed_slice(b"=1;");
        assert!(matches!(h.end(), Some(Command::Kitty(_))));

        let payload = "AAAA".repeat((3 << 20) / 4);
        let mut h = Handler::new();
        h.start();
        h.feed_slice(b"Gi=1,s=1,v=1;");
        h.feed_slice(payload.as_bytes());
        let Some(Command::Kitty(cmd)) = h.end() else {
            panic!("the command was dropped");
        };
        assert_eq!(cmd.data.len(), payload.len() / 4 * 3);
    }

    /// Port of `apc.zig:295-312`, "kitty max bytes exceeded".
    #[test]
    fn kitty_max_bytes_exceeded() {
        let mut h = Handler::new();
        h.set_max_bytes(Protocol::Kitty, 4);
        h.start();
        // 'G' identifies kitty, 'a=t;' moves to data state, then feed exceeds
        // max_bytes.
        for byte in b"Ga=t;" {
            h.feed(*byte);
        }
        assert!(!matches!(h.state, State::Ignore));
        for byte in b"abcd" {
            h.feed(*byte);
        }
        assert!(!matches!(h.state, State::Ignore));
        // The 5th data byte exceeds the 4-byte limit.
        h.feed(b'e');
        assert!(matches!(h.state, State::Ignore));
    }

    // Zig: apc.zig "valid Kitty command".
    #[test]
    fn valid_kitty_command() {
        let input = b"Gf=24,s=10,v=20,hello=world";
        assert!(matches!(feed_each(input).end(), Some(Command::Kitty(_))));
    }

    /// Port of `apc.zig:330-338`, "identify with unrecognized command".
    #[test]
    fn identify_with_unrecognized_command() {
        let mut h = Handler::new();
        h.start();
        for byte in b"abcd;payload" {
            h.feed(*byte);
        }
        assert!(h.end().is_none());
    }

    /// Port of `apc.zig:340-348`, "identify buffer overflow".
    #[test]
    fn identify_buffer_overflow() {
        let mut h = Handler::new();
        h.start();
        for byte in b"abcde;payload" {
            h.feed(*byte);
        }
        assert!(h.end().is_none());
    }

    /// Port of `apc.zig:350-356`, "identify with no input".
    #[test]
    fn identify_with_no_input() {
        let mut h = Handler::new();
        h.start();
        assert!(h.end().is_none());
    }

    /// Port of `apc.zig:358-366`, "identify with unknown partial input".
    #[test]
    fn identify_with_unknown_partial_input() {
        let mut h = Handler::new();
        h.start();
        for byte in b"25a" {
            h.feed(*byte);
        }
        assert!(h.end().is_none());
    }

    #[test]
    fn garbage_glyph_command() {
        let mut h = Handler::new();
        h.start();
        for byte in b"25a1;X" {
            h.feed(*byte);
        }
        let cmd = h.end();
        assert_eq!(cmd, None);
    }

    #[test]
    fn valid_glyph_command() {
        let mut h = Handler::new();
        h.start();
        for byte in b"25a1;q;cp=E0A0" {
            h.feed(*byte);
        }
        let cmd = h.end();
        assert_eq!(
            cmd,
            Some(Command::Glyph(glyph::Request::Query(Some(0xe0a0))))
        );
    }

    /// Port of `apc.zig:393-402`, "disabled glyph command is ignored".
    #[test]
    fn disabled_glyph_command_is_ignored() {
        let mut h = Handler::new();
        h.enable(Protocol::Glyph, false);
        h.start();
        for byte in b"25a1;q;cp=e0a0" {
            h.feed(*byte);
        }
        assert!(h.end().is_none());
    }

    fn unknown(max: usize, input: &[u8]) -> Option<Command> {
        let mut h = Handler::new();
        h.unknown_max_bytes = max;
        h.start();
        h.feed_slice(input);
        h.end()
    }

    fn captured(content: &[u8], truncated: bool) -> Option<Command> {
        Some(Command::Unknown(Unknown {
            content: content.to_vec(),
            truncated,
        }))
    }

    // Zig: apc.zig "capture unknown APC command".
    #[test]
    fn capture_unknown_apc_command() {
        assert_eq!(unknown(5, b"abcd;payload"), captured(b"abcd;", true));
    }

    // Zig: apc.zig "capture short unknown APC command".
    #[test]
    fn capture_short_unknown_apc_command() {
        assert_eq!(unknown(16, b"X"), captured(b"X", false));
        assert_eq!(unknown(1, b"XYZ"), captured(b"X", true));
    }

    // Not in Zig: every way out of identification keeps the whole prefix.
    #[test]
    fn capture_unknown_keeps_the_identifier() {
        for input in [&b"25a;x"[..], b"25a12;x", b"25b1;x", b";x", b"2G"] {
            assert_eq!(unknown(64, input), captured(input, false), "{input:?}");
        }
    }

    // Zig: apc.zig "disabled known APC protocol is not unknown".
    #[test]
    fn disabled_known_apc_protocol_is_not_unknown() {
        let mut h = Handler::new();
        h.unknown_max_bytes = 64;
        h.enable(Protocol::Glyph, false);
        h.enable(Protocol::Kitty, false);
        for input in [&b"25a1;q;cp=E0A0"[..], b"Ga=q;", b"25a"] {
            h.start();
            h.feed_slice(input);
            assert_eq!(h.end(), None, "{input:?}");
        }
    }

    // Zig: apc.zig "feedSlice identify split across slices" and "feedSlice
    // valid Kitty command".
    #[test]
    fn feed_slice_identify_split_across_slices() {
        let mut h = Handler::new();
        h.start();
        h.feed_slice(b"G");
        h.feed_slice(b"f=24,s=10,");
        h.feed_slice(b"v=20;aGVsbG8=");
        let Some(Command::Kitty(cmd)) = h.end() else {
            panic!("expected a Kitty command");
        };
        assert_eq!(cmd.data, b"hello");
    }

    // Zig: apc.zig "feedSlice unknown APC command is ignored".
    #[test]
    fn feed_slice_unknown_apc_command_is_ignored() {
        let mut h = Handler::new();
        h.start();
        h.feed_slice(b"Xabcdef1234");
        assert!(matches!(h.state, State::Ignore));
        h.feed_slice(b"more data that is dropped");
        assert_eq!(h.end(), None);
    }

    /// The bulk `feed_slice` path must be byte-for-byte equivalent to feeding
    /// each byte through `feed`, including when the run is split into multiple
    /// slices at arbitrary boundaries (identify / in_data / data_len state
    /// carries across `apc_put_slice` dispatches). Covers the kitty control +
    /// payload sections (incl. embedded ';' and non-payload runs), the glyph
    /// prefix, ignored/unknown commands, and identify-buffer overflow. Analogue
    /// of upstream's "apc bulk slice" / boundary-match tests (f6f79acce).
    #[test]
    fn feed_slice_matches_feed() {
        let cases: &[&[u8]] = &[
            b"Gf=24,s=10,v=20;aGVsbG8=",
            b"Ga=T,q=2;",
            b"G;;;payload;with;semicolons",
            b"Gf=1;",
            b"G",
            b"25a1;1;s=1;AAAA",
            b"25a1;q;cp=e0a0",
            b"Xignored garbage 1234567890",
            b"",
            b"toolongidentifyprefixnosemicolon",
        ];
        for case in cases {
            let expected = {
                let mut h = Handler::new();
                h.start();
                for &b in *case {
                    h.feed(b);
                }
                h.end()
            };

            // One bulk slice.
            let mut single = Handler::new();
            single.start();
            single.feed_slice(case);
            assert_eq!(single.end(), expected, "single slice: {case:?}");

            // Split into two slices at every boundary.
            for split in 0..=case.len() {
                let mut h = Handler::new();
                h.start();
                h.feed_slice(&case[..split]);
                h.feed_slice(&case[split..]);
                assert_eq!(h.end(), expected, "split at {split}: {case:?}");
            }
        }
    }

    /// `feed_slice` must match `feed` exactly at the kitty payload `max_bytes`
    /// cap — including the boundary where the run exactly fills the cap (stays)
    /// versus overflows by one (drops to Ignore) — across every slice split.
    #[test]
    fn feed_slice_matches_feed_at_max_bytes() {
        // 'G' identifies kitty, 'f=1;' ends the (unbounded) control section,
        // then 16 payload bytes exercise the cap at slice granularity.
        let input = b"Gf=1;0123456789ABCDEF";
        for cap in [0usize, 1, 5, 15, 16, 17, 100] {
            let expected = {
                let mut h = Handler::new();
                h.set_max_bytes(Protocol::Kitty, cap);
                h.start();
                for &b in input {
                    h.feed(b);
                }
                h.end()
            };

            let mut single = Handler::new();
            single.set_max_bytes(Protocol::Kitty, cap);
            single.start();
            single.feed_slice(input);
            assert_eq!(single.end(), expected, "cap {cap} single slice");

            for split in 0..=input.len() {
                let mut h = Handler::new();
                h.set_max_bytes(Protocol::Kitty, cap);
                h.start();
                h.feed_slice(&input[..split]);
                h.feed_slice(&input[split..]);
                assert_eq!(h.end(), expected, "cap {cap} split at {split}");
            }
        }
    }
}
