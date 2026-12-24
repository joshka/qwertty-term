//! Kitty clipboard protocol (OSC 5522) requests, and the reply when the
//! embedder provides no clipboard.
//!
//! Port of `kitty/clipboard_command.zig`, and of the parts of
//! `stream_terminal.zig` `kittyClipboard` that run without the `clipboard_read`
//! and `clipboard_write` effects. Serving reads and writes, and password
//! grants, are not ported.

use base64::Engine as _;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

use crate::osc::{ClipboardOperation, ClipboardStatus, KittyClipboardProtocol};

/// The most bytes kept from an id. Kitty's limit.
pub const MAX_ID_LEN: usize = 512;
/// The most bytes in a decoded password. A longer one is treated as absent.
pub const MAX_PASSWORD_LEN: usize = 128;
/// The most bytes in a decoded MIME type. A longer one is invalid.
pub const MAX_MIME_LEN: usize = 256;
/// The most bytes in a decoded name. A longer one is invalid.
pub const MAX_NAME_LEN: usize = 256;

/// The decoded metadata of one OSC 5522 sequence. Empty strings mean absent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    pub op: ClipboardOperation,
    /// True for the primary selection, false for the clipboard.
    pub primary: bool,
    /// The id without the characters the protocol disallows.
    pub id: String,
    pub mime: String,
    pub pw: String,
    /// The name of the requesting program, for permission prompts.
    pub name: String,
}

/// Why a packet's metadata can't be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetadataError {
    /// Malformed, or without a known `type`. The packet is ignored.
    Ignored,
    /// A value isn't base64 or UTF-8, or is too long. This ends a write in
    /// progress if the packet is part of one.
    InvalidValue(ClipboardOperation),
}

impl Metadata {
    /// Parse the metadata section of a sequence.
    pub fn parse(raw: &str) -> Result<Metadata, MetadataError> {
        let (mut op, mut loc, mut id) = ("", "", "");
        let (mut mime, mut pw, mut name) = ("", "", "");
        // One malformed record discards the packet, and the last of any
        // duplicate keys wins.
        for record in raw.split(':') {
            let (key, value) = record.split_once('=').ok_or(MetadataError::Ignored)?;
            match key {
                "type" => op = value,
                "loc" => loc = value,
                "id" => id = value,
                "mime" => mime = value,
                "pw" => pw = value,
                "name" => name = value,
                _ => {}
            }
        }

        let op = ClipboardOperation::init(op).ok_or(MetadataError::Ignored)?;
        let invalid = |_| MetadataError::InvalidValue(op);
        Ok(Metadata {
            op,
            primary: loc == "primary",
            id: id
                .chars()
                .filter(|c| c.is_ascii_alphanumeric() || "-_+.".contains(*c))
                .take(MAX_ID_LEN)
                .collect(),
            mime: decode_value(mime, MAX_MIME_LEN).map_err(invalid)?,
            pw: match decode_value(pw, MAX_PASSWORD_LEN) {
                Err(ValueError::TooLong) => String::new(),
                result => result.map_err(invalid)?,
            },
            name: decode_value(name, MAX_NAME_LEN).map_err(invalid)?,
        })
    }
}

enum ValueError {
    TooLong,
    Encoding,
}

fn decode_value(value: &str, max_len: usize) -> Result<String, ValueError> {
    if value.len() > max_len.div_ceil(3) * 4 {
        return Err(ValueError::TooLong);
    }
    let decoded = decode_text(value).ok_or(ValueError::Encoding)?;
    if decoded.len() > max_len {
        return Err(ValueError::TooLong);
    }
    Ok(decoded)
}

/// Decode base64 that must be padded and hold UTF-8. Port of
/// `simd/base64.zig` `decodeStrict`, which ignores non-zero trailing bits.
fn decode_text(value: &str) -> Option<String> {
    const STRICT: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(DecodePaddingMode::RequireCanonical)
            .with_decode_allow_trailing_bits(true),
    );
    String::from_utf8(STRICT.decode(value).ok()?).ok()
}

