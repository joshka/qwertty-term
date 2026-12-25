//! OSC (Operating System Command) command parsing.
//!
//! Ported from ghostty `src/terminal/osc.zig` + `src/terminal/osc/parsers/`
//! (commit `2da015cd6`); see `docs/analysis/osc.md` for the full survey.
//!
//! This module is the structured consumer of the VT parser's raw OSC byte
//! seam (`docs/analysis/vt-parser.md`, "OSC boundary" section):
//! [`parser::Action::OscStart`]/[`OscPut`](parser::Action::OscPut)/
//! [`OscEnd`](parser::Action::OscEnd). A caller (eventually the `stream`
//! layer; today, tests in this module and downstream consumers) drives
//! [`Parser`] directly from those events:
//!
//! ```
//! use qwertty_term_vt::parser::{self, Action};
//! use qwertty_term_vt::osc;
//!
//! let mut vt = parser::Parser::new();
//! let mut osc_parser = osc::Parser::new();
//!
//! for b in [0x1B, b']'] {
//!     vt.next(b);
//! }
//! osc_parser.reset();
//! for c in "0;my title".bytes() {
//!     let a = vt.next(c);
//!     if let Some(Action::OscPut(b)) = a[1] {
//!         osc_parser.next(b);
//!     }
//! }
//! let a = vt.next(0x07); // BEL
//! let Some(Action::OscEnd(term)) = a[0] else { unreachable!() };
//! let cmd = osc_parser.end(Some(term)).unwrap();
//! assert_eq!(cmd, osc::Command::ChangeWindowTitle(b"my title".to_vec()));
//! ```
//!
//! Ghostty's `osc.Parser` has one state for each prefix of each number it
//! knows. This port collects the number and looks it up once, at the first
//! byte that can't extend it. The result is the same: the same sequences are
//! valid, and each command has the same capture limit (see
//! `docs/analysis/osc.md` divergence #2).

mod kitty_metadata;
mod parsers;
pub mod rgb;
mod string_encoding;
mod support;

use crate::log::Log;

pub use parsers::change_window_title::TitleMode;
pub use parsers::color::{ColorList, ColorRequest, ColorTarget};
pub use parsers::hierarchical_context::{
    ContextAction, ContextType, ExitStatus, HierarchicalContext, UnescapedString,
};
pub use parsers::kitty_clipboard_protocol::{
    ClipboardLocation, ClipboardOperation, ClipboardStatus, KittyClipboardProtocol,
};
pub use parsers::kitty_color::{
    KittyColorKind, KittyColorProtocol, KittyColorRequest, KittyColorSpecial,
};
pub use parsers::kitty_desktop_notification::{
    KittyDesktopNotification, NotificationAction, NotificationOccasion, NotificationPayload,
    NotificationUrgency,
};
pub use parsers::kitty_dnd_protocol::{DndEventType, KittyDndProtocol};
pub use parsers::kitty_text_sizing::{HAlign, KittyTextSizing, VAlign};
pub use parsers::program_status;
pub use parsers::program_status::{
    ProgramState, ProgramStatus, ProgramStatusKind, ProgramStatusReport,
};
pub use parsers::semantic_prompt::{
    Click, ClickEvents, PromptKind, Redraw, SemanticPrompt, SemanticPromptAction,
};
pub use rgb::{Dynamic, Special};
pub use string_encoding::DecodeError;

/// Maximum size of a "normal" OSC capture buffer, before an allocator
/// (i.e. unbounded growth) is required. Port of `osc.zig` `Parser.MAX_BUF`.
pub const MAX_BUF: usize = 2048;

/// Default limit for commands that may exceed [`MAX_BUF`]. OSC input is
/// untrusted, so these captures must be bounded. Port of `osc.zig`
/// `Parser.MAX_ALLOCATING_BUF`.
pub const MAX_ALLOCATING_BUF: usize = 8 * 1024 * 1024;

