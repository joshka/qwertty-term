//! OSC 7501: program status protocol. Port of
//! `osc/parsers/program_status.zig`.
//!
//! Specification: <https://www.superlogical.com/rex/docs/build/program-status>
//!
//! A program uses this protocol to tell the terminal what it is doing: idle,
//! working, done, waiting on the user, or failed. Each report is a list of
//! `key=value` pairs separated by colons:
//!
//! ```text
//! ESC ] 7501 ; state=working:app=cargo:progress=40 ESC \
//! ```
//!
//! A terminal keeps one record per id, and each report replaces its record
//! completely. This parser only reads and validates one report at a time.
//! Keeping records is up to the code that handles the command.

use crate::log::Log;
use base64::Engine as _;

use crate::osc::kitty_metadata::{Values, trim};
use crate::osc::{Command, Terminator};

// Size limits from the specification. Every limit counts bytes. A report that
// breaks any limit is discarded as a whole.

/// The longest whole sequence, from `ESC ]` through the terminator.
pub const MAX_SEQUENCE_BYTES: usize = 4096;
/// The longest body, everything after `7501;`, assuming the longer
/// terminator (`ESC \`).
pub const MAX_BODY_BYTES: usize = MAX_SEQUENCE_BYTES - "\x1b]7501;".len() - "\x1b\\".len();
/// The longest key, including keys this parser doesn't know.
pub const MAX_KEY_BYTES: usize = 16;
/// The longest `msg` value before and after base64 decoding.
pub const MAX_MSG_ENCODED_BYTES: usize = 2732;
pub const MAX_MSG_BYTES: usize = 2048;
/// The longest `title` value before and after base64 decoding.
pub const MAX_TITLE_ENCODED_BYTES: usize = 256;
pub const MAX_TITLE_BYTES: usize = 192;
/// The longest `app` value.
pub const MAX_APP_BYTES: usize = 32;
/// The longest `id`, the longest part between two slashes, and the most parts
/// an id can have.
pub const MAX_ID_BYTES: usize = 128;
pub const MAX_ID_SEGMENT_BYTES: usize = 32;
pub const MAX_ID_DEPTH: usize = 8;

/// The body of the reply to a support query.
///
/// A terminal that supports the protocol answers `OSC 7501 ; ? ST` with
/// another OSC 7501 that has this body and the query's terminator. The lists
/// are the states and kinds this parser accepts. `clear` is left out because
/// it isn't a state.
pub const QUERY_REPLY: &str =
    "?:states=idle,working,done,blocked,error:kinds=permission,question,auth";

/// A parsed OSC 7501 sequence. Port of `program_status.zig` `Command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProgramStatus {
    /// The program asked whether the terminal supports the protocol. Reply
    /// with [`QUERY_REPLY`], ended with this terminator.
    Query(Terminator),
    /// A valid status report for one record.
    Report(ProgramStatusReport),
}

/// The value of the required `state` key.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramState {
    /// At rest, waiting for the user's next instruction.
    Idle,
    /// Running. May carry a progress percentage.
    Working,
    /// Finished a piece of work the user hasn't looked at yet.
    Done,
    /// Can't continue until the user does something. The report's `kind` says
    /// what. May carry a progress percentage.
    Blocked,
    /// Failed and stopped.
    Error,
    /// Not a real state. Removes the addressed record and every record beneath
    /// it. Without an id, it removes every record.
    Clear,
}

impl ProgramState {
    /// The name used by the protocol.
    pub fn as_str(self) -> &'static str {
        match self {
            ProgramState::Idle => "idle",
            ProgramState::Working => "working",
            ProgramState::Done => "done",
            ProgramState::Blocked => "blocked",
            ProgramState::Error => "error",
            ProgramState::Clear => "clear",
        }
    }

    fn parse(s: &[u8]) -> Option<ProgramState> {
        Some(match s {
            b"idle" => ProgramState::Idle,
            b"working" => ProgramState::Working,
            b"done" => ProgramState::Done,
            b"blocked" => ProgramState::Blocked,
            b"error" => ProgramState::Error,
            b"clear" => ProgramState::Clear,
            _ => return None,
        })
    }
}

/// What a blocked program needs from the user.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProgramStatusKind {
    /// Approval to do something.
    Permission,
    /// An answer the user has to type.
    Question,
    /// A login, token, or other credential.
    Auth,
}

impl ProgramStatusKind {
    /// The name used by the protocol.
    pub fn as_str(self) -> &'static str {
        match self {
            ProgramStatusKind::Permission => "permission",
            ProgramStatusKind::Question => "question",
            ProgramStatusKind::Auth => "auth",
        }
    }
}

