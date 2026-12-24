//! OSC 52, OSC 5522 and pasting, as served by a [`TerminalHandler`].
//!
//! Port of the clipboard parts of `stream_terminal.zig` and of `paste.zig` at
//! `vt-1.1.0`. Nothing here logs, because clipboard contents are private.

use std::io::{self, Write};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use qwertty_term_input::paste as encoder;

use super::{EffectKind, TerminalHandler};
use crate::base64_stream::decode_optional;
use crate::clipboard::{
    ClipboardRead, ClipboardWrite, Content, Location, ReadReply, WriteReply, is_text_mime,
};
use crate::kitty::clipboard::grants::{Direction, Grants, one_time_password};
use crate::kitty::clipboard::response::{
    MAX_LISTED_MIMES, MAX_READ_MIMES, ReadSuccess, Response, TARGETS_MIME,
};
use crate::kitty::clipboard::write::{MAX_WRITE_SIZE, WriteState};
use crate::kitty::clipboard::{Metadata, MetadataError, decode_text, mime_types};
use crate::modes::Mode;
use crate::osc::{ClipboardOperation, ClipboardStatus, KittyClipboardProtocol, Terminator};
use crate::paste::{PasteContents, PasteError, PasteRequest, PasteSource};
use crate::random;

/// The most bytes given to `write_pty` at once while pasting text.
const PASTE_CHUNK_SIZE: usize = 4096;

/// What the clipboard protocols remember between sequences.
#[derive(Default)]
pub(super) struct Session {
    grants: Grants,
    /// The OSC 5522 write in progress.
    write: Option<Box<WriteState>>,
    write_max_bytes: Option<usize>,
}

impl Session {
    pub(super) fn forget_grants(&mut self) {
        self.grants = Grants::default();
    }
}

impl TerminalHandler {
    /// Limit the decoded size of one OSC 5522 write. `None` means 64 MiB. A
    /// write that has already begun keeps its limit.
    pub fn set_clipboard_write_max_bytes(&mut self, max: Option<usize>) {
        self.clipboard.write_max_bytes = max;
    }

    /// The largest decoded size of one OSC 5522 write.
    pub fn clipboard_write_max_bytes(&self) -> usize {
        self.clipboard.write_max_bytes.unwrap_or(MAX_WRITE_SIZE)
    }

    pub(super) fn osc_52(&mut self, kind: u8, data: &str, terminator: Terminator) {
        let location = match kind {
            b's' => Location::Selection,
            b'p' => Location::Primary,
            _ => Location::Standard,
        };
        if data == "?" {
            self.osc_52_read(location, terminator);
            return;
        }
        if self.effects.is_none() {
            // The app decodes the data itself.
            self.pending_clipboard = Some((kind, data.to_string()));
            return;
        }
        if !self.supports(EffectKind::ClipboardWrite) {
            return;
        }
        // The program can't be told about invalid data, so it is ignored.
        let Some(decoded) = decode_optional(data.as_bytes()) else {
            return;
        };
        let content = [Content {
            mime: b"text/plain",
            data: &decoded,
        }];
        let write = ClipboardWrite {
            location,
            // No data at all clears the clipboard.
            contents: if data.is_empty() { &[] } else { &content },
            name: "",
            granted: false,
            can_remember: false,
        };
        self.with_effects(|fx, ctx| fx.clipboard_write(ctx, &write));
    }

    fn osc_52_read(&mut self, location: Location, terminator: Terminator) {
        if !self.supports(EffectKind::ClipboardRead) {
            return;
        }
        let kind = match location {
            Location::Standard => 'c',
            Location::Selection => 's',
            Location::Primary => 'p',
        };
        let encode = |text: &[u8]| {
            let mut out = format!("\x1b]52;{kind};");
            STANDARD.encode_string(text, &mut out);
            out.push_str(terminator.as_str());
            out
        };
        let read = ClipboardRead {
            location,
            mimes: &["text/plain"],
            list: false,
            name: "",
            granted: false,
            can_remember: false,
        };
        let mut answer = None;
        self.with_effects(|fx, ctx| {
            fx.clipboard_read(ctx, &read, &mut |reply| {
                answer.get_or_insert_with(|| {
                    let contents = match reply {
                        ReadReply::Success { contents, .. } => contents,
                        _ => &[],
                    };
                    let text = contents.iter().find(|c| is_text_mime(c.mime));
                    encode(text.map_or(b"", |c| c.data))
                });
            });
        });
        // The program is waiting, so a failure is answered with no text.
        self.write_pty(answer.unwrap_or_else(|| encode(b"")).as_bytes());
    }

