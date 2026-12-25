//! OSC 3008: hierarchical context signalling (UAPI spec). Port of
//! `osc/parsers/hierarchical_context.zig`.

use crate::log::{Level, Log};
use crate::osc::Command;
use crate::osc::support::read_semicolon_bytes;
use crate::parse_int::parse_unsigned;

/// The scope of log messages from here.
const SCOPE: &str = "osc_hierarchical_context";

const MAX_CONTEXT_ID_LEN: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextAction {
    Start,
    End,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextType {
    Boot,
    Container,
    Vm,
    Elevate,
    Chpriv,
    Subcontext,
    Remote,
    Shell,
    Command,
    App,
    Service,
    Session,
}

impl ContextType {
    pub fn parse(value: &str) -> Option<ContextType> {
        Some(match value {
            "boot" => ContextType::Boot,
            "container" => ContextType::Container,
            "vm" => ContextType::Vm,
            "elevate" => ContextType::Elevate,
            "chpriv" => ContextType::Chpriv,
            "subcontext" => ContextType::Subcontext,
            "remote" => ContextType::Remote,
            "shell" => ContextType::Shell,
            "command" => ContextType::Command,
            "app" => ContextType::App,
            "service" => ContextType::Service,
            "session" => ContextType::Session,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    Success,
    Failure,
    Crash,
    Interrupt,
}

impl ExitStatus {
    pub fn parse(value: &str) -> Option<ExitStatus> {
        Some(match value {
            "success" => ExitStatus::Success,
            "failure" => ExitStatus::Failure,
            "crash" => ExitStatus::Crash,
            "interrupt" => ExitStatus::Interrupt,
            _ => return None,
        })
    }
}

/// An OSC 3008 hierarchical context command. Port of `hierarchical_context.zig`
/// `Command`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HierarchicalContext {
    pub action: ContextAction,
    pub id: String,
    /// The raw fields after the id. They need not be UTF-8.
    pub metadata: Vec<u8>,
}

/// A string field whose value may contain `\x3b` (`;`) and `\x5c` (`\`)
/// escapes. Port of `hierarchical_context.zig` `UnescapedString`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UnescapedString<'a> {
    /// The value as sent, still escaped.
    pub raw: &'a [u8],
}

impl<'a> UnescapedString<'a> {
    /// The unescaped bytes. Other escapes are kept as sent.
    pub fn bytes(self) -> impl Iterator<Item = u8> + 'a {
        let mut rest = self.raw;
        std::iter::from_fn(move || {
            for (escape, byte) in [(br"\x3b", b';'), (br"\x5c", b'\\')] {
                if let Some(after) = rest.strip_prefix(escape) {
                    rest = after;
                    return Some(byte);
                }
            }
            let (first, after) = rest.split_first()?;
            rest = after;
            Some(*first)
        })
    }
}

impl std::fmt::Display for UnescapedString<'_> {
    /// Writes the unescaped value, with invalid UTF-8 replaced.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let bytes: Vec<u8> = self.bytes().collect();
        f.write_str(&String::from_utf8_lossy(&bytes))
    }
}

impl PartialEq<str> for UnescapedString<'_> {
    fn eq(&self, other: &str) -> bool {
        self.bytes().eq(other.bytes())
    }
}

impl PartialEq<&str> for UnescapedString<'_> {
    fn eq(&self, other: &&str) -> bool {
        self == *other
    }
}

impl HierarchicalContext {
    /// A field that is only valid as text.
    fn text(&self, key: &str) -> Option<&str> {
        std::str::from_utf8(read_semicolon_bytes(&self.metadata, key)?).ok()
    }

