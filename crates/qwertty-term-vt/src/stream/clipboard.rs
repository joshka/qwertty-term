//! OSC 52, OSC 5522 and pasting, as served by a [`TerminalHandler`].
//!
//! Port of the clipboard parts of `stream_terminal.zig` and of `paste.zig` at
//! `vt-1.1.0`. Messages never include clipboard contents, which are private.

use std::io::{self, Write};
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use qwertty_term_input::paste as encoder;

use super::{EffectKind, TerminalHandler};
use crate::base64_stream::decode_optional;
use crate::clipboard::{
    ClipboardAccess, ClipboardRead, ClipboardRequest, ClipboardWrite, Content, Location,
    ReadProtocol, ReadReply, ReadRequest, ReadTicket, WriteData, WriteReply, WriteRequest,
    is_text_mime,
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

/// The most requests that wait to be taken. Later ones are denied.
const MAX_QUEUED: usize = 16;

/// What the clipboard protocols remember between sequences.
#[derive(Default)]
pub(super) struct Session {
    grants: Grants,
    /// The OSC 5522 write in progress.
    write: Option<Box<WriteState>>,
    write_max_bytes: Option<usize>,
    queue: Option<Queue>,
}

/// Requests for an embedder that answers later.
struct Queue {
    access: ClipboardAccess,
    /// Tells the requests of this terminal since its last reset from others.
    owner: Arc<()>,
    requests: Vec<ClipboardRequest>,
}

impl Session {
    /// Forget what programs asked and were allowed, on a full reset.
    pub(super) fn reset(&mut self) {
        self.grants = Grants::default();
        if let Some(queue) = &mut self.queue {
            queue.owner = Arc::default();
            queue.requests.clear();
        }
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

    /// Collect the clipboard requests of programs, for an embedder without
    /// [`Effects`](super::Effects) that answers them later. Off by default.
    ///
    /// While it is on, [`take_clipboard`](Self::take_clipboard) returns nothing,
    /// because OSC 52 writes are requests too. Call this again when the access
    /// changes. Requests already made stay valid.
    pub fn set_clipboard_queue(&mut self, access: Option<ClipboardAccess>) {
        match (access, &mut self.clipboard.queue) {
            (Some(access), Some(queue)) => queue.access = access,
            (Some(access), queue) => {
                *queue = Some(Queue {
                    access,
                    owner: Arc::default(),
                    requests: Vec::new(),
                });
            }
            (None, queue) => *queue = None,
        }
    }

    /// Take the requests made since the last call, oldest first.
    pub fn take_clipboard_requests(&mut self) -> Vec<ClipboardRequest> {
        self.clipboard
            .queue
            .as_mut()
            .map_or_else(Vec::new, |queue| std::mem::take(&mut queue.requests))
    }

    /// Whether an answer would still reach the program. A full reset ends the
    /// requests made before it: whatever reads the reply now might be a shell.
    pub fn is_clipboard_request_current(&self, request: &ClipboardRequest) -> bool {
        self.owns(request.owner())
    }

    fn owns(&self, owner: &Arc<()>) -> bool {
        self.queue()
            .is_some_and(|queue| Arc::ptr_eq(&queue.owner, owner))
    }

    /// Reply to a read. Returns false, and does nothing, if the request is no
    /// longer [current](Self::is_clipboard_request_current) or another terminal
    /// made it.
    ///
    /// This does not check that the user gave permission.
    pub fn answer_clipboard_read(&mut self, request: ReadRequest, reply: ReadReply<'_>) -> bool {
        if !self.owns(&request.owner) {
            return false;
        }
        let (out, remember) = read_response(&request.ticket, reply);
        self.finish_read(&request.ticket, &out, remember);
        true
    }

    /// Reply to a write, after the clipboard was replaced or not. Returns false
    /// as [`answer_clipboard_read`](Self::answer_clipboard_read) does.
    pub fn answer_clipboard_write(&mut self, request: WriteRequest, reply: WriteReply) -> bool {
        if !self.owns(&request.owner) {
            return false;
        }
        if let WriteData::Kitty(state, terminator) = request.data {
            let status = self.write_status(state.meta.usable_password(), reply);
            self.finish_write(&state.meta.id, status, terminator);
        }
        true
    }

    /// The queue, unless the embedder has callbacks instead.
    fn queue(&self) -> Option<&Queue> {
        match self.effects {
            Some(_) => None,
            None => self.clipboard.queue.as_ref(),
        }
    }

    fn can_read(&self) -> bool {
        self.queue().is_some_and(|queue| queue.access.read)
            || self.supports(EffectKind::ClipboardRead)
    }

    /// The status for a write that is refused before the embedder hears of it.
    fn write_refusal(&self) -> Option<ClipboardStatus> {
        match self.queue() {
            Some(queue) if queue.access.write => None,
            Some(_) => Some(ClipboardStatus::Eperm),
            None if self.supports(EffectKind::ClipboardWrite) => None,
            None => Some(ClipboardStatus::Enosys),
        }
    }

    pub(super) fn osc_52(&mut self, kind: u8, data: &str, terminator: Terminator) {
        let location = match kind {
            b's' => Location::Selection,
            b'p' => Location::Primary,
            _ => Location::Standard,
        };
        if data == "?" {
            if self.can_read() {
                let ticket = ReadTicket {
                    protocol: ReadProtocol::Osc52(location),
                    mimes: vec!["text/plain".to_owned()],
                    list: false,
                    terminator,
                };
                self.read(ticket, false);
            }
            return;
        }
        if self.effects.is_none() && self.clipboard.queue.is_none() {
            // The app decodes the data itself.
            self.pending_clipboard = Some((kind, data.to_string()));
            return;
        }
        if self.write_refusal().is_some() {
            return;
        }
        // The program can't be told about invalid data, so it is ignored.
        let Some(decoded) = decode_optional(data.as_bytes()) else {
            self.terminal.log().warn(
                "stream_terminal",
                format_args!("OSC 52 clipboard write is not valid base64, ignoring"),
            );
            return;
        };
        if self.queue().is_some() {
            // The program can't be told that the queue is full either.
            let _ = self.enqueue_write(WriteData::Osc52(location, decoded), false);
            return;
        }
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

    /// Hand a read to the embedder.
    fn read(&mut self, ticket: ReadTicket, granted: bool) {
        if self.queue().is_some() {
            match &mut self.clipboard.queue {
                Some(queue) if queue.requests.len() < MAX_QUEUED => {
                    queue.requests.push(ClipboardRequest::Read(ReadRequest {
                        owner: queue.owner.clone(),
                        ticket,
                        granted,
                    }));
                }
                _ => {
                    let (out, _) = read_response(&ticket, ReadReply::Denied);
                    self.write_pty(&out);
                }
            }
            return;
        }
        let mimes: Vec<&str> = ticket.mimes.iter().map(String::as_str).collect();
        let read = ClipboardRead {
            location: ticket.location(),
            mimes: &mimes,
            list: ticket.list,
            name: ticket.name(),
            granted,
            can_remember: !ticket.password().is_empty(),
        };
        let mut answer = None;
        self.with_effects(|fx, ctx| {
            fx.clipboard_read(ctx, &read, &mut |reply| {
                answer.get_or_insert_with(|| read_response(&ticket, reply));
            });
        });
        let (out, remember) = answer.unwrap_or_else(|| read_response(&ticket, ReadReply::Denied));
        self.finish_read(&ticket, &out, remember);
    }

    fn finish_read(&mut self, ticket: &ReadTicket, out: &[u8], remember: bool) {
        if remember {
            self.clipboard
                .grants
                .grant(ticket.password(), Direction::Read, false);
        }
        self.write_pty(out);
    }

    /// Queue a write, or return it if too much is waiting.
    fn enqueue_write(&mut self, data: WriteData, granted: bool) -> Result<(), WriteData> {
        let max_bytes = self.clipboard_write_max_bytes();
        let Some(queue) = &mut self.clipboard.queue else {
            return Err(data);
        };
        // Copying many times in a row leaves only the last copy.
        let replaces_last = matches!(
            (&data, queue.requests.last()),
            (
                WriteData::Osc52(new, _),
                Some(ClipboardRequest::Write(WriteRequest { data: WriteData::Osc52(old, _), .. })),
            ) if new == old
        );
        let kept = &queue.requests[..queue.requests.len() - usize::from(replaces_last)];
        let waiting: usize = kept
            .iter()
            .map(|request| match request {
                ClipboardRequest::Read(_) => 0,
                ClipboardRequest::Write(write) => write.data.len(),
            })
            .sum();
        // One write is always accepted: it has been held to its own limit.
        if kept.len() >= MAX_QUEUED
            || (waiting > 0 && data.len() > max_bytes.saturating_sub(waiting))
        {
            return Err(data);
        }
        if replaces_last {
            queue.requests.pop();
        }
        queue.requests.push(ClipboardRequest::Write(WriteRequest {
            owner: queue.owner.clone(),
            data,
            granted,
        }));
        Ok(())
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
            Read => self.kitty_read(meta, payload, terminator),
            Write => self.begin_write(meta, terminator),
            Wdata | Walias => self.continue_write(&meta, payload, terminator),
        }
    }

    fn kitty_read(&mut self, meta: Metadata, payload: &str, terminator: Terminator) {
        // Like Kitty, ignore a read whose list of types can't be decoded.
        let Some(payload) = decode_text(payload) else {
            return;
        };
        let list = mime_types(&payload).any(|mime| mime == TARGETS_MIME);
        let mimes: Vec<_> = mime_types(&payload)
            .filter(|mime| *mime != TARGETS_MIME)
            .take(MAX_READ_MIMES)
            .map(str::to_owned)
            .collect();
        let ticket = ReadTicket {
            protocol: ReadProtocol::Kitty(meta),
            mimes,
            list,
            terminator,
        };
        if !self.can_read() {
            let (out, _) = read_response(&ticket, ReadReply::Denied);
            self.write_pty(&out);
            return;
        }
        // Listing the types needs no permission, so it must not use up a
        // one-time password.
        let granted = !ticket.mimes.is_empty()
            && self
                .clipboard
                .grants
                .check(ticket.password(), Direction::Read);
        self.read(ticket, granted);
    }

    fn begin_write(&mut self, meta: Metadata, terminator: Terminator) {
        // A new write replaces an unfinished one without a reply.
        self.clipboard.write = None;
        if let Some(status) = self.write_refusal() {
            self.finish_write(&meta.id, status, terminator);
        } else {
            let max_bytes = self.clipboard_write_max_bytes();
            self.clipboard.write = Some(Box::new(WriteState::new(
                meta,
                max_bytes,
                self.terminal.log().clone(),
            )));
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
            (ClipboardOperation::Wdata, "") => {
                self.commit_write(write, terminator);
                return;
            }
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

    fn commit_write(&mut self, mut write: Box<WriteState>, terminator: Terminator) {
        let status = match write.commit() {
            Err(error) => error.status(),
            // The embedder may have stopped serving writes since this one began.
            Ok(_) => match self.write_refusal() {
                Some(status) => status,
                // Aliases cost a program nothing, so they count here too. The
                // callbacks get them like in 1.1.0, whatever their size.
                None if self.queue().is_some()
                    && write.expanded_len() > self.clipboard_write_max_bytes() =>
                {
                    ClipboardStatus::Efbig
                }
                None => {
                    let password = write.meta.usable_password();
                    let granted = self.clipboard.grants.check(password, Direction::Write);
                    if self.queue().is_some() {
                        match self.enqueue_write(WriteData::Kitty(write, terminator), granted) {
                            Err(WriteData::Kitty(refused, _)) => {
                                write = refused;
                                ClipboardStatus::Eperm
                            }
                            _ => return,
                        }
                    } else {
                        let request = ClipboardWrite {
                            location: write.meta.location(),
                            contents: &write.contents(),
                            name: &write.meta.name,
                            granted,
                            can_remember: !password.is_empty(),
                        };
                        let reply = self.with_effects(|fx, ctx| fx.clipboard_write(ctx, &request));
                        self.write_status(password, reply.flatten().unwrap_or(WriteReply::Denied))
                    }
                }
            },
        };
        self.finish_write(&write.meta.id, status, terminator);
    }

    /// The status for an embedder's answer, which it may want remembered.
    fn write_status(&mut self, password: &str, reply: WriteReply) -> ClipboardStatus {
        match reply {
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
            && self.can_read()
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

/// The bytes that answer a read, and whether to remember its password.
fn read_response(ticket: &ReadTicket, reply: ReadReply<'_>) -> (Vec<u8>, bool) {
    match &ticket.protocol {
        ReadProtocol::Osc52(location) => {
            let kind = match location {
                Location::Standard => 'c',
                Location::Selection => 's',
                Location::Primary => 'p',
            };
            // The program is waiting, so a failure is answered with no text.
            let contents = match reply {
                ReadReply::Success { contents, .. } => contents,
                _ => &[],
            };
            let text = contents.iter().find(|c| is_text_mime(c.mime));
            let mut out = format!("\x1b]52;{kind};");
            STANDARD.encode_string(text.map_or(&b""[..], |c| c.data), &mut out);
            out.push_str(ticket.terminator.as_str());
            (out.into_bytes(), false)
        }
        ReadProtocol::Kitty(meta) => {
            let mut out = Vec::new();
            let mut refuse = |status| {
                Response::new(
                    ClipboardOperation::Read,
                    status,
                    &meta.id,
                    ticket.terminator,
                )
                .encode(&mut out);
                false
            };
            let remember = match reply {
                ReadReply::Denied => refuse(ClipboardStatus::Eperm),
                ReadReply::Unsupported => refuse(ClipboardStatus::Enosys),
                ReadReply::Busy => refuse(ClipboardStatus::Ebusy),
                ReadReply::IoError => refuse(ClipboardStatus::Eio),
                ReadReply::Success {
                    contents,
                    available,
                    remember,
                } => {
                    let served: Vec<_> = ticket
                        .mimes
                        .iter()
                        .filter_map(|m| contents.iter().find(|c| c.mime == m.as_bytes()))
                        .copied()
                        .collect();
                    ReadSuccess {
                        primary: meta.primary,
                        id: &meta.id,
                        password: None,
                        available: ticket.list.then_some(available),
                        contents: &served,
                        terminator: ticket.terminator,
                    }
                    .encode(&mut out);
                    remember
                }
            };
            (out, remember)
        }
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