/// A status report that passed every check in the specification. Port of
/// `program_status.zig` `Report`.
///
/// If the program sent a key more than once, the last value wins. A key the
/// program didn't send reads as `None`, which means the record no longer has
/// that value, not that the old value should be kept.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgramStatusReport {
    pub state: ProgramState,
    /// Everything after `7501;`, already validated.
    data: Vec<u8>,
}

impl ProgramStatusReport {
    /// A report that removes every record, as a full reset does.
    pub fn clear() -> Self {
        Self {
            state: ProgramState::Clear,
            data: Vec::new(),
        }
    }

    fn last(&self, key: &'static str) -> Option<&str> {
        // Allowed value bytes are all ASCII.
        std::str::from_utf8(last_value(key, &self.data)?).ok()
    }

    /// The record this report is about. Without it, the report is about the
    /// program itself. A `/` makes one record the child of another.
    pub fn id(&self) -> Option<&str> {
        self.last("id")
    }

    /// What a blocked program needs. Only read when the state is `blocked`.
    /// An unknown kind reads as `None`.
    pub fn kind(&self) -> Option<ProgramStatusKind> {
        if self.state != ProgramState::Blocked {
            return None;
        }
        match self.last("kind")? {
            "permission" => Some(ProgramStatusKind::Permission),
            "question" => Some(ProgramStatusKind::Question),
            "auth" => Some(ProgramStatusKind::Auth),
            _ => None,
        }
    }

    /// Progress from 0 to 100. Only read when the state is `working` or
    /// `blocked`. `None` means the program has no percentage to report.
    pub fn progress(&self) -> Option<u8> {
        if !matches!(self.state, ProgramState::Working | ProgramState::Blocked) {
            return None;
        }
        crate::parse_int::parse_unsigned(self.last("progress")?).filter(|&n| n <= 100)
    }

    /// A stable name for the program that a machine can match on, such as
    /// `cargo`. The label for people is [`title`](Self::title).
    pub fn app(&self) -> Option<&str> {
        self.last("app").filter(|v| is_name(v.as_bytes()))
    }

    /// The `title` value as sent, still base64.
    pub fn title_encoded(&self) -> Option<&str> {
        self.last("title").filter(|v| !v.is_empty())
    }

    /// The `msg` value as sent, still base64.
    pub fn msg_encoded(&self) -> Option<&str> {
        self.last("msg").filter(|v| !v.is_empty())
    }

    /// A short label for the record, meant for people. It has no control
    /// characters but is otherwise untrusted text.
    pub fn title(&self) -> Option<String> {
        decode_text(self.title_encoded()?.as_bytes()).ok()
    }

    /// One line of text for people about what the record is doing. It has no
    /// control characters but is otherwise untrusted text.
    pub fn msg(&self) -> Option<String> {
        decode_text(self.msg_encoded()?.as_bytes()).ok()
    }
}

/// Parse OSC 7501. Port of `program_status.zig` `parse`.
///
/// Single pairs are treated leniently: one that is malformed or has an unknown
/// key is skipped. The report as a whole is strict, and is dropped when the
/// state is missing or unknown, any value is over its limit, an id is
/// malformed, or text isn't base64 of printable UTF-8. An invalid id drops the
/// report so that it can never fall back to the root record.
pub fn parse(rest: &[u8], terminator: Terminator, log: &Log) -> Option<Command> {
    let data = rest.strip_prefix(b";")?;
    let warn = |message: std::fmt::Arguments<'_>| log.warn("osc_program_status", message);
    if data.len() > MAX_BODY_BYTES {
        let len = data.len();
        warn(format_args!("OSC 7501 sequence too long len={len}"));
        return None;
    }
    if data == b"?" {
        return Some(Command::ProgramStatus(ProgramStatus::Query(terminator)));
    }
    let state = validate(data)
        .map_err(|err| warn(format_args!("invalid OSC 7501 report err=error.{err:?}")))
        .ok()?;
    Some(Command::ProgramStatus(ProgramStatus::Report(
        ProgramStatusReport {
            state,
            data: data.to_vec(),
        },
    )))
}

/// Why a report is dropped. The names are upstream's, and log messages show them.
#[derive(Debug)]
#[expect(clippy::enum_variant_names)]
enum Invalid {
    InvalidState,
    InvalidId,
    InvalidText,
    TooLong,
}