    fn string(&self, key: &str) -> Option<UnescapedString<'_>> {
        read_semicolon_bytes(&self.metadata, key)
            .filter(|v| !v.is_empty())
            .map(|raw| UnescapedString { raw })
    }

    pub fn r#type(&self) -> Option<ContextType> {
        self.text("type").and_then(ContextType::parse)
    }
    pub fn user(&self) -> Option<UnescapedString<'_>> {
        self.string("user")
    }
    pub fn hostname(&self) -> Option<UnescapedString<'_>> {
        self.string("hostname")
    }
    pub fn machineid(&self) -> Option<UnescapedString<'_>> {
        self.string("machineid")
    }
    pub fn bootid(&self) -> Option<UnescapedString<'_>> {
        self.string("bootid")
    }
    pub fn pid(&self) -> Option<u64> {
        self.text("pid").and_then(parse_unsigned)
    }
    pub fn pidfdid(&self) -> Option<u64> {
        self.text("pidfdid").and_then(parse_unsigned)
    }
    pub fn comm(&self) -> Option<UnescapedString<'_>> {
        self.string("comm")
    }
    pub fn cwd(&self) -> Option<UnescapedString<'_>> {
        self.string("cwd")
    }
    pub fn cmdline(&self) -> Option<UnescapedString<'_>> {
        self.string("cmdline")
    }
    pub fn vm(&self) -> Option<UnescapedString<'_>> {
        self.string("vm")
    }
    pub fn targetuser(&self) -> Option<UnescapedString<'_>> {
        self.string("targetuser")
    }
    pub fn targethost(&self) -> Option<UnescapedString<'_>> {
        self.string("targethost")
    }
    pub fn sessionid(&self) -> Option<UnescapedString<'_>> {
        self.string("sessionid")
    }
    pub fn container(&self) -> Option<UnescapedString<'_>> {
        self.string("container")
    }
    pub fn exit(&self) -> Option<ExitStatus> {
        self.text("exit").and_then(ExitStatus::parse)
    }
    pub fn status(&self) -> Option<u64> {
        self.text("status").and_then(parse_unsigned)
    }
    pub fn signal(&self) -> Option<UnescapedString<'_>> {
        self.string("signal")
    }
}