/// The terminator used to end an OSC command. Port of `osc.zig`
/// `Terminator`.
///
/// For OSC commands that demand a response, ghostty tries to match the
/// terminator used in the request, since that is most likely to be
/// accepted by the calling program.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Terminator {
    /// The preferred string terminator: ESC followed by `\`.
    #[default]
    St,
    /// Some applications and terminals use BEL (0x07) as the terminator.
    Bel,
}

impl Terminator {
    /// Initialize the terminator based on the last byte seen. Port of
    /// `osc.zig` `Terminator.init`.
    pub fn init(ch: Option<u8>) -> Terminator {
        match ch {
            Some(0x07) => Terminator::Bel,
            _ => Terminator::St,
        }
    }

    /// The terminator as a string. Port of `osc.zig` `Terminator.string`.
    pub fn as_str(self) -> &'static str {
        match self {
            Terminator::St => "\x1b\\",
            Terminator::Bel => "\x07",
        }
    }

    /// The terminator as a byte string.
    pub fn as_bytes(self) -> &'static [u8] {
        self.as_str().as_bytes()
    }
}

/// The data of an OSC 52 sequence, as sent. Clipboard contents are private, so
/// the `Debug` output shows only the length.
#[derive(Clone, PartialEq, Eq)]
pub struct ClipboardData(pub String);

impl std::ops::Deref for ClipboardData {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ClipboardData {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} bytes", self.0.len())
    }
}

/// A parsed OSC command. Port of `osc.zig` `Command` (the `Key` union).
///
/// `Command::Invalid` from the Zig source has no variant here: Rust's
/// `Option<Command>` (the return type of [`Parser::end`]) plays that role,
/// so a failed/invalid parse is `None`, not a sentinel variant.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// OSC 0/2: set the window title. The bytes are as sent, so check that they are UTF-8.
    ChangeWindowTitle(Vec<u8>),
    /// OSC 1: set the window icon name. Parsed but not acted on (ghostty
    /// doesn't define icon-name semantics either).
    ChangeWindowIcon(Vec<u8>),
    /// OSC 133: semantic prompt marker.
    SemanticPrompt(SemanticPrompt),
    /// OSC 52: get/set clipboard contents.
    ClipboardContents {
        kind: u8,
        /// `?` to read the clipboard, otherwise base64 data to write to it.
        data: ClipboardData,
        terminator: Terminator,
    },
    /// OSC 7: report the current working directory.
    ReportPwd { value: Vec<u8> },
    /// OSC 22: set the mouse cursor shape.
    MouseShape { value: Vec<u8> },
    /// OSC 4,5,10-19,104,105,110-119: color get/set/reset operations.
    ColorOperation {
        requests: ColorList,
        terminator: Terminator,
    },
    /// OSC 21: kitty color protocol.
    KittyColorProtocol(KittyColorProtocol),
    /// OSC 9 / OSC 777: desktop notification.
    ShowDesktopNotification { title: Vec<u8>, body: Vec<u8> },
    /// OSC 8: start a hyperlink.
    HyperlinkStart { id: Option<Vec<u8>>, uri: Vec<u8> },
    /// OSC 8: end a hyperlink.
    HyperlinkEnd,
    /// ConEmu OSC 9;1: sleep.
    ConemuSleep { duration_ms: u16 },
    /// ConEmu OSC 9;2: show a GUI message box.
    ConemuShowMessageBox(Vec<u8>),
    /// ConEmu OSC 9;3: change tab title.
    ConemuChangeTabTitle(ConemuChangeTabTitle),
    /// ConEmu OSC 9;4: progress report.
    ConemuProgressReport(ProgressReport),
    /// ConEmu OSC 9;5: wait for input.
    ConemuWaitInput,
    /// ConEmu OSC 9;6: GUI macro.
    ConemuGuimacro(Vec<u8>),
    /// ConEmu OSC 9;7: run a process.
    ConemuRunProcess(Vec<u8>),
    /// ConEmu OSC 9;8: output an environment variable.
    ConemuOutputEnvironmentVariable(Vec<u8>),
    /// ConEmu OSC 9;10: xterm keyboard/output emulation.
    ConemuXtermEmulation {
        keyboard: Option<bool>,
        output: Option<bool>,
    },
    /// ConEmu OSC 9;11: comment.
    ConemuComment(Vec<u8>),
    /// OSC 66: kitty text sizing protocol.
    KittyTextSizing(KittyTextSizing),
    /// OSC 5522: kitty clipboard protocol.
    KittyClipboardProtocol(KittyClipboardProtocol),
    /// OSC 72: kitty drag-and-drop protocol.
    KittyDndProtocol(KittyDndProtocol),
    /// OSC 3008: hierarchical context signalling (UAPI spec).
    HierarchicalContext(HierarchicalContext),
    /// OSC 99: kitty desktop notification.
    KittyDesktopNotification(KittyDesktopNotification),
    /// A sequence whose number this parser does not implement. Only produced
    /// when [`Parser::unknown_max_bytes`] is nonzero.
    Unknown(UnknownOsc),
    /// OSC 7501: program status protocol.
    ProgramStatus(ProgramStatus),
}

