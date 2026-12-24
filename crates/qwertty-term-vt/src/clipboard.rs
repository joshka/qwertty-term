//! What a program asks of the clipboard, and what the embedder answers.
//!
//! A program reads and writes the clipboard with OSC 52 or with the Kitty
//! clipboard protocol, OSC 5522. Both arrive through
//! [`Effects::clipboard_read`](crate::stream::Effects::clipboard_read) and
//! [`Effects::clipboard_write`](crate::stream::Effects::clipboard_write).
//! Answers are synchronous, so an embedder that asks the user for permission
//! has to block the stream until it knows.
//!
//! Clipboard contents are private. The `Debug` output of these types shows
//! lengths, not data.
//!
//! Port of `src/terminal/clipboard.zig` at `vt-1.1.0`.

use std::fmt;

/// The clipboard a request is about.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Location {
    #[default]
    Standard,
    Selection,
    Primary,
}

/// One representation of the clipboard's data. The data can be any bytes.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Content<'a> {
    pub mime: &'a [u8],
    pub data: &'a [u8],
}

impl fmt::Debug for Content<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Content {{ mime: \"{}\", data: {} bytes }}",
            self.mime.escape_ascii(),
            self.data.len()
        )
    }
}

/// Whether a MIME type names plain text on one of the platforms terminals run on.
pub fn is_text_mime(mime: &[u8]) -> bool {
    matches!(
        mime,
        b"text/plain" | b"text/plain;charset=utf-8" | b"UTF8_STRING" | b"TEXT" | b"STRING"
    )
}

/// A program's request to replace the clipboard.
#[derive(Clone, Copy, Debug)]
pub struct ClipboardWrite<'a> {
    pub location: Location,
    /// Every representation of the new data. None clears the clipboard.
    pub contents: &'a [Content<'a>],
    /// The program's name for a permission prompt, or empty.
    pub name: &'a str,
    /// The user has already allowed this program, so don't ask again.
    pub granted: bool,
    /// The answer may set `remember`.
    pub can_remember: bool,
}

/// The answer to a [`ClipboardWrite`]. OSC 52 has no way to report it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum WriteReply {
    Success {
        /// Set `granted` on later writes by this program. Ignored unless the
        /// request had `can_remember`.
        remember: bool,
    },
    /// Policy or the user said no.
    Denied,
    /// The embedder can't write this clipboard.
    Unsupported,
    /// The clipboard can't be used right now.
    Busy,
    /// A representation holds invalid data.
    InvalidData,
    IoError,
}

/// A program's request for the clipboard's contents.
#[derive(Clone, Copy, Debug)]
pub struct ClipboardRead<'a> {
    pub location: Location,
    /// The wanted MIME types, by preference. The answer should have each one
    /// that the clipboard has.
    pub mimes: &'a [&'a str],
    /// The program also wants the list of available MIME types.
    pub list: bool,
    /// The program's name for a permission prompt, or empty.
    pub name: &'a str,
    /// The user has already allowed this program, so don't ask again. Always
    /// false if `mimes` is empty, which needs no permission.
    pub granted: bool,
    /// The answer may set `remember`.
    pub can_remember: bool,
}

/// The answer to a [`ClipboardRead`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ReadReply<'a> {
    Success {
        /// The wanted representations. Others are ignored. OSC 52 uses the
        /// first one that [is text](is_text_mime).
        contents: &'a [Content<'a>],
        /// Every MIME type on the clipboard. Only used if the request had `list`.
        available: &'a [&'a [u8]],
        /// Set `granted` on later reads by this program. Ignored unless the
        /// request had `can_remember`.
        remember: bool,
    },
    /// Policy or the user said no.
    Denied,
    /// The embedder can't read this clipboard.
    Unsupported,
    /// The clipboard can't be used right now.
    Busy,
    IoError,
}

#[cfg(test)]
mod tests {
    use super::*;

    // Zig: "isTextMime".
    #[test]
    fn text_mimes() {
        assert!(is_text_mime(b"text/plain"));
        assert!(is_text_mime(b"UTF8_STRING"));
        assert!(!is_text_mime(b"image/png"));
        assert!(!is_text_mime(b"."));
    }

    #[test]
    fn debug_output_hides_the_data() {
        let contents = [Content {
            mime: b"text/plain",
            data: b"secret",
        }];
        let reply = ReadReply::Success {
            contents: &contents,
            available: &[],
            remember: false,
        };
        let shown = format!("{reply:?}");
        assert!(shown.contains("6 bytes") && !shown.contains("secret"));
    }
}