/// Parse OSC 3008. Port of `hierarchical_context.zig` `parse`.
pub fn parse(rest: &[u8], log: &Log) -> Option<Command> {
    let data = rest.strip_prefix(b";")?;
    if data.is_empty() {
        return None;
    }

    let (action, prefix_len) = if let Some(r) = data.strip_prefix(b"start=") {
        (ContextAction::Start, data.len() - r.len())
    } else {
        let Some(r) = data.strip_prefix(b"end=") else {
            log.write(Level::Warning, SCOPE, |m| {
                m.text(format_args!(
                    "OSC 3008: expected 'start=' or 'end=' prefix, got: "
                ));
                m.bytes(&data[..data.len().min(10)]);
            });
            return None;
        };
        (ContextAction::End, data.len() - r.len())
    };

    let after_prefix = &data[prefix_len..];
    if after_prefix.is_empty() {
        log.warn(SCOPE, format_args!("OSC 3008: missing context ID"));
        return None;
    }

    let id_end = after_prefix
        .iter()
        .position(|&b| b == b';')
        .unwrap_or(after_prefix.len());
    let id = &after_prefix[..id_end];

    if id.is_empty() || id.len() > MAX_CONTEXT_ID_LEN {
        let len = id.len();
        log.warn(
            SCOPE,
            format_args!("OSC 3008: context ID length {len} out of range (1-{MAX_CONTEXT_ID_LEN})"),
        );
        return None;
    }
    if let Some(c) = id.iter().find(|c| !(0x20..=0x7e).contains(*c)) {
        log.warn(
            SCOPE,
            format_args!("OSC 3008: invalid character 0x{c:02x} in context ID"),
        );
        return None;
    }

    let metadata = if id_end < after_prefix.len() {
        &after_prefix[id_end + 1..]
    } else {
        b""
    };

    Some(Command::HierarchicalContext(HierarchicalContext {
        action,
        id: String::from_utf8(id.to_vec()).ok()?,
        metadata: metadata.to_vec(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc;

    fn run(body: &str) -> Option<Command> {
        let mut p = osc::Parser::new();
        for c in body.bytes() {
            p.next(c);
        }
        p.end(None)
    }

    fn signal(body: &str) -> HierarchicalContext {
        match run(body) {
            Some(Command::HierarchicalContext(s)) => s,
            other => panic!("expected HierarchicalContext, got {other:?}"),
        }
    }

    // Zig: "OSC 3008: basic start command".
    #[test]
    fn basic_start_command() {
        let s = signal("3008;start=abc123");
        assert_eq!(s.action, ContextAction::Start);
        assert_eq!(s.id, "abc123");
        assert_eq!(s.metadata, b"");
    }

    // Zig: "OSC 3008: basic end command".
    #[test]
    fn basic_end_command() {
        let s = signal("3008;end=abc123");
        assert_eq!(s.action, ContextAction::End);
        assert_eq!(s.id, "abc123");
        assert_eq!(s.metadata, b"");
    }

    // Zig: "OSC 3008: start with metadata fields".
    #[test]
    fn start_with_metadata_fields() {
        let s = signal(
            "3008;start=bed86fab93af4328bbed0a1224af6d40;type=container;user=lennart;hostname=zeta",
        );
        assert_eq!(s.action, ContextAction::Start);
        assert_eq!(s.id, "bed86fab93af4328bbed0a1224af6d40");
        assert_eq!(s.r#type(), Some(ContextType::Container));
        assert_eq!(s.user().unwrap(), "lennart");
        assert_eq!(s.hostname().unwrap(), "zeta");
    }

    // Zig: "OSC 3008: start with all common fields".
    #[test]
    fn start_with_all_common_fields() {
        let s = signal(
            "3008;start=myctx;type=shell;user=root;hostname=myhost;machineid=3deb5353d3ba43d08201c136a47ead7b;bootid=d4a3d0fdf2e24fdea6d971ce73f4fbf2;pid=1062862;pidfdid=1063162;comm=bash",
        );
        assert_eq!(s.r#type(), Some(ContextType::Shell));
        assert_eq!(s.user().unwrap(), "root");
        assert_eq!(s.hostname().unwrap(), "myhost");
        assert_eq!(s.machineid().unwrap(), "3deb5353d3ba43d08201c136a47ead7b");
        assert_eq!(s.bootid().unwrap(), "d4a3d0fdf2e24fdea6d971ce73f4fbf2");
        assert_eq!(s.pid(), Some(1062862));
        assert_eq!(s.pidfdid(), Some(1063162));
        assert_eq!(s.comm().unwrap(), "bash");
    }

    // Zig: "OSC 3008: end with exit metadata".
    #[test]
    fn end_with_exit_metadata() {
        let s = signal("3008;end=myctx;exit=success;status=0");
        assert_eq!(s.action, ContextAction::End);
        assert_eq!(s.id, "myctx");
        assert_eq!(s.exit(), Some(ExitStatus::Success));
        assert_eq!(s.status(), Some(0));
    }

    // Zig: "OSC 3008: end with failure exit".
    #[test]
    fn end_with_failure_exit() {
        let s = signal("3008;end=myctx;exit=failure;status=1;signal=SIGKILL");
        assert_eq!(s.exit(), Some(ExitStatus::Failure));
        assert_eq!(s.status(), Some(1));
        assert_eq!(s.signal().unwrap(), "SIGKILL");
    }

    // Zig: "OSC 3008: unknown fields are ignored".
    #[test]
    fn unknown_fields_are_ignored() {
        let s = signal("3008;start=myctx;type=shell;unknownfield=value;user=root");
        assert_eq!(s.r#type(), Some(ContextType::Shell));
        assert_eq!(s.user().unwrap(), "root");
    }

    // Zig: "OSC 3008: missing field returns null".
    #[test]
    fn missing_field_returns_null() {
        let s = signal("3008;start=myctx;user=lennart");
        assert_eq!(s.r#type(), None);
        assert_eq!(s.hostname(), None);
        assert_eq!(s.pid(), None);
    }

    // Zig: "OSC 3008: invalid prefix".
    #[test]
    fn invalid_prefix() {
        assert_eq!(run("3008;bogus=abc123"), None);
    }

    // Zig: "OSC 3008: empty data".
    #[test]
    fn empty_data() {
        assert_eq!(run("3008;start="), None);
    }

    // Zig: "OSC 3008: max length context ID".
    #[test]
    fn max_length_context_id() {
        let id = "a".repeat(64);
        let s = signal(&format!("3008;start={id}"));
        assert_eq!(s.id, id);
    }

    // Zig: "OSC 3008: over-length context ID".
    #[test]
    fn over_length_context_id() {
        let id = "a".repeat(65);
        assert_eq!(run(&format!("3008;start={id}")), None);
    }

    // Zig: "OSC 3008: context type enum coverage".
    #[test]
    fn context_type_enum_coverage() {
        let cases = [
            ("boot", ContextType::Boot),
            ("container", ContextType::Container),
            ("vm", ContextType::Vm),
            ("elevate", ContextType::Elevate),
            ("chpriv", ContextType::Chpriv),
            ("subcontext", ContextType::Subcontext),
            ("remote", ContextType::Remote),
            ("shell", ContextType::Shell),
            ("command", ContextType::Command),
            ("app", ContextType::App),
            ("service", ContextType::Service),
            ("session", ContextType::Session),
        ];
        for (s, expected) in cases {
            assert_eq!(ContextType::parse(s), Some(expected));
        }
        assert_eq!(ContextType::parse("invalid"), None);
    }

    // Zig: "OSC 3008: exit status enum coverage".
    #[test]
    fn exit_status_enum_coverage() {
        assert_eq!(ExitStatus::parse("success"), Some(ExitStatus::Success));
        assert_eq!(ExitStatus::parse("failure"), Some(ExitStatus::Failure));
        assert_eq!(ExitStatus::parse("crash"), Some(ExitStatus::Crash));
        assert_eq!(ExitStatus::parse("interrupt"), Some(ExitStatus::Interrupt));
        assert_eq!(ExitStatus::parse("invalid"), None);
    }

    // Zig: "OSC 3008: spec example - container start".
    #[test]
    fn spec_example_container_start() {
        let s = signal(
            "3008;start=bed86fab93af4328bbed0a1224af6d40;type=container;user=lennart;hostname=zeta;machineid=3deb5353d3ba43d08201c136a47ead7b;bootid=d4a3d0fdf2e24fdea6d971ce73f4fbf2;pid=1062862;pidfdid=1063162;comm=systemd-nspawn;container=foobar",
        );
        assert_eq!(s.action, ContextAction::Start);
        assert_eq!(s.id, "bed86fab93af4328bbed0a1224af6d40");
        assert_eq!(s.r#type(), Some(ContextType::Container));
        assert_eq!(s.user().unwrap(), "lennart");
        assert_eq!(s.hostname().unwrap(), "zeta");
        assert_eq!(s.comm().unwrap(), "systemd-nspawn");
        assert_eq!(s.container().unwrap(), "foobar");
        assert_eq!(s.pid(), Some(1062862));
    }

    // Zig: "OSC 3008: spec example - context end".
    #[test]
    fn spec_example_context_end() {
        let s = signal("3008;end=bed86fab93af4328bbed0a1224af6d40");
        assert_eq!(s.action, ContextAction::End);
        assert_eq!(s.id, "bed86fab93af4328bbed0a1224af6d40");
    }

    // Zig: "OSC 3008: cwd and cmdline fields".
    #[test]
    fn cwd_and_cmdline_fields() {
        let s = signal("3008;start=myctx;type=command;cwd=/home/user;cmdline=ls -la");
        assert_eq!(s.cwd().unwrap(), "/home/user");
        assert_eq!(s.cmdline().unwrap(), "ls -la");
    }

    // Zig: "OSC 3008: start command with no fields".
    #[test]
    fn start_command_with_no_fields() {
        let s = signal("3008;start=simpleid");
        assert_eq!(s.action, ContextAction::Start);
        assert_eq!(s.id, "simpleid");
        assert_eq!(s.r#type(), None);
        assert_eq!(s.user(), None);
        assert_eq!(s.exit(), None);
    }

    // Zig: "OSC 3008: numeric fields reject non-digits".
    #[test]
    fn numeric_fields_reject_non_digits() {
        let s = signal("3008;start=myctx;pid=4_2;pidfdid=+42;status=-1");
        assert_eq!(s.pid(), None);
        assert_eq!(s.pidfdid(), None);
        assert_eq!(s.status(), None);
    }

    // Zig: "OSC 3008: string unescaping".
    #[test]
    fn string_unescaping() {
        let s = signal(r"3008;start=myctx;cmdline=echo \x3b \x5c;cwd=\x5csystem07\x5cC$\x5c");
        assert_eq!(s.cmdline().unwrap(), r"echo ; \");
        assert_eq!(s.cwd().unwrap(), r"\system07\C$\");
    }

    // Not in Zig.
    #[test]
    fn values_keep_their_bytes() {
        let mut p = osc::Parser::new();
        p.next_slice(b"3008;start=x;cwd=\xff\\x3b;type=\xff;user=a");
        let Some(Command::HierarchicalContext(s)) = p.end(None) else {
            panic!("expected HierarchicalContext");
        };
        assert_eq!(s.metadata, b"cwd=\xff\\x3b;type=\xff;user=a");
        assert!(s.cwd().unwrap().bytes().eq(*b"\xff;"));
        assert_eq!(s.cwd().unwrap().to_string(), "\u{fffd};");
        assert_eq!(s.r#type(), None);
        assert_eq!(s.user().unwrap(), "a");
    }
}