/// An OSC sequence whose number this parser does not implement. Port of
/// `osc.zig` `Command.Unknown`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownOsc {
    /// Every byte of the sequence, including the number at the start.
    pub content: Vec<u8>,
    /// True if the sequence was longer than [`Parser::unknown_max_bytes`], in
    /// which case `content` is only its beginning.
    pub truncated: bool,
    /// How the program ended the sequence. End a reply the same way.
    pub terminator: Terminator,
}

/// The `9;3` payload: either a reset back to the default tab title, or a
/// new value. Port of `osc9.zig`'s anonymous
/// `union(enum) { reset, value: [:0]const u8 }`.
///
/// Kept as a distinct variant (not `Value(String::new())`) because `9;3;`
/// (trailing `;`, nothing after) is a *reset*, not an empty-string value
/// (`docs/analysis/osc.md` divergence #5).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConemuChangeTabTitle {
    Reset,
    Value(Vec<u8>),
}

/// ConEmu OSC 9;4 progress state. Port of `osc.zig` `Command.ProgressReport`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProgressReport {
    pub state: ProgressState,
    pub progress: Option<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgressState {
    Remove,
    Set,
    Error,
    Indeterminate,
    Pause,
}

/// The longest OSC number this parser implements.
const MAX_NUMBER_LEN: usize = 4;

/// The largest buffer kept for reuse after a sequence ends.
const MAX_RETAINED_CAPACITY: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum State {
    /// Collecting the number, up to the first `;`.
    #[default]
    Number,
    /// Collecting the body of a supported command. `body` is where it starts
    /// in the buffer, and `end` is the most the buffer may hold.
    Body { body: usize, end: usize },
    /// Dropping everything until the next reset.
    Invalid,
    /// Collecting a sequence whose number isn't implemented.
    Unknown { end: usize },
    /// Like `Unknown`, but over the limit, so later bytes are dropped.
    UnknownTruncated,
}

/// The incremental OSC parser. Port of `osc.zig` `Parser`.
///
/// Drives from the VT parser's raw OSC byte seam: call [`Parser::reset`] on
/// `OscStart`, [`Parser::next`] or [`Parser::next_slice`] for the bytes, and
/// [`Parser::end`] on `OscEnd` (passing the terminating byte from that event)
/// to get a [`Command`].
#[derive(Debug)]
pub struct Parser {
    /// Whether captures larger than [`MAX_BUF`] are permitted. Mirrors Zig's
    /// `alloc: ?Allocator` (`docs/analysis/osc.md` divergence #3).
    allow_unbounded: bool,

    /// The most body bytes to keep for commands that may exceed [`MAX_BUF`].
    /// A longer command is invalid.
    pub max_allocating_bytes: usize,

    /// The most bytes to keep from each sequence whose number this parser does
    /// not implement.
    ///
    /// Zero, the default, discards these sequences. Any other value makes
    /// [`end`](Self::end) return [`Command::Unknown`] with the sequence's
    /// bytes. A longer sequence is still returned, with `truncated` set.
    /// Without [`with_allocator`](Self::with_allocator), limits over
    /// [`MAX_BUF`] behave like `MAX_BUF`.
    pub unknown_max_bytes: usize,

