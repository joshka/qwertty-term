//! Clipboard callbacks and pasting.
//!
//! Ports the clipboard trampolines of `src/terminal/c/terminal.zig`, and `terminal_paste` of
//! `paste.zig`, at `vt-1.1.0`.

use super::support::sized_ok;
use super::terminal::wrapper;
use super::*;
use core::cell::{Cell, RefCell};
use core::ffi::c_void;
use qwertty_term_vt::clipboard::{self, Content, Location, ReadReply, WriteReply};
use qwertty_term_vt::paste::{
    self as engine_paste, PasteContents, PasteError, PasteRequest, ReadFailed,
};

fn location_c(location: Location) -> ClipboardLocation::Type {
    match location {
        Location::Standard => ClipboardLocation::STANDARD,
        Location::Selection => ClipboardLocation::SELECTION,
        Location::Primary => ClipboardLocation::PRIMARY,
    }
}

/// A pointer for C, which is null for an empty list.
fn list<T>(items: &[T]) -> *const T {
    if items.is_empty() {
        core::ptr::null()
    } else {
        items.as_ptr()
    }
}

/// Make the C form of a write request, pass it to `run`, and return the first reply.
pub(super) fn with_write(
    write: &clipboard::ClipboardWrite<'_>,
    run: impl FnOnce(&ClipboardWrite),
) -> Option<WriteReply> {
    let contents: Vec<_> = write
        .contents
        .iter()
        .map(|c| ClipboardContent {
            mime: c.mime.into(),
            data: c.data.into(),
        })
        .collect();
    let answer = Cell::new(None);
    run(&ClipboardWrite {
        location: location_c(write.location),
        contents: list(&contents),
        contents_len: contents.len(),
        name: write.name.as_bytes().into(),
        granted: write.granted,
        can_remember: write.can_remember,
        ctx: (&raw const answer).cast(),
        reply: Some(write_reply),
    });
    answer.get()
}

unsafe extern "C" fn write_reply(write: *const ClipboardWrite, reply: *const ClipboardWriteReply) {
    use ClipboardWriteResult as R;
    // SAFETY: The caller passes the request it was given, whose context is the cell above, and a
    // valid reply.
    let (answer, reply) = unsafe { (&*(*write).ctx.cast::<Cell<Option<WriteReply>>>(), &*reply) };
    let result = if sized_ok::<ClipboardWriteReply>(reply.size) {
        reply.result
    } else {
        R::UNSUPPORTED
    };
    if answer.get().is_none() {
        answer.set(Some(match result {
            R::SUCCESS => WriteReply::Success {
                remember: reply.remember,
            },
            R::DENIED => WriteReply::Denied,
            R::BUSY => WriteReply::Busy,
            R::INVALID_DATA => WriteReply::InvalidData,
            R::IO_ERROR => WriteReply::IoError,
            _ => WriteReply::Unsupported,
        }));
    }
}

/// What a read request's context points to.
struct ReadContext<'a> {
    reply: RefCell<&'a mut dyn FnMut(ReadReply<'_>)>,
}

/// Make the C form of a read request and pass it to `run`. Replies go to `reply`.
pub(super) fn with_read(
    read: &clipboard::ClipboardRead<'_>,
    reply: &mut dyn FnMut(ReadReply<'_>),
    run: impl FnOnce(&ClipboardRead),
) {
    let mimes: Vec<_> = read.mimes.iter().map(|m| m.as_bytes().into()).collect();
    let context = ReadContext {
        reply: RefCell::new(reply),
    };
    run(&ClipboardRead {
        location: location_c(read.location),
        mimes: list(&mimes),
        mimes_len: mimes.len(),
        list: read.list,
        name: read.name.as_bytes().into(),
        granted: read.granted,
        can_remember: read.can_remember,
        ctx: (&raw const context).cast(),
        reply: Some(read_reply),
    });
}

unsafe extern "C" fn read_reply(read: *const ClipboardRead, reply: *const ClipboardReadReply) {
    use ClipboardReadResult as R;
    // SAFETY: The caller passes the request it was given, whose context is the one above, and a
    // valid reply. Its lists and strings live until this returns.
    unsafe {
        let context = &*(*read).ctx.cast::<ReadContext<'_>>();
        let reply = &*reply;
        let mut answer = context.reply.borrow_mut();
        let result = if sized_ok::<ClipboardReadReply>(reply.size) {
            reply.result
        } else {
            R::UNSUPPORTED
        };
        match result {
            R::SUCCESS => {}
            R::DENIED => return answer(ReadReply::Denied),
            R::BUSY => return answer(ReadReply::Busy),
            R::IO_ERROR => return answer(ReadReply::IoError),
            _ => return answer(ReadReply::Unsupported),
        }
        let contents: Vec<_> = support::slice(reply.contents, reply.contents_len)
            .unwrap_or_default()
            .iter()
            .map(|c| Content {
                mime: c.mime.to_bytes(),
                data: c.data.to_bytes(),
            })
            .collect();
        let available: Vec<_> = support::slice(reply.available, reply.available_len)
            .unwrap_or_default()
            .iter()
            .map(|mime| mime.to_bytes())
            .collect();
        answer(ReadReply::Success {
            contents: &contents,
            available: &available,
            remember: reply.remember,
        });
    }
}

/// Collects what the caller's reader writes.
///
/// The engine's buffer is on the global heap. An equal amount is held in the allocator that the
/// terminal was made with, so that a limit there also limits a paste.
struct Sink<'a> {
    out: &'a mut Vec<u8>,
    allocator: *const Allocator,
    held: Vec<(*mut u8, usize)>,
    refused: bool,
}

