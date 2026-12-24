//! Pasting into a terminal.
//!
//! [`TerminalHandler::paste`](crate::stream::TerminalHandler::paste) turns "the
//! user pasted" into bytes for the program, depending on the terminal's modes:
//!
//! - If the program enabled mode 5522, the user pasted from a clipboard, and the
//!   embedder answers clipboard reads, the program gets a paste event. It lists
//!   the available MIME types and has a password for one read. No data is read.
//! - Otherwise the first text representation is written. Unsafe control bytes
//!   become spaces, and the text is framed if mode 2004 (bracketed paste) is
//!   set. If not, newlines become carriage returns.
//!
//! Port of `src/terminal/paste.zig` at `vt-1.1.0`.

use std::fmt;

use crate::clipboard::{Content, Location};
use crate::stream::TerminalHandler;

/// Why something is pasted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PasteSource {
    /// The user pasted from this clipboard. Only this can become a paste event.
    Clipboard(Location),
    /// Text from elsewhere, such as an input method, a drop or a script.
    Text,
}

/// Reads one of the listed MIME types and appends its data to the buffer. It
/// gets the same slice that was in the list.
pub type PasteReader<'a> =
    dyn FnMut(&mut TerminalHandler, &[u8], &mut Vec<u8>) -> Result<(), ReadFailed> + 'a;

/// The available representations, by preference.
pub enum PasteContents<'a> {
    /// Data that is already in memory.
    Memory(&'a [Content<'a>]),
    /// Data that is read if it is needed. A paste reads at most once, and never
    /// for a paste event.
    Reader {
        mimes: &'a [&'a [u8]],
        read: &'a mut PasteReader<'a>,
    },
}

impl PasteContents<'_> {
    pub(crate) fn mimes(&self) -> impl Iterator<Item = &[u8]> {
        let (memory, reader) = match self {
            PasteContents::Memory(contents) => (*contents, &[][..]),
            PasteContents::Reader { mimes, .. } => (&[][..], *mimes),
        };
        memory
            .iter()
            .map(|content| content.mime)
            .chain(reader.iter().copied())
    }
}

/// Something to paste.
pub struct PasteRequest<'a> {
    pub source: PasteSource,
    pub contents: PasteContents<'a>,
    /// Paste text that could run a command. First paste with false, ask the
    /// user on [`PasteError::Unsafe`], and then paste again with true.
    pub allow_unsafe: bool,
}

/// The data for a paste could not be read.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ReadFailed;

/// Why nothing was pasted. Nothing was written to the program either.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PasteError {
    /// There is no `write_pty` callback, or writing is disabled.
    NoWritePty,
    /// The text could run a command. Without bracketed paste, that is any line
    /// ending. In both cases it is the end marker of a bracketed paste.
    Unsafe,
    /// The reader failed.
    ReadFailed,
    /// A paste event needs a password, and there are no secure random bytes.
    EntropyUnavailable,
}

impl fmt::Display for PasteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            PasteError::NoWritePty => "the terminal can't write to the program",
            PasteError::Unsafe => "the pasted text could run a command",
            PasteError::ReadFailed => "the data to paste could not be read",
            PasteError::EntropyUnavailable => "no secure random bytes are available",
        })
    }
}

impl std::error::Error for PasteError {}