    /// The bytes of the sequence, starting with its number.
    buf: Vec<u8>,
    state: State,
}

impl Default for Parser {
    fn default() -> Parser {
        Parser {
            allow_unbounded: false,
            max_allocating_bytes: MAX_ALLOCATING_BUF,
            unknown_max_bytes: 0,
            buf: Vec::new(),
            state: State::Number,
        }
    }
}

impl Parser {
    /// Create a parser that only permits fixed-size (2048-byte) capture. Color
    /// operations will fail to parse. Port of `osc.zig` `Parser.init(null)`.
    pub fn new() -> Parser {
        Parser::default()
    }

    /// Create a parser that permits larger captures. Port of `osc.zig`
    /// `Parser.init(alloc)` with a real allocator.
    pub fn with_allocator() -> Parser {
        Parser {
            allow_unbounded: true,
            ..Parser::default()
        }
    }

    /// Reset the parser state for a new OSC sequence. Port of `osc.zig`
    /// `Parser.reset`.
    pub fn reset(&mut self) {
        self.buf.clear();
        self.buf.shrink_to(MAX_RETAINED_CAPACITY);
        self.state = State::Number;
    }

    /// Feed the next byte of the OSC body. Port of `osc.zig` `Parser.next`.
    #[inline]
    pub fn next(&mut self, c: u8) {
        match self.state {
            State::Body { end, .. } if self.buf.len() < end => self.buf.push(c),
            State::Invalid => {}
            _ => self.next_slice(&[c]),
        }
    }

    /// Feed many bytes. The same as calling [`next`](Self::next) for each one,
    /// but the body is appended in bulk. Port of `osc.zig` `Parser.nextSlice`.
    pub fn next_slice(&mut self, mut bytes: &[u8]) {
        while self.state == State::Number {
            let Some((&c, rest)) = bytes.split_first() else {
                return;
            };
            bytes = rest;
            self.next_number(c);
        }
        match self.state {
            State::Number | State::Invalid | State::UnknownTruncated => {}
            State::Body { end, .. } => {
                if !self.append(bytes, end) {
                    self.state = State::Invalid;
                }
            }
            State::Unknown { end } => {
                if !self.append(bytes, end) {
                    self.state = State::UnknownTruncated;
                }
            }
        }
    }

    /// Append up to a buffer length of `end`. Returns false if some bytes
    /// didn't fit.
    fn append(&mut self, bytes: &[u8], end: usize) -> bool {
        let n = bytes.len().min(end.saturating_sub(self.buf.len()));
        self.buf.extend_from_slice(&bytes[..n]);
        n == bytes.len()
    }

    fn next_number(&mut self, c: u8) {
        if c != b';' {
            if c.is_ascii_digit() && self.buf.len() < MAX_NUMBER_LEN {
                self.buf.push(c);
            } else {
                self.unknown_or_invalid(Some(c));
            }
            return;
        }
        let max = match parsers::mode(&self.buf) {
            None => return self.unknown_or_invalid(Some(c)),
            Some(parsers::Mode::FixedNeedsAllocator) if !self.allow_unbounded => {
                self.state = State::Invalid;
                return;
            }
            Some(parsers::Mode::Allocating) if self.allow_unbounded => self.max_allocating_bytes,
            Some(_) => MAX_BUF,
        };
        self.buf.push(c);
        let body = self.buf.len();
        self.state = State::Body {
            body,
            end: body.saturating_add(max),
        };
    }

    /// The number isn't one this parser implements. Start collecting it if
    /// that is enabled. `c` is the byte that made it unknown, or `None` at the
    /// end of the sequence.
    fn unknown_or_invalid(&mut self, c: Option<u8>) {
        if self.unknown_max_bytes == 0 {
            self.state = State::Invalid;
            return;
        }
        let end = if self.allow_unbounded {
            self.unknown_max_bytes
        } else {
            self.unknown_max_bytes.min(MAX_BUF)
        };
        let fits = self.buf.len() <= end;
        self.buf.truncate(end);
        self.state = if fits && self.append(c.as_slice(), end) {
            State::Unknown { end }
        } else {
            State::UnknownTruncated
        };
    }