    pub(super) fn osc_5522(&mut self, packet: &KittyClipboardProtocol) {
        use ClipboardOperation::{Read, Walias, Wdata, Write};
        let terminator = packet.terminator;
        let meta = match Metadata::parse(&packet.metadata) {
            Ok(meta) => meta,
            Err(MetadataError::InvalidValue(Wdata | Walias)) => {
                if let Some(write) = self.clipboard.write.take() {
                    self.finish_write(&write.meta.id, ClipboardStatus::Einval, terminator);
                }
                return;
            }
            Err(_) => return,
        };
        let payload = packet.payload.as_deref().unwrap_or("");
        match meta.op {
            Read => self.kitty_read(&meta, payload, terminator),
            Write => self.begin_write(meta, terminator),
            Wdata | Walias => self.continue_write(&meta, payload, terminator),
        }
    }

    fn kitty_read(&mut self, meta: &Metadata, payload: &str, terminator: Terminator) {
        use ClipboardStatus as S;
        // Like Kitty, ignore a read whose list of types can't be decoded.
        let Some(payload) = decode_text(payload) else {
            return;
        };
        let refusal = |status| {
            let mut out = Vec::new();
            Response::new(ClipboardOperation::Read, status, &meta.id, terminator).encode(&mut out);
            out
        };
        if !self.supports(EffectKind::ClipboardRead) {
            self.write_pty(&refusal(S::Eperm));
            return;
        }

        let list = mime_types(&payload).any(|mime| mime == TARGETS_MIME);
        let mimes: Vec<&str> = mime_types(&payload)
            .filter(|mime| *mime != TARGETS_MIME)
            .take(MAX_READ_MIMES)
            .collect();
        let password = meta.usable_password();
        let read = ClipboardRead {
            location: meta.location(),
            mimes: &mimes,
            list,
            name: &meta.name,
            // Listing the types needs no permission, so it must not use up a
            // one-time password.
            granted: !mimes.is_empty() && self.clipboard.grants.check(password, Direction::Read),
            can_remember: !password.is_empty(),
        };

        let mut answer = None;
        self.with_effects(|fx, ctx| {
            fx.clipboard_read(ctx, &read, &mut |reply| {
                answer.get_or_insert_with(|| match reply {
                    ReadReply::Denied => (refusal(S::Eperm), false),
                    ReadReply::Unsupported => (refusal(S::Enosys), false),
                    ReadReply::Busy => (refusal(S::Ebusy), false),
                    ReadReply::IoError => (refusal(S::Eio), false),
                    ReadReply::Success {
                        contents,
                        available,
                        remember,
                    } => {
                        let served: Vec<_> = mimes
                            .iter()
                            .filter_map(|m| contents.iter().find(|c| c.mime == m.as_bytes()))
                            .copied()
                            .collect();
                        let mut out = Vec::new();
                        ReadSuccess {
                            primary: meta.primary,
                            id: &meta.id,
                            password: None,
                            available: list.then_some(available),
                            contents: &served,
                            terminator,
                        }
                        .encode(&mut out);
                        (out, remember)
                    }
                });
            });
        });
        let (out, remember) = answer.unwrap_or_else(|| (refusal(S::Eperm), false));
        if remember {
            self.clipboard
                .grants
                .grant(password, Direction::Read, false);
        }
        self.write_pty(&out);
    }

    fn begin_write(&mut self, meta: Metadata, terminator: Terminator) {
        // A new write replaces an unfinished one without a reply.
        self.clipboard.write = None;
        if self.supports(EffectKind::ClipboardWrite) {
            let max_bytes = self.clipboard_write_max_bytes();
            self.clipboard.write = Some(Box::new(WriteState::new(meta, max_bytes)));
        } else {
            self.finish_write(&meta.id, ClipboardStatus::Enosys, terminator);
        }
    }

    /// Handle data, an alias, or the end of a write, which is data without a
    /// type. Without a write in progress these are ignored.
    fn continue_write(&mut self, meta: &Metadata, payload: &str, terminator: Terminator) {
        let Some(mut write) = self.clipboard.write.take() else {
            return;
        };
        let status = match (meta.op, meta.mime.as_str()) {
            (ClipboardOperation::Walias, "") => ClipboardStatus::Einval,
            (ClipboardOperation::Wdata, "") => self.commit_write(&mut write),
            (op, mime) => {
                let result = if op == ClipboardOperation::Wdata {
                    write.data(mime, payload)
                } else {
                    write.alias(mime, payload)
                };
                match result {
                    Ok(()) => {
                        self.clipboard.write = Some(write);
                        return;
                    }
                    Err(error) => error.status(),
                }
            }
        };
        self.finish_write(&write.meta.id, status, terminator);
    }

