//! Terminal snapshots, and the unfinished input that goes with them.
//!
//! Ports `src/terminal/c/snapshot.zig` and the continuation functions of `terminal.zig` at
//! `vt-1.1.0`.

use super::support::{
    self, fill_alloc, free_handle, get_multi, new_handle, put, setting, write_all,
};
use super::terminal::{DEFAULT_IMAGE_LIMIT, install, wrapper};
use super::*;
use core::ffi::c_void;
use qwertty_term_vt::apc::Protocol;
use qwertty_term_vt::snapshot_format::{
    DecodeOptions, Error as FormatError, LiveDecoder, LiveProgress, State as Snapshot,
};
use std::io::{self, Read};

/// Why a caller's reader stopped working. Reads fail from then on.
#[derive(Clone, Copy)]
enum ReadFailure {
    /// The callback reported failure.
    Callback,
    /// The callback claimed to have read more than fits.
    Contract,
}

/// Where snapshot bytes come from.
enum Input {
    Callback(Reader),
    Buffer(*const u8, usize),
}

/// The input and how much of it has been read. The decoder never reads ahead.
struct Source {
    input: Input,
    offset: usize,
    eof: bool,
    failure: Option<ReadFailure>,
}

impl Source {
    fn new(input: Input) -> Self {
        Self {
            input,
            offset: 0,
            eof: false,
            failure: None,
        }
    }

    fn fail(&mut self, failure: ReadFailure) -> io::Result<usize> {
        self.failure = Some(failure);
        Err(io::Error::other("snapshot reader failed"))
    }
}

impl Read for Source {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if let Some(failure) = self.failure {
            return self.fail(failure);
        }
        if self.eof || buf.is_empty() {
            return Ok(0);
        }
        let n = match self.input {
            Input::Buffer(ptr, len) => {
                let n = buf.len().min(len - self.offset);
                // SAFETY: The caller keeps the buffer alive as long as the decoder. `offset` never
                // passes `len`, and a buffer the decoder owns can't overlap it.
                unsafe {
                    core::ptr::copy_nonoverlapping(ptr.add(self.offset), buf.as_mut_ptr(), n)
                };
                n
            }
            Input::Callback(reader) => {
                let mut n = 0;
                let ok = reader.read.is_some_and(|read| {
                    // SAFETY: The caller promises a working callback. The buffer is writable.
                    unsafe { read(reader.userdata, buf.as_mut_ptr(), buf.len(), &raw mut n) }
                });
                if !ok {
                    return self.fail(ReadFailure::Callback);
                }
                if n > buf.len() {
                    return self.fail(ReadFailure::Contract);
                }
                n
            }
        };
        self.eof = n == 0;
        self.offset += n;
        Ok(n)
    }
}

/// What is known about each screen once the terminal can be drawn. Primary comes first.
#[derive(Clone, Copy)]
struct Metadata {
    /// `None` for a screen that the snapshot doesn't have.
    history_rows: [Option<u64>; 2],
    images: [usize; 2],
    pending_bytes: [usize; 2],
}

enum Phase {
    Configuring,
    History {
        /// The terminal being filled, or null once the caller has freed it.
        terminal: Terminal,
        decoder: LiveDecoder,
        metadata: Metadata,
        progress: Option<LiveProgress>,
    },
    Finished(Metadata),
    /// Without metadata when the terminal never became ready.
    Failed(Option<Metadata>),
}

pub(super) struct State {
    allocator: *const Allocator,
    source: Source,
    phase: Phase,
    max_continuation_bytes: usize,
    retain_continuation: bool,
    compress_history: bool,
    image_limit: Option<u64>,
}

impl State {
    fn new(input: Input, allocator: *const Allocator) -> Self {
        Self {
            allocator,
            source: Source::new(input),
            phase: Phase::Configuring,
            max_continuation_bytes: Protocol::max_default_bytes(),
            retain_continuation: false,
            compress_history: false,
            image_limit: None,
        }
    }

    /// Forget a terminal that is being freed.
    ///
    /// # Safety
    ///
    /// `this` must be live.
    pub(super) unsafe fn detach(this: *mut Self) {
        // SAFETY: Upheld by the caller.
        if let Phase::History { terminal, .. } = unsafe { &mut (*this).phase } {
            *terminal = core::ptr::null_mut();
        }
    }

