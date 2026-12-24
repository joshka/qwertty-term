//! What a program asks of the clipboard, and what the embedder answers.
//!
//! A program reads and writes the clipboard with OSC 52 or with the Kitty
//! clipboard protocol, OSC 5522. Both arrive through
//! [`Effects::clipboard_read`](crate::stream::Effects::clipboard_read) and
//! [`Effects::clipboard_write`](crate::stream::Effects::clipboard_write).
//! Those answers are synchronous. An embedder that asks the user for permission
//! can instead take [`ClipboardRequest`]s from a queue and answer them later.
//! See [`TerminalHandler::set_clipboard_queue`].
//!
//! Clipboard contents are private. The `Debug` output of these types shows
//! lengths, not data.
//!
//! Port of `src/terminal/clipboard.zig` at `vt-1.1.0`.

use std::fmt;
use std::sync::Arc;

use crate::kitty::clipboard::Metadata;
use crate::kitty::clipboard::write::WriteState;
use crate::osc::Terminator;
#[cfg(doc)]
use crate::stream::TerminalHandler;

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

/// What programs may do through the clipboard queue. What is not allowed is
/// refused without a [`ClipboardRequest`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ClipboardAccess {
    pub read: bool,
    pub write: bool,
}

/// A request to answer later. It holds everything it needs, so the terminal
/// can go on meanwhile. Dropping it sends the program no reply.
#[derive(Debug)]
pub enum ClipboardRequest {
    Read(ReadRequest),
    Write(WriteRequest),
}

impl ClipboardRequest {
    pub(crate) fn owner(&self) -> &Arc<()> {
        match self {
            ClipboardRequest::Read(read) => &read.owner,
            ClipboardRequest::Write(write) => &write.owner,
        }
    }
}

/// A program's request for the clipboard's contents. Answer it with
/// [`TerminalHandler::answer_clipboard_read`].
pub struct ReadRequest {
    /// Shared by the requests that one terminal made since its last reset.
    pub(crate) owner: Arc<()>,
    pub(crate) ticket: ReadTicket,
    pub(crate) granted: bool,
}

/// What is needed to reply to a read.
pub(crate) struct ReadTicket {
    pub(crate) protocol: ReadProtocol,
    pub(crate) mimes: Vec<String>,
    pub(crate) list: bool,
    pub(crate) terminator: Terminator,
}

pub(crate) enum ReadProtocol {
    Osc52(Location),
    Kitty(Metadata),
}

impl ReadTicket {
    pub(crate) fn location(&self) -> Location {
        match &self.protocol {
            ReadProtocol::Osc52(location) => *location,
            ReadProtocol::Kitty(meta) => meta.location(),
        }
    }

    pub(crate) fn name(&self) -> &str {
        match &self.protocol {
            ReadProtocol::Osc52(_) => "",
            ReadProtocol::Kitty(meta) => &meta.name,
        }
    }

    pub(crate) fn password(&self) -> &str {
        match &self.protocol {
            ReadProtocol::Osc52(_) => "",
            ReadProtocol::Kitty(meta) => meta.usable_password(),
        }
    }
}

impl ReadRequest {
    pub fn location(&self) -> Location {
        self.ticket.location()
    }

    /// The wanted MIME types, by preference. The answer should have each one
    /// that the clipboard has.
    pub fn mimes(&self) -> &[String] {
        &self.ticket.mimes
    }

    /// The program also wants the list of available MIME types.
    pub fn list(&self) -> bool {
        self.ticket.list
    }

    /// The program's name for a permission prompt, or empty. The program chose
    /// it, so it can be misleading or contain control characters.
    pub fn name(&self) -> &str {
        self.ticket.name()
    }

    /// The user has not allowed this yet. False if the user told an earlier
    /// prompt to remember this program, for the read that follows a paste, and
    /// if only the list of types is wanted.
    pub fn needs_permission(&self) -> bool {
        !self.granted && !self.ticket.mimes.is_empty()
    }

    /// The answer may set `remember`.
    pub fn can_remember(&self) -> bool {
        !self.ticket.password().is_empty()
    }
}

impl fmt::Debug for ReadRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ReadRequest")
            .field("location", &self.location())
            .field("mimes", &self.mimes())
            .field("list", &self.list())
            .field("name", &self.name())
            .field("needs_permission", &self.needs_permission())
            .finish_non_exhaustive()
    }
}

/// A program's request to replace the clipboard. Answer it with
/// [`TerminalHandler::answer_clipboard_write`].
pub struct WriteRequest {
    /// See [`ReadRequest::owner`].
    pub(crate) owner: Arc<()>,
    pub(crate) data: WriteData,
    pub(crate) granted: bool,
}

pub(crate) enum WriteData {
    /// The decoded text. No text clears the clipboard.
    Osc52(Location, Vec<u8>),
    /// A committed write.
    Kitty(Box<WriteState>, Terminator),
}

impl WriteData {
    /// The bytes of data, counting what types share once for each of them. A
    /// clipboard gets a copy for each type.
    pub(crate) fn len(&self) -> usize {
        match self {
            WriteData::Osc52(_, text) => text.len(),
            WriteData::Kitty(state, _) => state.expanded_len(),
        }
    }
}

impl WriteRequest {
    pub fn location(&self) -> Location {
        match &self.data {
            WriteData::Osc52(location, _) => *location,
            WriteData::Kitty(state, _) => state.meta.location(),
        }
    }

    /// Every representation of the new data. None clears the clipboard.
    pub fn contents(&self) -> Vec<Content<'_>> {
        match &self.data {
            WriteData::Osc52(_, text) if text.is_empty() => Vec::new(),
            WriteData::Osc52(_, text) => vec![Content {
                mime: b"text/plain",
                data: text,
            }],
            WriteData::Kitty(state, _) => state.contents(),
        }
    }

    /// The program's name for a permission prompt, or empty. The program chose
    /// it, so it can be misleading or contain control characters.
    pub fn name(&self) -> &str {
        match &self.data {
            WriteData::Osc52(..) => "",
            WriteData::Kitty(state, _) => &state.meta.name,
        }
    }

    /// The user has not told an earlier prompt to remember this program.
    pub fn needs_permission(&self) -> bool {
        !self.granted
    }

    /// The answer may set `remember`.
    pub fn can_remember(&self) -> bool {
        match &self.data {
            WriteData::Osc52(..) => false,
            WriteData::Kitty(state, _) => !state.meta.usable_password().is_empty(),
        }
    }
}

impl fmt::Debug for WriteRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WriteRequest")
            .field("location", &self.location())
            .field("contents", &self.contents())
            .field("name", &self.name())
            .field("needs_permission", &self.needs_permission())
            .finish_non_exhaustive()
    }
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