    fn commit_write(&mut self, write: &mut WriteState) -> ClipboardStatus {
        let meta = write.meta.clone();
        let contents = match write.commit() {
            Ok(contents) => contents,
            Err(error) => return error.status(),
        };
        // The callback may have been removed since the write began.
        if !self.supports(EffectKind::ClipboardWrite) {
            return ClipboardStatus::Enosys;
        }
        let password = meta.usable_password();
        let request = ClipboardWrite {
            location: meta.location(),
            contents: &contents,
            name: &meta.name,
            granted: self.clipboard.grants.check(password, Direction::Write),
            can_remember: !password.is_empty(),
        };
        let reply = self.with_effects(|fx, ctx| fx.clipboard_write(ctx, &request));
        match reply.flatten().unwrap_or(WriteReply::Denied) {
            WriteReply::Success { remember } => {
                if remember {
                    let grants = &mut self.clipboard.grants;
                    grants.grant(password, Direction::Write, false);
                }
                ClipboardStatus::Done
            }
            WriteReply::Denied => ClipboardStatus::Eperm,
            WriteReply::Unsupported => ClipboardStatus::Enosys,
            WriteReply::Busy => ClipboardStatus::Ebusy,
            WriteReply::InvalidData => ClipboardStatus::Einval,
            WriteReply::IoError => ClipboardStatus::Eio,
        }
    }

    /// Report the result of a write, with the id from its first packet.
    fn finish_write(&mut self, id: &str, status: ClipboardStatus, terminator: Terminator) {
        let mut out = Vec::new();
        Response::new(ClipboardOperation::Write, status, id, terminator).encode(&mut out);
        self.write_pty(&out);
    }

    /// Paste into the terminal, as described in [`crate::paste`]. Returns false
    /// if there was no text to paste.
    pub fn paste(&mut self, request: PasteRequest<'_>) -> Result<bool, PasteError> {
        let can_write = self.effects.is_none() || self.supports(EffectKind::WritePty);
        if !can_write || !self.write_pty_enabled {
            return Err(PasteError::NoWritePty);
        }
        if let PasteSource::Clipboard(location) = request.source
            && self.terminal.modes.get(Mode::KittyPasteEvents)
            && self.supports(EffectKind::ClipboardRead)
        {
            self.paste_event(location, &request.contents)?;
            return Ok(true);
        }

        let mut buffer = Vec::new();
        let text = match request.contents {
            PasteContents::Memory(contents) => contents
                .iter()
                .find(|content| is_text_mime(content.mime))
                .map_or(&[][..], |content| content.data),
            PasteContents::Reader { mimes, read } => {
                if let Some(mime) = mimes.iter().find(|mime| is_text_mime(mime)) {
                    read(self, mime, &mut buffer).map_err(|_| PasteError::ReadFailed)?;
                }
                &buffer
            }
        };
        if text.is_empty() {
            return Ok(false);
        }
        let options = encoder::Options {
            bracketed: self.terminal.modes.get(Mode::BracketedPaste),
        };
        if !request.allow_unsafe && !encoder::is_safe_with(text, options) {
            return Err(PasteError::Unsafe);
        }
        let mut pty = PtyChunks {
            handler: self,
            chunk: Vec::with_capacity(PASTE_CHUNK_SIZE),
        };
        encoder::encode_writer(&mut pty, text, options)
            .and_then(|()| pty.flush())
            .expect("PtyChunks never fails");
        Ok(true)
    }

    /// Tell the program about a paste, and let it read the clipboard once.
    fn paste_event(
        &mut self,
        location: Location,
        contents: &PasteContents<'_>,
    ) -> Result<(), PasteError> {
        let password =
            one_time_password(random::fill).map_err(|_| PasteError::EntropyUnavailable)?;
        let mimes: Vec<_> = contents.mimes().take(MAX_LISTED_MIMES).collect();
        let mut out = Vec::new();
        ReadSuccess {
            // The protocol has only the clipboard and the primary selection.
            primary: location != Location::Standard,
            password: Some(&password),
            available: Some(&mimes),
            ..Default::default()
        }
        .encode(&mut out);
        self.clipboard
            .grants
            .grant(&password, Direction::Read, true);
        self.write_pty(&out);
        Ok(())
    }
}

/// Passes what is written on to `write_pty` in chunks.
struct PtyChunks<'a> {
    handler: &'a mut TerminalHandler,
    chunk: Vec<u8>,
}

impl Write for PtyChunks<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if self.chunk.len() == PASTE_CHUNK_SIZE {
            self.flush()?;
        }
        let taken = data.len().min(PASTE_CHUNK_SIZE - self.chunk.len());
        self.chunk.extend_from_slice(&data[..taken]);
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        if !self.chunk.is_empty() {
            self.handler.write_pty(&self.chunk);
            self.chunk.clear();
        }
        Ok(())
    }
}

#[cfg(test)]
#[path = "clipboard_tests.rs"]
mod tests;