    fn metadata(&self) -> Option<&Metadata> {
        match &self.phase {
            Phase::Configuring => None,
            Phase::History { metadata, .. } | Phase::Finished(metadata) => Some(metadata),
            Phase::Failed(metadata) => metadata.as_ref(),
        }
    }

    fn error(&self, error: FormatError) -> Result::Type {
        match (self.source.failure, error) {
            (Some(ReadFailure::Contract), _) => Result::INVALID_VALUE,
            (Some(ReadFailure::Callback), _) => Result::IO_ERROR,
            // The C library has no size limit. An oversized snapshot isn't damaged, so say so.
            (None, FormatError::ContinuationTooLong | FormatError::LimitExceeded) => {
                Result::LIMIT_EXCEEDED
            }
            (None, _) => Result::INVALID_VALUE,
        }
    }

    /// Read far enough to draw the terminal, and make a handle for it.
    fn read_terminal(
        &mut self,
    ) -> core::result::Result<(Terminal, LiveDecoder, Metadata), FormatError> {
        let limit = self.image_limit.map_or(DEFAULT_IMAGE_LIMIT, |v| {
            usize::try_from(v).unwrap_or(usize::MAX)
        });
        let options = DecodeOptions {
            max_continuation_bytes: self.max_continuation_bytes,
            kitty_storage_limit: Some(limit),
            compress_history: self.compress_history,
        };
        let (decoder, terminal, continuation) = LiveDecoder::ready(&mut self.source, options)?;
        let metadata = Metadata {
            history_rows: decoder.history_rows,
            images: decoder.image_count,
            pending_bytes: decoder.pending_bytes,
        };
        let mut handle = core::ptr::null_mut();
        // SAFETY: The out-pointer is a local. The handle is valid until it is freed.
        unsafe {
            install(&raw mut handle, terminal, self.allocator);
            let retain = match self.retain_continuation {
                true => self.max_continuation_bytes,
                false => 0,
            };
            if !wrapper(handle).is_some_and(|w| w.replay(&continuation, retain)) {
                ghostty_terminal_free(handle);
                return Err(FormatError::Invalid("continuation replay"));
            }
        }
        Ok((handle, decoder, metadata))
    }
}

/// Borrow a decoder.
///
/// # Safety
///
/// `decoder` must be null or a live handle, with no other call on it in progress.
unsafe fn state<'a>(decoder: SnapshotDecoder) -> Option<&'a mut State> {
    // SAFETY: Upheld by the caller.
    unsafe { decoder.cast::<State>().as_mut() }
}

/// Clear the out-pointer and borrow a decoder that has not started.
///
/// # Safety
///
/// As for [`state`]. `terminal` must be null or writable.
unsafe fn begin<'a>(decoder: SnapshotDecoder, terminal: *mut Terminal) -> Option<&'a mut State> {
    // SAFETY: Upheld by the caller.
    unsafe {
        terminal.as_mut().map(|out| *out = core::ptr::null_mut())?;
        state(decoder).filter(|s| matches!(s.phase, Phase::Configuring))
    }
}

pub unsafe extern "C" fn ghostty_snapshot_decoder_new(
    allocator: *const Allocator,
    decoder: *mut SnapshotDecoder,
    reader: Reader,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(out) = decoder.as_mut() else {
            return Result::INVALID_VALUE;
        };
        *out = core::ptr::null_mut();
        if reader.read.is_none() {
            return Result::INVALID_VALUE;
        }
        new_handle(out, State::new(Input::Callback(reader), allocator))
    }
}

pub unsafe extern "C" fn ghostty_snapshot_decoder_new_buf(
    allocator: *const Allocator,
    decoder: *mut SnapshotDecoder,
    ptr: *const u8,
    len: usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(out) = decoder.as_mut() else {
            return Result::INVALID_VALUE;
        };
        *out = core::ptr::null_mut();
        let ptr = match (ptr.is_null(), len) {
            (false, _) => ptr,
            (true, 0) => core::ptr::NonNull::dangling().as_ptr(),
            (true, _) => return Result::INVALID_VALUE,
        };
        new_handle(out, State::new(Input::Buffer(ptr, len), allocator))
    }
}

pub unsafe extern "C" fn ghostty_snapshot_decoder_free(decoder: SnapshotDecoder) {
    // SAFETY: Upheld by the caller. A freed terminal has detached the decoder.
    unsafe {
        if let Some(State {
            phase: Phase::History { terminal, .. },
            ..
        }) = state(decoder)
            && let Some(w) = wrapper(*terminal)
        {
            w.decoders.borrow_mut().remove(&decoder.cast());
        }
        free_handle::<State, _>(decoder);
    }
}