/// The reply to a request when the embedder provides no clipboard: a read is
/// denied and a write is unsupported. `None` means nothing is sent.
pub fn refuse(osc: &KittyClipboardProtocol) -> Option<String> {
    let meta = Metadata::parse(&osc.metadata).ok()?;
    let (op, status) = match meta.op {
        // A read whose payload can't be decoded is ignored.
        ClipboardOperation::Read => {
            decode_text(osc.payload.as_deref().unwrap_or(""))?;
            ("read", ClipboardStatus::Eperm)
        }
        ClipboardOperation::Write => ("write", ClipboardStatus::Enosys),
        // These belong to a write, which was already refused.
        ClipboardOperation::Wdata | ClipboardOperation::Walias => return None,
    };

    let id = match meta.id.as_str() {
        "" => String::new(),
        id => format!(":id={id}"),
    };
    Some(format!(
        "\x1b]5522;type={op}:status={}{id}{}",
        status.as_str(),
        osc.terminator.as_str()
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc::Terminator;
    use ClipboardOperation::{Read, Wdata, Write};

    fn parse(raw: &str) -> Metadata {
        Metadata::parse(raw).unwrap_or_else(|e| panic!("{raw:?}: {e:?}"))
    }

    fn encode(value: &str) -> String {
        base64::engine::general_purpose::STANDARD.encode(value)
    }

    // Zig: "metadata: empty is dropped", "metadata: record without = is
    // dropped", "metadata: missing or unknown type is dropped".
    #[test]
    fn malformed_metadata_is_ignored() {
        for raw in [
            "",
            "type=read:bare",
            "bare:type=read",
            "loc=primary",
            "type=bobr",
            "type=",
        ] {
            assert_eq!(Metadata::parse(raw), Err(MetadataError::Ignored), "{raw:?}");
        }
    }

    // Zig: "metadata: duplicate keys keep the last occurrence".
    #[test]
    fn last_duplicate_key_wins() {
        assert_eq!(parse("type=bobr:type=read").op, Read);
        assert_eq!(
            Metadata::parse("type=read:type=bobr"),
            Err(MetadataError::Ignored)
        );
    }

    // Zig: "metadata: basic read", "metadata: unknown keys ignored",
    // "metadata: loc".
    #[test]
    fn operation_and_location() {
        let meta = parse("type=read");
        assert_eq!((meta.op, meta.primary, meta.id.as_str()), (Read, false, ""));
        assert_eq!(parse("type=read:bobr=kurwa").op, Read);
        assert!(parse("type=read:loc=primary").primary);
        assert!(!parse("type=read:loc=bobr").primary);
    }

    // Zig: "metadata: id sanitized", "metadata: id truncated to max".
    #[test]
    fn id_is_sanitized_and_truncated() {
        assert_eq!(parse("type=read:id=abc-123_x.Y+z").id, "abc-123_x.Y+z");
        assert_eq!(parse("type=read:id=*4 2*").id, "42");
        let long = "a".repeat(MAX_ID_LEN + 100);
        assert_eq!(parse(&format!("type=read:id={long}")).id.len(), MAX_ID_LEN);
    }

    // Zig: "metadata: mime decoded", "metadata: pw and name", "metadata: empty
    // name".
    #[test]
    fn values_are_decoded() {
        assert_eq!(parse("type=wdata:mime=dGV4dC9wbGFpbg==").mime, "text/plain");
        let meta = parse("type=read:pw=c2VjcmV0:name=YXBw");
        assert_eq!((meta.pw.as_str(), meta.name.as_str()), ("secret", "app"));
        assert_eq!(parse("type=read:pw=c2VjcmV0:name=").name, "");
    }

    // Zig: "metadata: invalid mime base64 reported", "metadata: invalid mime
    // utf8 reported".
    #[test]
    fn invalid_values_are_reported() {
        for mime in [
            "!!!",
            "dGV4dC9wbGFpbg",
            "dGV4dC9wbGFpbg=!",
            "dGV4dC9w\nbGFpbg==",
            "//4=",
        ] {
            assert_eq!(
                Metadata::parse(&format!("type=wdata:mime={mime}")),
                Err(MetadataError::InvalidValue(Wdata)),
                "{mime:?}"
            );
        }
    }

    // Zig: "metadata: over-long name reported". Zig has no test for the
    // password, which is dropped instead.
    #[test]
    fn over_long_values() {
        let name = encode(&"n".repeat(MAX_NAME_LEN + 1));
        assert_eq!(
            Metadata::parse(&format!("type=read:name={name}")),
            Err(MetadataError::InvalidValue(Read))
        );
        for len in [MAX_PASSWORD_LEN + 1, MAX_PASSWORD_LEN + 100] {
            let pw = encode(&"p".repeat(len));
            assert_eq!(parse(&format!("type=read:pw={pw}")).pw, "");
        }
        let pw = "p".repeat(MAX_PASSWORD_LEN);
        assert_eq!(parse(&format!("type=read:pw={}", encode(&pw))).pw, pw);
    }

    fn refuse_with(metadata: &str, payload: Option<&str>) -> Option<String> {
        refuse(&KittyClipboardProtocol {
            metadata: metadata.to_string(),
            payload: payload.map(str::to_string),
            terminator: Terminator::St,
        })
    }

    // Zig: "response: id echo and terminator".
    #[test]
    fn refusal_echoes_id_and_terminator() {
        let reply = refuse(&KittyClipboardProtocol {
            metadata: "type=write:id=4*2".to_string(),
            payload: None,
            terminator: Terminator::Bel,
        });
        assert_eq!(
            reply.as_deref(),
            Some("\x1b]5522;type=write:status=ENOSYS:id=42\x07")
        );
        assert_eq!(parse("type=write").op, Write);
    }

    #[test]
    fn reads_are_denied_only_if_their_payload_decodes() {
        let denied = Some("\x1b]5522;type=read:status=EPERM\x1b\\".to_string());
        assert_eq!(refuse_with("type=read", None), denied);
        assert_eq!(refuse_with("type=read", Some("Lg==")), denied);
        // Zig: "payload: invalid base64", "payload: decoded text must be valid
        // utf8".
        for payload in ["!!!", "dGV4dC9wbGFpbg", "dGV4dC9w\nbGFpbg==", "/w=="] {
            assert_eq!(refuse_with("type=read", Some(payload)), None, "{payload:?}");
        }
    }

    #[test]
    fn write_data_and_invalid_metadata_get_no_reply() {
        assert_eq!(refuse_with("type=wdata", None), None);
        assert_eq!(refuse_with("type=walias", None), None);
        assert_eq!(refuse_with("type=read:mime=!!!", None), None);
        assert_eq!(refuse_with("bare", None), None);
    }
}
