//! The Kitty clipboard protocol, OSC 5522.
//!
//! This module parses the metadata of a request (`kitty/clipboard_command.zig`
//! at `vt-1.1.0`). [`write`] collects the data of a write, [`response`] encodes
//! replies, and [`grants`] keeps the passwords that skip a permission prompt.
//! The stream handler in `stream/clipboard.rs` connects them.

pub(crate) mod grants;
pub(crate) mod response;
pub(crate) mod write;

use std::fmt;

use crate::base64_stream::decode_strict;
use crate::clipboard::Location;
use crate::osc::ClipboardOperation;

/// The most bytes kept from an id. Kitty's limit.
pub const MAX_ID_LEN: usize = 512;
/// The most bytes in a decoded password. A longer one is treated as absent.
pub const MAX_PASSWORD_LEN: usize = 128;
/// The most bytes in a decoded MIME type. A longer one is invalid.
pub const MAX_MIME_LEN: usize = 256;
/// The most bytes in a decoded name. A longer one is invalid.
pub const MAX_NAME_LEN: usize = 256;

/// The decoded metadata of one OSC 5522 sequence. Empty strings mean absent.
#[derive(Clone, PartialEq, Eq)]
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

impl fmt::Debug for Metadata {
    /// Shows whether there is a password, which is secret, but not the password.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Metadata")
            .field("op", &self.op)
            .field("primary", &self.primary)
            .field("id", &self.id)
            .field("mime", &self.mime)
            .field("has_password", &!self.pw.is_empty())
            .field("name", &self.name)
            .finish()
    }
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

    /// The password, which only counts if the request also has a name.
    pub(crate) fn usable_password(&self) -> &str {
        if self.name.is_empty() { "" } else { &self.pw }
    }

    pub(crate) fn location(&self) -> Location {
        if self.primary {
            Location::Primary
        } else {
            Location::Standard
        }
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

/// Decode base64 that must be padded and hold UTF-8.
pub(crate) fn decode_text(value: &str) -> Option<String> {
    String::from_utf8(decode_strict(value.as_bytes())?).ok()
}

/// The MIME types in a decoded payload, which are separated by whitespace.
pub(crate) fn mime_types(payload: &str) -> impl Iterator<Item = &str> {
    payload
        .split([' ', '\t', '\n', '\r', '\x0b', '\x0c'])
        .filter(|mime| !mime.is_empty())
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::*;
    use ClipboardOperation::{Read, Wdata};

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

    // Zig: "payload: mime iterator".
    #[test]
    fn mime_types_are_separated_by_whitespace() {
        let types = mime_types(" text/plain  text/html\n\x0btext/uri-list\t");
        assert_eq!(
            types.collect::<Vec<_>>(),
            ["text/plain", "text/html", "text/uri-list"]
        );
        assert_eq!(mime_types(" \n").count(), 0);
    }

    // Zig: "payload: invalid base64", "payload: decoded text must be valid utf8".
    #[test]
    fn payload_text_must_be_padded_base64_and_utf8() {
        for payload in ["!!!", "dGV4dC9wbGFpbg", "dGV4dC9w\nbGFpbg==", "/w=="] {
            assert_eq!(decode_text(payload), None, "{payload:?}");
        }
        assert_eq!(decode_text("Lg==").as_deref(), Some("."));
    }
}