pub unsafe extern "C" fn ghostty_snapshot_decoder_set(
    decoder: SnapshotDecoder,
    option: SnapshotDecoderOption::Type,
    value: *const c_void,
) -> Result::Type {
    use SnapshotDecoderOption as O;
    // An unknown option is reported first, so that callers can check for one at any time.
    match option {
        O::MAX_CONTINUATION_BYTES
        | O::RETAIN_CONTINUATION
        | O::COMPRESS_HISTORY
        | O::KITTY_IMAGE_STORAGE_LIMIT => {}
        O::INVALID => return Result::INVALID_VALUE,
        _ => return Result::UNSUPPORTED,
    }
    // SAFETY: Upheld by the caller. Each option documents the type its value points to.
    unsafe {
        let Some(s) = state(decoder).filter(|s| matches!(s.phase, Phase::Configuring)) else {
            return Result::INVALID_VALUE;
        };
        match option {
            O::MAX_CONTINUATION_BYTES => {
                s.max_continuation_bytes =
                    setting(value).unwrap_or_else(Protocol::max_default_bytes);
            }
            O::RETAIN_CONTINUATION => s.retain_continuation = setting(value).unwrap_or(false),
            O::COMPRESS_HISTORY => s.compress_history = setting(value).unwrap_or(false),
            _ => s.image_limit = setting(value),
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_snapshot_decoder_ready(
    decoder: SnapshotDecoder,
    terminal: *mut Terminal,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(s) = begin(decoder, terminal) else {
            return Result::INVALID_VALUE;
        };
        match s.read_terminal() {
            Ok((handle, live, metadata)) => {
                s.phase = Phase::History {
                    terminal: handle,
                    decoder: live,
                    metadata,
                    progress: None,
                };
                if let Some(w) = wrapper(handle) {
                    w.decoders.borrow_mut().insert(decoder.cast());
                }
                terminal.write(handle);
                Result::SUCCESS
            }
            Err(error) => {
                s.phase = Phase::Failed(None);
                s.error(error)
            }
        }
    }
}

pub unsafe extern "C" fn ghostty_snapshot_decoder_next(decoder: SnapshotDecoder) -> Result::Type {
    // SAFETY: Upheld by the caller, who also has exclusive access to the terminal.
    unsafe {
        let Some(s) = state(decoder) else {
            return Result::INVALID_VALUE;
        };
        let (w, live, metadata, progress) = match &mut s.phase {
            Phase::Finished(_) => return Result::NO_VALUE,
            Phase::History {
                terminal,
                decoder,
                metadata,
                progress,
            } => match wrapper(*terminal) {
                Some(w) => (w, decoder, *metadata, progress),
                None => return Result::INVALID_VALUE,
            },
            _ => return Result::INVALID_VALUE,
        };
        *progress = None;
        let (phase, result) = match live.advance(&mut s.source, &mut w.handler().terminal) {
            Ok(Some(done)) => {
                *progress = Some(done);
                return Result::SUCCESS;
            }
            Ok(None) => (Phase::Finished(metadata), Result::NO_VALUE),
            Err(error) => (Phase::Failed(Some(metadata)), s.error(error)),
        };
        w.decoders.borrow_mut().remove(&decoder.cast());
        s.phase = phase;
        result
    }
}

pub unsafe extern "C" fn ghostty_snapshot_decoder_decode(
    decoder: SnapshotDecoder,
    terminal: *mut Terminal,
) -> Result::Type {
    // SAFETY: Upheld by the caller. The new terminal isn't shared until it is complete.
    unsafe {
        let Some(s) = begin(decoder, terminal) else {
            return Result::INVALID_VALUE;
        };
        let (handle, mut live, metadata) = match s.read_terminal() {
            Ok(ready) => ready,
            Err(error) => {
                s.phase = Phase::Failed(None);
                return s.error(error);
            }
        };
        loop {
            let Some(w) = wrapper(handle) else {
                return Result::INVALID_VALUE;
            };
            match live.advance(&mut s.source, &mut w.handler().terminal) {
                Ok(Some(_)) => {}
                Ok(None) => break,
                Err(error) => {
                    ghostty_terminal_free(handle);
                    s.phase = Phase::Failed(Some(metadata));
                    return s.error(error);
                }
            }
        }
        s.phase = Phase::Finished(metadata);
        terminal.write(handle);
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_snapshot_decoder_get(
    decoder: SnapshotDecoder,
    data: SnapshotDecoderData::Type,
    out: *mut c_void,
) -> Result::Type {
    use SnapshotDecoderData as D;
    use SnapshotDecoderProgressKind as Kind;
    if !(D::INVALID..=D::KITTY_PENDING_BYTES_ALTERNATE).contains(&data) {
        return Result::UNSUPPORTED;
    }
    if out.is_null() || data == D::INVALID {
        return Result::INVALID_VALUE;
    }
    // SAFETY: Upheld by the caller.
    let Some(s) = (unsafe { state(decoder) }) else {
        return Result::INVALID_VALUE;
    };
    // SAFETY: Each key documents the type its out-pointer has.
    unsafe {
        match data {
            D::MAX_CONTINUATION_BYTES
            | D::SOURCE_OFFSET
            | D::RETAIN_CONTINUATION
            | D::COMPRESS_HISTORY
            | D::KITTY_IMAGE_STORAGE_LIMIT => {
                if matches!(s.phase, Phase::Failed(_)) {
                    return Result::NO_VALUE;
                }
                match data {
                    D::MAX_CONTINUATION_BYTES => put(out, s.max_continuation_bytes),
                    D::SOURCE_OFFSET => put(out, s.source.offset),
                    D::RETAIN_CONTINUATION => put(out, s.retain_continuation),
                    D::COMPRESS_HISTORY => put(out, s.compress_history),
                    _ => put(out, s.image_limit.unwrap_or(DEFAULT_IMAGE_LIMIT as u64)),
                }
            }
            D::HISTORY_ROWS_PRIMARY
            | D::HISTORY_ROWS_ALTERNATE
            | D::KITTY_IMAGES_PRIMARY
            | D::KITTY_IMAGES_ALTERNATE
            | D::KITTY_PENDING_BYTES_PRIMARY
            | D::KITTY_PENDING_BYTES_ALTERNATE => {
                let i = usize::from(matches!(
                    data,
                    D::HISTORY_ROWS_ALTERNATE
                        | D::KITTY_IMAGES_ALTERNATE
                        | D::KITTY_PENDING_BYTES_ALTERNATE
                ));
                let Some((metadata, rows)) = s
                    .metadata()
                    .and_then(|m| m.history_rows[i].map(|rows| (m, rows)))
                else {
                    return Result::NO_VALUE;
                };
                match data {
                    D::HISTORY_ROWS_PRIMARY | D::HISTORY_ROWS_ALTERNATE => put(out, rows),
                    D::KITTY_IMAGES_PRIMARY | D::KITTY_IMAGES_ALTERNATE => {
                        put(out, metadata.images[i] as u32)
                    }
                    _ => put(out, metadata.pending_bytes[i] as u64),
                }
            }
            _ => {
                let Phase::History {
                    progress: Some(progress),
                    ..
                } = s.phase
                else {
                    return Result::NO_VALUE;
                };
                match (data, progress) {
                    (
                        D::PROGRESS_SCREEN,
                        LiveProgress::Page { key, .. } | LiveProgress::Image { key, .. },
                    ) => put::<TerminalScreen::Type>(out, key.into()),
                    (D::PROGRESS_KIND, LiveProgress::Page { .. }) => put(out, Kind::PAGE),
                    (D::PROGRESS_KIND, LiveProgress::Image { .. }) => put(out, Kind::IMAGE),
                    (D::PROGRESS_ROWS, LiveProgress::Page { rows, .. }) => put(out, rows),
                    (D::PROGRESS_REMAINING, LiveProgress::Page { remaining, .. }) => {
                        put(out, remaining)
                    }
                    (D::PROGRESS_IMAGE_ID, LiveProgress::Image { image_id, .. }) => {
                        put(out, image_id)
                    }
                    (D::PROGRESS_IMAGE_FRAME, LiveProgress::Image { frame, .. }) => put(out, frame),
                    (D::PROGRESS_IMAGE_BYTES, LiveProgress::Image { bytes, .. }) => put(out, bytes),
                    _ => Result::NO_VALUE,
                }
            }
        }
    }
}

pub unsafe extern "C" fn ghostty_snapshot_decoder_get_multi(
    decoder: SnapshotDecoder,
    count: usize,
    keys: *const SnapshotDecoderData::Type,
    values: *mut *mut c_void,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        if let Some(written) = out_written.as_mut() {
            *written = 0;
        }
        get_multi(count, keys, values, out_written, |key, out| {
            ghostty_snapshot_decoder_get(decoder, key, out)
        })
    }
}

/// The input since the last point the parser can start from.
///
/// # Safety
///
/// `terminal` must be null or a live handle.
unsafe fn continuation(terminal: Terminal) -> core::result::Result<Vec<u8>, Result::Type> {
    // SAFETY: Upheld by the caller.
    let stream = unsafe { wrapper(terminal) }.and_then(|w| w.idle_stream());
    stream
        .and_then(|stream| stream.continuation().ok())
        .ok_or(Result::INVALID_VALUE)
}

/// # Safety
///
/// `terminal` must be null or a live handle.
unsafe fn encode(terminal: Terminal) -> core::result::Result<Vec<u8>, Result::Type> {
    // SAFETY: Upheld by the caller.
    let stream = unsafe { wrapper(terminal) }.and_then(|w| w.idle_stream());
    let stream = stream.ok_or(Result::INVALID_VALUE)?;
    Snapshot::capture_stream(stream)
        .and_then(|snapshot| snapshot.encode())
        .map_err(|error| match error {
            FormatError::LimitExceeded => Result::LIMIT_EXCEEDED,
            _ => Result::INVALID_VALUE,
        })
}

type Export = unsafe fn(Terminal) -> core::result::Result<Vec<u8>, Result::Type>;

/// # Safety
///
/// `terminal` must be null or a live handle, and `writer` hold a valid callback or none.
unsafe fn to_writer(export: Export, terminal: Terminal, writer: Writer) -> Result::Type {
    if writer.write.is_none() {
        return Result::INVALID_VALUE;
    }
    // SAFETY: Upheld by the caller.
    unsafe {
        match export(terminal) {
            Ok(bytes) => write_all(&bytes, writer),
            Err(result) => result,
        }
    }
}

/// # Safety
///
/// `terminal` must be null or a live handle, and the rest as for [`support::fill`].
unsafe fn to_buf(
    export: Export,
    terminal: Terminal,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(written) = out_written.as_mut() else {
            return Result::INVALID_VALUE;
        };
        *written = 0;
        if buf.is_null() && buf_len != 0 {
            return Result::INVALID_VALUE;
        }
        match export(terminal) {
            Ok(bytes) => support::fill(&bytes, buf, buf_len, out_written),
            Err(result) => result,
        }
    }
}

/// # Safety
///
/// `terminal` must be null or a live handle, and the rest as for [`fill_alloc`].
unsafe fn to_alloc(
    export: Export,
    terminal: Terminal,
    allocator: *const Allocator,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(ptr), Some(len)) = (out_ptr.as_mut(), out_len.as_mut()) else {
            return Result::INVALID_VALUE;
        };
        *ptr = core::ptr::null_mut();
        *len = 0;
        match export(terminal) {
            Ok(bytes) if bytes.is_empty() => Result::SUCCESS,
            Ok(bytes) => fill_alloc(&bytes, allocator, out_ptr, out_len),
            Err(result) => result,
        }
    }
}

pub unsafe extern "C" fn ghostty_snapshot_encode(
    terminal: Terminal,
    writer: Writer,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe { to_writer(encode, terminal, writer) }
}

pub unsafe extern "C" fn ghostty_snapshot_encode_buf(
    terminal: Terminal,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe { to_buf(encode, terminal, buf, buf_len, out_written) }
}

pub unsafe extern "C" fn ghostty_snapshot_encode_alloc(
    terminal: Terminal,
    allocator: *const Allocator,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe { to_alloc(encode, terminal, allocator, out_ptr, out_len) }
}

pub unsafe extern "C" fn ghostty_terminal_continuation_write(
    terminal: Terminal,
    writer: Writer,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe { to_writer(continuation, terminal, writer) }
}

pub unsafe extern "C" fn ghostty_terminal_continuation_buf(
    terminal: Terminal,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe { to_buf(continuation, terminal, buf, buf_len, out_written) }
}

pub unsafe extern "C" fn ghostty_terminal_continuation_alloc(
    terminal: Terminal,
    allocator: *const Allocator,
    out_ptr: *mut *mut u8,
    out_len: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe { to_alloc(continuation, terminal, allocator, out_ptr, out_len) }
}