/// Check a report body against the specification and return its state.
fn validate(data: &[u8]) -> Result<ProgramState, Invalid> {
    for pair in data.split(|&b| b == b':') {
        if let Some(eq) = pair.iter().position(|&b| b == b'=')
            && trim(&pair[..eq]).len() > MAX_KEY_BYTES
        {
            return Err(Invalid::TooLong);
        }
    }

    // Every value is checked, even one that a later pair replaces, and without
    // filtering by allowed bytes. Filtering would skip an id with a bad byte,
    // so the report would look like it had no id.
    Values::new(data, "id").try_for_each(validate_id)?;
    for (key, max) in [
        ("app", MAX_APP_BYTES),
        ("title", MAX_TITLE_ENCODED_BYTES),
        ("msg", MAX_MSG_ENCODED_BYTES),
    ] {
        if Values::new(data, key).any(|v| v.len() > max) {
            return Err(Invalid::TooLong);
        }
    }

    if let Some(v) = last_value("title", data)
        && decode_text(v)?.len() > MAX_TITLE_BYTES
    {
        return Err(Invalid::TooLong);
    }
    if let Some(v) = last_value("msg", data) {
        decode_text(v)?;
    }

    last_value("state", data)
        .and_then(ProgramState::parse)
        .ok_or(Invalid::InvalidState)
}

/// The last value of `key`, skipping values with bytes outside the value
/// alphabet.
fn last_value<'a>(key: &'static str, data: &'a [u8]) -> Option<&'a [u8]> {
    Values::with_allowed(data, key, |b| {
        is_name_byte(b) || matches!(b, b',' | b'/' | b'=')
    })
    .last()
}

fn is_name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'+' | b'-')
}

fn is_name(s: &[u8]) -> bool {
    !s.is_empty() && s.iter().all(|&b| is_name_byte(b))
}

/// An id is names joined by single slashes, within the limits.
fn validate_id(value: &[u8]) -> Result<(), Invalid> {
    if value.len() > MAX_ID_BYTES {
        return Err(Invalid::TooLong);
    }
    for (depth, segment) in value.split(|&b| b == b'/').enumerate() {
        if depth >= MAX_ID_DEPTH || segment.len() > MAX_ID_SEGMENT_BYTES {
            return Err(Invalid::TooLong);
        }
        if !is_name(segment) {
            return Err(Invalid::InvalidId);
        }
    }
    Ok(())
}