    /// End the sequence and return the parsed command, if any. Port of
    /// `osc.zig` `Parser.end`.
    ///
    /// `terminator_ch` is the byte that ended the sequence. Commands that
    /// reply end their reply the same way: BEL (0x07) gets a BEL, and anything
    /// else gets an ST.
    ///
    /// A program can cancel a sequence by sending CAN (0x18) or SUB (0x1a)
    /// instead of a terminator. Pass that byte, and this returns `None`
    /// whatever the sequence contained. This matches xterm.
    pub fn end(&mut self, terminator_ch: Option<u8>) -> Option<Command> {
        self.end_with_log(terminator_ch, Log::none())
    }

    /// Like [`end`](Self::end), and send messages about an invalid command to `log`.
    pub(crate) fn end_with_log(&mut self, terminator_ch: Option<u8>, log: &Log) -> Option<Command> {
        if matches!(terminator_ch, Some(0x18 | 0x1a)) {
            return None;
        }
        let terminator = Terminator::init(terminator_ch);

        // The sequence ended at its number. Some commands allow that. An
        // empty sequence has no number, so it isn't reported as unknown.
        if self.state == State::Number {
            if self.buf.is_empty() {
                return None;
            }
            match parsers::mode(&self.buf) {
                Some(parsers::Mode::FixedNeedsAllocator) if !self.allow_unbounded => return None,
                Some(_) => return parsers::dispatch(&self.buf, b"", false, terminator, log),
                None => self.unknown_or_invalid(None),
            }
        }

        match self.state {
            State::Number | State::Invalid => None,
            State::Body { body, end } => parsers::dispatch(
                &self.buf[..body - 1],
                &self.buf[body - 1..],
                self.buf.len() == end,
                terminator,
                log,
            ),
            State::Unknown { .. } | State::UnknownTruncated => Some(Command::Unknown(UnknownOsc {
                content: self.buf.clone(),
                truncated: self.state == State::UnknownTruncated,
                terminator,
            })),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parser::{self, Action};

    fn feed(
        vt: &mut parser::Parser,
        osc: &mut Parser,
        body: &str,
        terminator: u8,
    ) -> Option<Command> {
        vt.next(0x1B);
        {
            let a = vt.next(b']');
            assert!(matches!(a[2], Some(Action::OscStart)));
        }
        osc.reset();
        for c in body.bytes() {
            let a = vt.next(c);
            let Some(Action::OscPut(b)) = a[1] else {
                panic!("expected OscPut, got {a:?}");
            };
            osc.next(b);
        }
        let a = vt.next(terminator);
        let Some(Action::OscEnd(term)) = a[0] else {
            panic!("expected OscEnd, got {a:?}");
        };
        osc.end(Some(term))
    }

    #[test]
    fn seam_integration_change_window_title() {
        let mut vt = parser::Parser::new();
        let mut osc = Parser::new();
        let cmd = feed(&mut vt, &mut osc, "0;abc", 0x07);
        assert_eq!(cmd, Some(Command::ChangeWindowTitle(b"abc".to_vec())));
    }

    #[test]
    fn terminator_init() {
        assert_eq!(Terminator::init(Some(0x07)), Terminator::Bel);
        assert_eq!(Terminator::init(Some(0x1B)), Terminator::St);
        assert_eq!(Terminator::init(None), Terminator::St);
    }

    #[test]
    fn buffer_overflow_without_allocator_invalidates() {
        let mut p = Parser::new();
        for c in b"0;" {
            p.next(*c);
        }
        for _ in 0..(MAX_BUF + 10) {
            p.next(b'a');
        }
        assert_eq!(p.end(None), None);
    }

    fn parse(p: &mut Parser, body: &[u8], term: Option<u8>) -> Option<Command> {
        p.reset();
        p.next_slice(body);
        p.end(term)
    }

    // Zig: osc.zig "Parser end with CAN or SUB cancels the command".
    #[test]
    fn end_with_can_or_sub_cancels() {
        let mut p = Parser::with_allocator();
        assert_eq!(parse(&mut p, b"2;title", Some(0x18)), None);
        assert_eq!(parse(&mut p, b"52;c;Zm9v", Some(0x1a)), None);
        assert_eq!(
            parse(&mut p, b"2;title", Some(0x07)),
            Some(Command::ChangeWindowTitle(b"title".to_vec()))
        );
    }

    // Zig: osc.zig "Parser allocating captures have a hard limit".
    #[test]
    fn allocating_captures_have_a_hard_limit() {
        let limit = MAX_BUF + 1;
        for prefix in ["52;", "66;", "72;", "99;", "5522;"] {
            let mut p = Parser::with_allocator();
            p.max_allocating_bytes = limit;
            for c in prefix.bytes() {
                p.next(c);
            }
            for _ in 0..limit {
                p.next(b'a');
            }
            assert!(matches!(p.state, State::Body { .. }));
            assert_eq!(p.buf.len(), prefix.len() + limit);

            p.next(b'a');
            assert_eq!(p.state, State::Invalid);
            assert_eq!(p.buf.len(), prefix.len() + limit);
        }
    }

    // Zig: osc.zig "Parser nextSlice allocating captures have a hard limit".
    #[test]
    fn next_slice_allocating_captures_have_a_hard_limit() {
        let limit = MAX_BUF + 1;
        let mut p = Parser::with_allocator();
        p.max_allocating_bytes = limit;
        p.next_slice(b"52;");
        p.next_slice(&vec![b'a'; limit]);
        assert!(matches!(p.state, State::Body { .. }));

        p.next_slice(b"a");
        assert_eq!(p.state, State::Invalid);
        assert_eq!(p.buf.len(), 3 + limit);
        assert_eq!(p.end(None), None);
    }

    // Zig: osc.zig "Parser nextSlice overflowing slice is truncated at the
    // limit".
    #[test]
    fn next_slice_overflowing_slice_is_truncated() {
        let mut p = Parser::with_allocator();
        p.max_allocating_bytes = 4;
        p.next_slice(b"52;abcdef");
        assert_eq!(p.state, State::Invalid);
        assert_eq!(p.buf, b"52;abcd");
        assert_eq!(p.end(None), None);
    }

    // Zig: osc.zig "Parser nextSlice matches per-byte parsing".
    #[test]
    fn next_slice_matches_per_byte() {
        let input = b"52;c;aGVsbG8=";
        for split in 0..=input.len() {
            let mut p = Parser::with_allocator();
            p.next_slice(&input[..split]);
            p.next_slice(&input[split..]);
            assert_eq!(
                p.end(None),
                Some(Command::ClipboardContents {
                    kind: b'c',
                    data: ClipboardData("aGVsbG8=".to_string()),
                    terminator: Terminator::St,
                })
            );
        }
    }

    // Zig: osc.zig "Parser allocating capture limit includes parser-added
    // bytes".
    #[test]
    fn allocating_capture_limit_includes_parser_added_bytes() {
        let mut p = Parser::with_allocator();
        p.max_allocating_bytes = 4;
        assert_eq!(parse(&mut p, b"52;;abc", None), None);
        assert!(parse(&mut p, b"52;;ab", None).is_some());
    }

    // Not in Zig: a huge OSC must not pin its buffer for the parser's life.
    #[test]
    fn reset_releases_large_buffers() {
        let mut p = Parser::with_allocator();
        p.next_slice(b"52;c;");
        p.next_slice(&vec![b'a'; 1024 * 1024]);
        p.reset();
        assert!(p.buf.capacity() <= MAX_RETAINED_CAPACITY);
    }

    // Not in Zig: the parser keeps titles as sent. The stream ignores one that
    // isn't UTF-8.
    #[test]
    fn invalid_utf8_title_is_kept() {
        let mut p = Parser::with_allocator();
        assert_eq!(
            parse(&mut p, b"0;a\xffb", Some(0x07)),
            Some(Command::ChangeWindowTitle(b"a\xffb".to_vec()))
        );
    }

    fn unknown(p: &mut Parser, body: &[u8], term: Option<u8>) -> UnknownOsc {
        match parse(p, body, term) {
            Some(Command::Unknown(u)) => u,
            other => panic!("expected Unknown, got {other:?}"),
        }
    }

    // Zig: unknown.zig "OSC unknown: prefix state names are the bytes
    // consumed". There are no prefix states here, so check that every
    // implemented number is known and every shorter prefix isn't lost.
    #[test]
    fn unknown_every_prefix_is_kept() {
        for number in ["3008", "5522", "7501", "1337", "119", "105", "777"] {
            for len in 1..=number.len() {
                let mut p = Parser::with_allocator();
                p.unknown_max_bytes = 64;
                let prefix = &number.as_bytes()[..len];
                let result = parse(&mut p, prefix, None);
                if parsers::mode(prefix).is_none() {
                    assert!(
                        matches!(&result, Some(Command::Unknown(u)) if u.content == prefix),
                        "{prefix:?}: {result:?}"
                    );
                } else {
                    assert!(!matches!(result, Some(Command::Unknown(_))), "{prefix:?}");
                }
            }
        }
    }

    // Zig: unknown.zig "OSC unknown: disabled by default".
    #[test]
    fn unknown_disabled_by_default() {
        let mut p = Parser::with_allocator();
        assert_eq!(p.unknown_max_bytes, 0);
        assert_eq!(parse(&mut p, b"7400;status=busy", Some(0x07)), None);
        assert_eq!(p.state, State::Invalid);
        assert_eq!(p.buf, b"7400", "the body must not be kept");
        assert_eq!(parse(&mut p, b"77", Some(0x07)), None);
    }

    // Zig: unknown.zig "OSC unknown: reported".
    #[test]
    fn unknown_reported() {
        use Terminator::{Bel, St};
        for (input, term, terminator) in [
            ("7400;status=busy", Some(0x1b), St),
            ("7400", Some(0x07), Bel),
            ("3;x", Some(0x1b), St),
            ("30;x", Some(0x1b), St),
            ("300;x", Some(0x1b), St),
            ("55;x", Some(0x1b), St),
            ("552;x", Some(0x1b), St),
            ("6;x", Some(0x1b), St),
            ("77;x", Some(0x1b), St),
            ("3", Some(0x1b), St),
            ("300", Some(0x1b), St),
            ("77", Some(0x07), Bel),
            ("1338;x", Some(0x1b), St),
            ("1339", Some(0x1b), St),
            ("0133;x", Some(0x1b), St),
            ("I;name", Some(0x1b), St),
            ("133 x", Some(0x1b), St),
            (";x", Some(0x1b), St),
            ("7400;x", None, St),
            // Not in Zig: longer than any number this parser knows.
            ("133713371337;x", None, St),
        ] {
            let mut p = Parser::with_allocator();
            p.unknown_max_bytes = 64;
            let u = unknown(&mut p, input.as_bytes(), term);
            assert_eq!(u.content, input.as_bytes());
            assert!(!u.truncated, "{input:?}");
            assert_eq!(u.terminator, terminator, "{input:?}");
        }
    }

    // Zig: unknown.zig "OSC unknown: supported commands are unchanged".
    #[test]
    fn unknown_supported_commands_are_unchanged() {
        let mut p = Parser::with_allocator();
        p.unknown_max_bytes = 64;
        assert_eq!(
            parse(&mut p, b"0;title", Some(0x07)),
            Some(Command::ChangeWindowTitle(b"title".to_vec()))
        );
        for body in ["9;4;9", "1337;SetUserVar=foo=YmFy", "7"] {
            let result = parse(&mut p, body.as_bytes(), Some(0x07));
            assert!(!matches!(result, Some(Command::Unknown(_))), "{body:?}");
        }
        assert_eq!(parse(&mut p, b"", Some(0x07)), None);
    }

    // Zig: unknown.zig "OSC unknown: aborted sequences are dropped".
    #[test]
    fn unknown_aborted_sequences_are_dropped() {
        let mut p = Parser::with_allocator();
        p.unknown_max_bytes = 64;
        assert_eq!(parse(&mut p, b"7400;x", Some(0x18)), None);
        assert_eq!(parse(&mut p, b"7400;x", Some(0x1a)), None);
        assert_eq!(parse(&mut p, b"77", Some(0x18)), None);
    }

    // Zig: unknown.zig "OSC unknown: truncated at the limit".
    #[test]
    fn unknown_truncated_at_the_limit() {
        let mut p = Parser::with_allocator();
        p.unknown_max_bytes = 8;
        let u = unknown(&mut p, b"7400;abc", Some(0x07));
        assert_eq!((&u.content[..], u.truncated), (&b"7400;abc"[..], false));
        let u = unknown(&mut p, b"7400;abcd", Some(0x07));
        assert_eq!((&u.content[..], u.truncated), (&b"7400;abc"[..], true));

        p.reset();
        p.next_slice(b"7400;abcdef");
        p.next_slice(b"ghi");
        p.next(b'j');
        match p.end(Some(0x07)) {
            Some(Command::Unknown(u)) => {
                assert_eq!((&u.content[..], u.truncated), (&b"7400;abc"[..], true));
            }
            other => panic!("expected Unknown, got {other:?}"),
        }
    }

    // Zig: unknown.zig "OSC unknown: limit smaller than the identifier".
    #[test]
    fn unknown_limit_smaller_than_the_identifier() {
        let mut p = Parser::with_allocator();
        for (max, input, content) in [
            (2, &b"7400;x"[..], &b"74"[..]),
            (2, b"77x", b"77"),
            (1, b"77", b"7"),
        ] {
            p.unknown_max_bytes = max;
            let u = unknown(&mut p, input, Some(0x07));
            assert_eq!((&u.content[..], u.truncated), (content, true));
        }
    }

    // Zig: unknown.zig "OSC unknown: allocating tier".
    #[test]
    fn unknown_allocating_tier() {
        let limit = MAX_BUF * 2;
        let mut p = Parser::with_allocator();
        p.unknown_max_bytes = limit;
        p.next_slice(b"7400;");
        p.next_slice(&vec![b'a'; limit - 5]);
        assert!(matches!(p.state, State::Unknown { .. }));
        p.next_slice(b"a");
        assert_eq!(p.state, State::UnknownTruncated);
        match p.end(Some(0x07)) {
            Some(Command::Unknown(u)) => {
                assert!(u.truncated);
                assert_eq!(u.content.len(), limit);
                assert!(u.content.starts_with(b"7400;aaa"));
            }
            other => panic!("expected Unknown, got {other:?}"),
        }
    }

    // Zig: unknown.zig "OSC unknown: large limit without allocator uses fixed
    // buffer".
    #[test]
    fn unknown_large_limit_without_allocator() {
        let mut p = Parser::new();
        p.unknown_max_bytes = MAX_BUF * 2;
        let mut body = b"7400;".to_vec();
        body.resize(5 + MAX_BUF, b'a');
        let u = unknown(&mut p, &body, Some(0x07));
        assert!(u.truncated);
        assert_eq!(u.content.len(), MAX_BUF);
    }

    // Zig: unknown.zig "OSC unknown: nextSlice matches per-byte parsing".
    #[test]
    fn unknown_next_slice_matches_per_byte() {
        for input in [
            &b"7400;status=busy:jobs=4"[..],
            b"I;name",
            b"1338;x",
            b"77",
            b"7400;abcdefghijklmnop",
        ] {
            let mut p = Parser::with_allocator();
            p.unknown_max_bytes = 12;
            for &c in input {
                p.next(c);
            }
            let expected = p.end(Some(0x07));
            assert!(matches!(expected, Some(Command::Unknown(_))));
            for split in 0..=input.len() {
                p.reset();
                p.next_slice(&input[..split]);
                p.next_slice(&input[split..]);
                assert_eq!(p.end(Some(0x07)), expected);
            }
        }
    }
}