impl Drop for Sink<'_> {
    fn drop(&mut self) {
        for &(ptr, len) in &self.held {
            // SAFETY: `sink_write` allocated these with the same allocator.
            unsafe { ghostty_free(self.allocator, ptr, len) };
        }
    }
}

unsafe extern "C" fn sink_write(userdata: *mut c_void, data: *const u8, len: usize) -> bool {
    // SAFETY: The caller passes back the userdata of the writer it was given, and valid data.
    unsafe {
        let sink = &mut *userdata.cast::<Sink<'_>>();
        let bytes = support::slice(data, len).unwrap_or_default();
        if sink.refused {
            return false;
        }
        if !sink.allocator.is_null() && !bytes.is_empty() {
            let ptr = ghostty_alloc(sink.allocator, bytes.len());
            if ptr.is_null() {
                sink.refused = true;
                return false;
            }
            sink.held.push((ptr, bytes.len()));
        }
        if sink.out.try_reserve(bytes.len()).is_err() {
            sink.refused = true;
            return false;
        }
        sink.out.extend_from_slice(bytes);
        true
    }
}

pub unsafe extern "C" fn ghostty_terminal_paste(
    terminal: Terminal,
    paste: *const Paste,
    out_pasted: *mut bool,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    let (w, request, mimes) = unsafe {
        let (Some(w), Some(request)) = (wrapper(terminal), paste.as_ref()) else {
            return Result::INVALID_VALUE;
        };
        if !sized_ok::<Paste>(request.size) {
            return Result::INVALID_VALUE;
        }
        let mimes = support::slice(request.mimes, request.mimes_len).unwrap_or_default();
        let mimes: Vec<_> = mimes.iter().map(|mime| mime.to_bytes()).collect();
        (w, request, mimes)
    };
    let source = match request.source {
        PasteSource::TEXT => engine_paste::PasteSource::Text,
        PasteSource::CLIPBOARD => engine_paste::PasteSource::Clipboard(match request.location {
            ClipboardLocation::STANDARD => Location::Standard,
            ClipboardLocation::SELECTION => Location::Selection,
            ClipboardLocation::PRIMARY => Location::Primary,
            _ => return Result::INVALID_VALUE,
        }),
        _ => return Result::INVALID_VALUE,
    };
    // The engine always has a callback to write with, which does nothing without the caller's.
    if !w.callbacks.can_write_pty() || (!mimes.is_empty() && request.reader.read.is_none()) {
        return Result::INVALID_VALUE;
    }
    let mut out_of_memory = false;
    // SAFETY, for the callback: it has the type it declares, and its arguments live until it
    // returns.
    let mut read =
        |ctx: &mut qwertty_term_vt::stream::TerminalHandler, mime: &[u8], out: &mut Vec<u8>| {
            let read = request.reader.read.ok_or(ReadFailed)?;
            let mut sink = Sink {
                out,
                allocator: w.allocator,
                held: Vec::new(),
                refused: false,
            };
            let writer = Writer {
                write: Some(sink_write),
                userdata: (&raw mut sink).cast(),
            };
            let ok = w.lend(ctx, || unsafe {
                read(request.reader.userdata, mime.into(), writer)
            });
            // A reader may ignore a refused write, and then the text would have a hole in it.
            out_of_memory = sink.refused;
            if ok && !sink.refused {
                Ok(())
            } else {
                Err(ReadFailed)
            }
        };
    // SAFETY: A paste needs exclusive access to the terminal. Callbacks reach the handler through
    // `lend`.
    let result = unsafe { w.handler() }.paste(PasteRequest {
        source,
        contents: PasteContents::Reader {
            mimes: &mimes,
            read: &mut read,
        },
        allow_unsafe: request.allow_unsafe,
    });
    w.finish_write();
    match result {
        Ok(pasted) => {
            if !out_pasted.is_null() {
                // SAFETY: Checked for null here; upheld by the caller.
                unsafe { out_pasted.write(pasted) };
            }
            Result::SUCCESS
        }
        Err(_) if out_of_memory => Result::OUT_OF_MEMORY,
        Err(PasteError::Unsafe) => Result::REJECTED,
        Err(PasteError::NoWritePty) => Result::INVALID_VALUE,
        Err(PasteError::ReadFailed | PasteError::EntropyUnavailable) => Result::IO_ERROR,
    }
}