/// Decode a base64 title or msg and check that the text is safe to show.
/// Padding is optional.
fn decode_text(encoded: &[u8]) -> Result<String, Invalid> {
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD};
    let decoded = if encoded.ends_with(b"=") {
        STANDARD.decode(encoded)
    } else {
        STANDARD_NO_PAD.decode(encoded)
    }
    .map_err(|_| Invalid::InvalidText)?;
    if decoded.len() > MAX_MSG_BYTES {
        return Err(Invalid::TooLong);
    }
    String::from_utf8(decoded)
        .ok()
        .filter(|text| super::is_safe_utf8(text))
        .ok_or(Invalid::InvalidText)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc;

    fn run_with(p: &mut osc::Parser, body: &str, term: u8) -> Option<ProgramStatus> {
        p.reset();
        p.next_slice(body.as_bytes());
        match p.end(Some(term)) {
            Some(Command::ProgramStatus(s)) => Some(s),
            None => None,
            other => panic!("expected ProgramStatus, got {other:?}"),
        }
    }

    fn run(body: &str) -> Option<ProgramStatus> {
        run_with(&mut osc::Parser::with_allocator(), body, 0x1b)
    }

    fn report(body: &str) -> ProgramStatusReport {
        match run(body) {
            Some(ProgramStatus::Report(r)) => r,
            other => panic!("expected a report for {body:?}, got {other:?}"),
        }
    }

    // Zig: "OSC 7501: query".
    #[test]
    fn query() {
        let mut p = osc::Parser::with_allocator();
        assert_eq!(
            run_with(&mut p, "7501;?", 0x1b),
            Some(ProgramStatus::Query(Terminator::St))
        );
        assert_eq!(
            run_with(&mut p, "7501;?", 0x07),
            Some(ProgramStatus::Query(Terminator::Bel))
        );
    }

    // Zig: "OSC 7501: query reply lists every state and kind".
    #[test]
    fn query_reply_lists_every_state_and_kind() {
        use ProgramState as S;
        use ProgramStatusKind as K;
        let states = [S::Idle, S::Working, S::Done, S::Blocked, S::Error].map(S::as_str);
        let kinds = [K::Permission, K::Question, K::Auth].map(K::as_str);
        assert_eq!(
            QUERY_REPLY,
            format!("?:states={}:kinds={}", states.join(","), kinds.join(","))
        );
    }

    // Zig: "OSC 7501: minimal report".
    #[test]
    fn minimal_report() {
        let r = report("7501;state=idle");
        assert_eq!(r.state, ProgramState::Idle);
        assert_eq!(r.kind(), None);
        assert_eq!(r.progress(), None);
        assert_eq!(r.id(), None);
        assert_eq!(r.app(), None);
        assert_eq!(r.title(), None);
        assert_eq!(r.msg(), None);
    }

    // Zig: "OSC 7501: all keys".
    #[test]
    fn all_keys() {
        let r = report(
            "7501;state=blocked:kind=permission:progress=42:id=tf/plan:app=terraform\
             :title=UGxhbg==:msg=QXBwbHkgMyB0byBhZGQsIDEgdG8gY2hhbmdlLCAwIHRvIGRlc3Ryb3k/",
        );
        assert_eq!(r.state, ProgramState::Blocked);
        assert_eq!(r.kind(), Some(ProgramStatusKind::Permission));
        assert_eq!(r.progress(), Some(42));
        assert_eq!(r.id(), Some("tf/plan"));
        assert_eq!(r.app(), Some("terraform"));
        assert_eq!(r.title().as_deref(), Some("Plan"));
        assert_eq!(
            r.msg().as_deref(),
            Some("Apply 3 to add, 1 to change, 0 to destroy?")
        );
    }

    // Zig: "OSC 7501: base64 padding is optional".
    #[test]
    fn base64_padding_is_optional() {
        let r = report("7501;state=done:msg=UGxhbg");
        assert_eq!(r.msg().as_deref(), Some("Plan"));
    }

    // Zig: "OSC 7501: whitespace around keys and values".
    #[test]
    fn whitespace_around_keys_and_values() {
        let r = report("7501; state = working :\tapp=cargo\t");
        assert_eq!(r.state, ProgramState::Working);
        assert_eq!(r.app(), Some("cargo"));
    }

    // Zig: "OSC 7501: last value wins".
    #[test]
    fn last_value_wins() {
        let r = report("7501;state=idle:app=a:state=done:app=b");
        assert_eq!(r.state, ProgramState::Done);
        assert_eq!(r.app(), Some("b"));
    }

    // Zig: "OSC 7501: malformed pairs and unknown keys are skipped".
    #[test]
    fn malformed_pairs_and_unknown_keys_are_skipped() {
        let r = report("7501;garbage:=x:Bad=1:app=b@d:future=yes:state=working:app=ok:::");
        assert_eq!(r.state, ProgramState::Working);
        assert_eq!(r.app(), Some("ok"));
    }

    // Zig: "OSC 7501: kind and progress only apply to some states".
    #[test]
    fn kind_and_progress_only_apply_to_some_states() {
        let r = report("7501;state=working:kind=auth:progress=10");
        assert_eq!((r.kind(), r.progress()), (None, Some(10)));
        let r = report("7501;state=done:kind=auth:progress=10");
        assert_eq!((r.kind(), r.progress()), (None, None));
        assert_eq!(report("7501;state=blocked:kind=dance").kind(), None);
    }

    // Zig: "OSC 7501: out of range progress is absent".
    #[test]
    fn out_of_range_progress_is_absent() {
        for (value, expected) in [
            ("0", Some(0)),
            ("100", Some(100)),
            ("101", None),
            ("256", None),
            ("99999999999999999999", None),
            ("-1", None),
            ("+1", None),
            ("4.5", None),
            ("1_0", None),
            ("007", Some(7)),
            ("", None),
        ] {
            let r = report(&format!("7501;state=working:progress={value}"));
            assert_eq!(r.progress(), expected, "{value:?}");
        }
    }

    // Zig: "OSC 7501: invalid app is ignored".
    #[test]
    fn invalid_app_is_ignored() {
        assert_eq!(report("7501;state=idle:app=a/b").app(), None);
    }

    // Zig: "OSC 7501: ids".
    #[test]
    fn ids() {
        let max_segment = "a".repeat(MAX_ID_SEGMENT_BYTES);
        for id in [
            "a",
            "build/test",
            "A-Z_0.9+",
            &max_segment,
            "a/b/c/d/e/f/g/h",
        ] {
            assert_eq!(report(&format!("7501;state=clear:id={id}")).id(), Some(id));
        }

        // An invalid id discards the report so that it can never fall back to
        // the root record.
        let too_long_segment = format!("{max_segment}a");
        let too_long = format!("{}a", format!("{}/", "a".repeat(31)).repeat(4));
        for id in [
            "",
            "/",
            "a/",
            "/a",
            "a//b",
            "a,b",
            "a=b",
            "a@b",
            "a b",
            "a%20b",
            &too_long_segment,
            "a/b/c/d/e/f/g/h/i",
            &too_long,
        ] {
            let body = format!("7501;state=clear:id={id}");
            let mut p = osc::Parser::with_allocator();
            assert_eq!(run_with(&mut p, &body, 0x1b), None, "{id:?}");
            assert_eq!(run_with(&mut p, &body, 0x07), None, "{id:?}");
            // An invalid id is never replaced by a later valid one.
            assert_eq!(run(&format!("{body}:id=a")), None, "{id:?}");
        }
    }

    // Zig: "OSC 7501: limits apply to values with disallowed bytes".
    #[test]
    fn limits_apply_to_values_with_disallowed_bytes() {
        let long = "a".repeat(MAX_APP_BYTES);
        assert_eq!(run(&format!("7501;state=idle:app=@{long}")), None);
    }

    // Zig: "OSC 7501: text must decode to safe UTF-8".
    #[test]
    fn text_must_decode_to_safe_utf8() {
        for body in [
            "7501;state=done:msg=a",
            "7501;state=done:msg=QQ=",
            "7501;state=done:title=a",
            // A newline, a C1 control character, then invalid UTF-8.
            "7501;state=done:msg=YQpi",
            "7501;state=done:msg=wps=",
            "7501;state=done:msg=/w==",
        ] {
            assert_eq!(run(body), None, "{body:?}");
        }
        let r = report("7501;state=done:msg=5a6J5YWo");
        assert_eq!(r.msg().as_deref(), Some("安全"));
    }

    // Zig: "OSC 7501: empty text is absent".
    #[test]
    fn empty_text_is_absent() {
        let r = report("7501;state=done:msg=:title=");
        assert_eq!((r.msg(), r.title()), (None, None));
    }

    // Zig: "OSC 7501: discarded reports".
    #[test]
    fn discarded_reports() {
        let title = "QUFB".repeat(MAX_TITLE_ENCODED_BYTES / 4);
        let main = "QUFB".repeat(MAX_MSG_BYTES / 3);
        let fill = MAX_SEQUENCE_BYTES - "\x1b]7501;state=idle:".len() - "\x1b\\".len();
        let a = |n: usize| "a".repeat(n);
        let cases: Vec<(String, bool)> = vec![
            ("7501;".into(), false),
            ("7501;app=cargo".into(), false),
            ("7501;state=sleeping".into(), false),
            ("7501;state=".into(), false),
            ("7501;state=IDLE".into(), false),
            (format!("7501;state=idle:{}=1", a(MAX_KEY_BYTES)), true),
            (format!("7501;state=idle:{}=1", a(MAX_KEY_BYTES + 1)), false),
            (
                format!("7501;state=idle:app={}", a(MAX_APP_BYTES + 1)),
                false,
            ),
            (
                format!("7501;state=idle:app={}:app=ok", a(MAX_APP_BYTES + 1)),
                false,
            ),
            (format!("7501;state=idle:title={title}"), true),
            (format!("7501;state=idle:title={title}QUFB"), false),
            (format!("7501;state=idle:msg={main}QUE"), true),
            (format!("7501;state=idle:msg={main}QUFB"), false),
            (format!("7501;state=idle:{}", "x".repeat(fill)), true),
            (format!("7501;state=idle:{}", "x".repeat(fill + 1)), false),
            ("75;state=idle".into(), false),
            ("750;state=idle".into(), false),
            ("75010;state=idle".into(), false),
            ("7501".into(), false),
        ];
        for (body, valid) in cases {
            assert_eq!(run(&body).is_some(), valid, "{body:?}");
        }
    }

    // Zig: "OSC 7501: no allocator".
    #[test]
    fn no_allocator() {
        let mut p = osc::Parser::new();
        match run_with(&mut p, "7501;state=working:app=cargo", 0x1b) {
            Some(ProgramStatus::Report(r)) => {
                assert_eq!(r.state, ProgramState::Working);
                assert_eq!(r.app(), Some("cargo"));
            }
            other => panic!("expected a report, got {other:?}"),
        }
    }

    // Not in Zig: the limits count the bytes that were sent, so invalid UTF-8
    // in a pair that is skipped must not push the report over them.
    #[test]
    fn invalid_utf8_counts_as_sent() {
        let mut p = osc::Parser::with_allocator();
        p.next_slice(b"7501;state=idle:app=ok:");
        p.next_slice(&[0xff; 3000]);
        assert!(matches!(
            p.end(Some(0x1b)),
            Some(Command::ProgramStatus(ProgramStatus::Report(r))) if r.app() == Some("ok")
        ));
    }
}
