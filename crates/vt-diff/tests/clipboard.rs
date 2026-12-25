//! Compare OSC 52, OSC 5522 and pasting with libghostty-vt.
//!
//! These need callbacks that answer, so they run apart from the other cases, which check what
//! happens without any. Both engines get the same script, the same fixed answers and the same
//! "random" bytes. Compared are every field of every request, and the bytes sent to the program.
//! Rust sends the reply to a read after the callback returns and libghostty-vt sends it from
//! inside the callback, so the two are recorded apart. All clipboard data here is made up.

#![cfg(feature = "reference")]

use std::cell::Cell;
use std::ffi::{c_int, c_void};
use std::ptr::null;
use std::sync::{Arc, Mutex, Once};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use qwertty_term_vt::clipboard::{
    ClipboardRead, ClipboardWrite, Content, Location, ReadReply, WriteReply,
};
use qwertty_term_vt::paste::{PasteContents, PasteError, PasteRequest, PasteSource, ReadFailed};
use qwertty_term_vt::random::{EntropyUnavailable, set_random_source};
use qwertty_term_vt::stream::{EffectKind, Effects, Stream, TerminalHandler};
use qwertty_term_vt::terminal::{Options, Terminal};
use vt_diff::encode_escaped_stream;
use vt_diff::ffi::{self, GhosttyClipboardContent, GhosttyString};
use vt_diff::suites::in_parallel;

type Owned = Vec<(String, Vec<u8>)>;

/// The C result codes: 0 is success.
const SUCCESS: c_int = 0;
const READ_RESULTS: c_int = 5;
const WRITE_RESULTS: c_int = 6;

#[derive(Clone, Debug, Default)]
struct ReadAnswer {
    result: c_int,
    contents: Owned,
    available: Vec<String>,
    remember: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct WriteAnswer {
    result: c_int,
    remember: bool,
}

#[derive(Clone, Copy, Debug)]
enum Reader {
    /// Contents already in memory.
    Memory,
    /// A reader that gives the data in pieces of this size.
    Pieces(usize),
    /// A reader that gives some of the data and then fails.
    Fails,
}

#[derive(Clone, Debug)]
struct Paste {
    /// `None` is text that isn't from a clipboard.
    location: Option<Location>,
    contents: Owned,
    allow_unsafe: bool,
    reader: Reader,
}

#[derive(Clone, Debug)]
enum Step {
    Feed(Vec<u8>),
    /// Answer every read with these, in order. None means no reply.
    Reads(Vec<ReadAnswer>),
    Writes(Option<WriteAnswer>),
    /// Which callbacks are installed.
    Support {
        read: bool,
        write: bool,
        pty: bool,
    },
    Limit(Option<usize>),
    Entropy(bool),
    Paste(Paste),
}

/// What one engine asked and said.
#[derive(Default)]
struct Host {
    reads: Vec<ReadAnswer>,
    write: Option<WriteAnswer>,
    support: (bool, bool, bool),
    /// Requests, and the results of pastes.
    log: Vec<String>,
    pty: Vec<Vec<u8>>,
}

/// What one step did: the requests, the bytes for the program, and the sizes they came in.
#[derive(Debug, Default, PartialEq)]
struct Seen {
    log: Vec<String>,
    pty: String,
    /// Only for a paste, which sends long text in pieces.
    pieces: Vec<usize>,
}

impl Host {
    fn take(&mut self, step: &Step) -> Seen {
        let pty = std::mem::take(&mut self.pty);
        Seen {
            log: std::mem::take(&mut self.log),
            pieces: match step {
                Step::Paste(_) => pty.iter().map(Vec::len).collect(),
                _ => Vec::new(),
            },
            pty: encode_escaped_stream(&pty.concat()),
        }
    }

    fn asked_to_write<'a>(
        &mut self,
        location: c_int,
        contents: impl Iterator<Item = (&'a [u8], &'a [u8])>,
        rest: (&[u8], bool, bool),
    ) {
        let contents: Vec<_> = contents
            .map(|(mime, data)| {
                format!("{} {:?}", mime.escape_ascii(), encode_escaped_stream(data))
            })
            .collect();
        let (name, granted, can_remember) = rest;
        self.log.push(format!(
            "write to {location} {contents:?} name={} granted={granted} can_remember={can_remember}",
            name.escape_ascii()
        ));
    }

    fn asked_to_read<'a>(
        &mut self,
        location: c_int,
        mimes: impl Iterator<Item = &'a [u8]>,
        list: bool,
        rest: (&[u8], bool, bool),
    ) {
        let mimes: Vec<_> = mimes.map(|m| m.escape_ascii().to_string()).collect();
        let (name, granted, can_remember) = rest;
        self.log.push(format!(
            "read from {location} {mimes:?} list={list} name={} granted={granted} can_remember={can_remember}",
            name.escape_ascii()
        ));
    }
}

thread_local! {
    /// The next "random" byte, or `None` if there is no source.
    static RANDOM: Cell<Option<u8>> = const { Cell::new(Some(0)) };
}

/// Every byte value in turn, so that the values a password can't use come up too.
fn random(buffer: &mut [u8]) -> bool {
    let Some(mut next) = RANDOM.get() else {
        return false;
    };
    for byte in buffer {
        *byte = next;
        next = next.wrapping_add(37);
    }
    RANDOM.set(Some(next));
    true
}

fn use_fixed_random_bytes() {
    unsafe extern "C" fn fill(_: *mut c_void, buffer: *mut u8, len: usize) -> bool {
        // SAFETY: the library passes a buffer of `len` bytes. It may be uninitialized, so it is
        // cleared before a reference to it is made.
        random(unsafe {
            buffer.write_bytes(0, len);
            std::slice::from_raw_parts_mut(buffer, len)
        })
    }
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        set_random_source(Some(|buffer| {
            random(buffer).then_some(()).ok_or(EntropyUnavailable)
        }));
        // SAFETY: the option takes a function of this type, which lives forever.
        let result = unsafe {
            ffi::ghostty_sys_set(ffi::GHOSTTY_SYS_OPT_RANDOM_SECURE, fill as *const c_void)
        };
        assert_eq!(result, ffi::GHOSTTY_SUCCESS);
    });
}

const fn code(location: Location) -> c_int {
    match location {
        Location::Standard => 0,
        Location::Selection => 1,
        Location::Primary => 2,
    }
}

// --- Rust ---

struct Listener(Arc<Mutex<Host>>);

impl Effects for Listener {
    fn supports(&self, kind: EffectKind) -> bool {
        let (read, write, pty) = self.0.lock().unwrap().support;
        match kind {
            EffectKind::ClipboardRead => read,
            EffectKind::ClipboardWrite => write,
            EffectKind::WritePty => pty,
            _ => false,
        }
    }

    fn write_pty(&mut self, _: &mut TerminalHandler, bytes: &[u8]) {
        self.0.lock().unwrap().pty.push(bytes.to_vec());
    }

    fn clipboard_write(
        &mut self,
        _: &mut TerminalHandler,
        write: &ClipboardWrite<'_>,
    ) -> Option<WriteReply> {
        let mut host = self.0.lock().unwrap();
        host.asked_to_write(
            code(write.location),
            write.contents.iter().map(|c| (c.mime, c.data)),
            (write.name.as_bytes(), write.granted, write.can_remember),
        );
        host.write.map(|answer| match answer.result {
            SUCCESS => WriteReply::Success {
                remember: answer.remember,
            },
            1 => WriteReply::Denied,
            2 => WriteReply::Unsupported,
            3 => WriteReply::Busy,
            4 => WriteReply::InvalidData,
            _ => WriteReply::IoError,
        })
    }

    fn clipboard_read(
        &mut self,
        _: &mut TerminalHandler,
        read: &ClipboardRead<'_>,
        reply: &mut dyn FnMut(ReadReply<'_>),
    ) {
        let mut host = self.0.lock().unwrap();
        host.asked_to_read(
            code(read.location),
            read.mimes.iter().map(|m| m.as_bytes()),
            read.list,
            (read.name.as_bytes(), read.granted, read.can_remember),
        );
        for answer in &host.reads {
            let contents = borrowed(&answer.contents);
            let available: Vec<_> = answer.available.iter().map(|m| m.as_bytes()).collect();
            reply(match answer.result {
                SUCCESS => ReadReply::Success {
                    contents: &contents,
                    available: &available,
                    remember: answer.remember,
                },
                1 => ReadReply::Denied,
                2 => ReadReply::Unsupported,
                3 => ReadReply::Busy,
                _ => ReadReply::IoError,
            });
        }
    }
}

fn borrowed(contents: &Owned) -> Vec<Content<'_>> {
    contents
        .iter()
        .map(|(mime, data)| Content {
            mime: mime.as_bytes(),
            data,
        })
        .collect()
}

fn paste_rust(handler: &mut TerminalHandler, paste: &Paste) -> Result<bool, c_int> {
    let memory = borrowed(&paste.contents);
    let mimes: Vec<_> = memory.iter().map(|c| c.mime).collect();
    let mut read = |_: &mut TerminalHandler, mime: &[u8], out: &mut Vec<u8>| {
        let data = memory.iter().find(|c| c.mime == mime).ok_or(ReadFailed)?;
        out.extend_from_slice(data.data);
        match paste.reader {
            Reader::Fails => Err(ReadFailed),
            _ => Ok(()),
        }
    };
    let contents = match paste.reader {
        Reader::Memory => PasteContents::Memory(&memory),
        _ => PasteContents::Reader {
            mimes: &mimes,
            read: &mut read,
        },
    };
    handler
        .paste(PasteRequest {
            source: paste
                .location
                .map_or(PasteSource::Text, PasteSource::Clipboard),
            contents,
            allow_unsafe: paste.allow_unsafe,
        })
        .map_err(|error| match error {
            PasteError::NoWritePty => ffi::GHOSTTY_INVALID_VALUE,
            PasteError::Unsafe => ffi::GHOSTTY_REJECTED,
            PasteError::ReadFailed | PasteError::EntropyUnavailable => ffi::GHOSTTY_IO_ERROR,
        })
}

fn run_rust(steps: &[Step]) -> Vec<Seen> {
    let host = Arc::new(Mutex::new(Host::default()));
    let mut handler = TerminalHandler::new(
        Terminal::new(Options {
            cols: 80,
            rows: 24,
            ..Default::default()
        })
        .unwrap(),
    );
    handler.set_effects(Box::new(Listener(host.clone())));
    let mut stream = Stream::new(handler);
    let step = |step: &Step| {
        match step {
            Step::Feed(bytes) => stream.feed(bytes),
            Step::Limit(limit) => stream.handler.set_clipboard_write_max_bytes(*limit),
            Step::Paste(paste) => {
                let result = paste_rust(&mut stream.handler, paste);
                host.lock().unwrap().log.push(format!("pasted {result:?}"));
            }
            Step::Entropy(on) => RANDOM.set(on.then_some(0)),
            Step::Support { read, write, pty } => {
                host.lock().unwrap().support = (*read, *write, *pty);
                // Without this callback, libghostty has nowhere to write. This engine would queue
                // the bytes unless told otherwise.
                stream.handler.set_write_pty_enabled(*pty);
            }
            Step::Reads(answers) => host.lock().unwrap().reads = answers.clone(),
            Step::Writes(answer) => host.lock().unwrap().write = *answer,
        }
        host.lock().unwrap().take(step)
    };
    steps.iter().map(step).collect()
}

// --- libghostty-vt ---

/// # Safety
///
/// `string` must be empty or point to `len` bytes that outlive `'a`.
unsafe fn slice<'a>(string: GhosttyString) -> &'a [u8] {
    if string.len == 0 {
        return &[];
    }
    // SAFETY: as above.
    unsafe { std::slice::from_raw_parts(string.ptr, string.len) }
}

/// # Safety
///
/// `items` must point to `len` items that outlive `'a`, unless `len` is zero.
unsafe fn items<'a, T>(items: *const T, len: usize) -> &'a [T] {
    if len == 0 {
        return &[];
    }
    // SAFETY: as above.
    unsafe { std::slice::from_raw_parts(items, len) }
}

fn string(bytes: &[u8]) -> GhosttyString {
    GhosttyString {
        ptr: bytes.as_ptr(),
        len: bytes.len(),
    }
}

/// The callbacks. Each gets the `Host` that `run_reference` owns for longer than the terminal,
/// and which nothing else borrows while the library runs. Requests are valid during the call.
mod callbacks {
    use super::*;

    pub unsafe extern "C" fn write_pty(
        _: ffi::GhosttyTerminal,
        host: *mut c_void,
        data: *const u8,
        len: usize,
    ) {
        // SAFETY: see the module.
        unsafe {
            (*host.cast::<Host>()).pty.push(items(data, len).to_vec());
        }
    }

    pub unsafe extern "C" fn clipboard_write(
        _: ffi::GhosttyTerminal,
        host: *mut c_void,
        request: *const ffi::GhosttyClipboardWrite,
    ) {
        // SAFETY: see the module.
        unsafe {
            let write = &*request;
            let host = &mut *host.cast::<Host>();
            host.asked_to_write(
                write.location,
                items(write.contents, write.contents_len)
                    .iter()
                    .map(|c| (slice(c.mime), slice(c.data))),
                (slice(write.name), write.granted, write.can_remember),
            );
            if let Some(answer) = host.write {
                let reply = ffi::GhosttyClipboardWriteReply {
                    size: size_of::<ffi::GhosttyClipboardWriteReply>(),
                    result: answer.result,
                    remember: answer.remember,
                };
                (write.reply)(request, &reply);
            }
        }
    }

    pub unsafe extern "C" fn clipboard_read(
        _: ffi::GhosttyTerminal,
        host: *mut c_void,
        request: *const ffi::GhosttyClipboardRead,
    ) {
        // SAFETY: see the module. A reply calls `write_pty`, so no borrow of the host is held.
        unsafe {
            let read = &*request;
            let answers = {
                let host = &mut *host.cast::<Host>();
                host.asked_to_read(
                    read.location,
                    items(read.mimes, read.mimes_len).iter().map(|m| slice(*m)),
                    read.list,
                    (slice(read.name), read.granted, read.can_remember),
                );
                host.reads.clone()
            };
            for answer in &answers {
                let contents: Vec<_> = answer
                    .contents
                    .iter()
                    .map(|(mime, data)| GhosttyClipboardContent {
                        mime: string(mime.as_bytes()),
                        data: string(data),
                    })
                    .collect();
                let available: Vec<_> = answer
                    .available
                    .iter()
                    .map(|m| string(m.as_bytes()))
                    .collect();
                let reply = ffi::GhosttyClipboardReadReply {
                    size: size_of::<ffi::GhosttyClipboardReadReply>(),
                    result: answer.result,
                    contents: contents.as_ptr(),
                    contents_len: contents.len(),
                    available: available.as_ptr(),
                    available_len: available.len(),
                    remember: answer.remember,
                };
                (read.reply)(request, &reply);
            }
        }
    }

    pub unsafe extern "C" fn paste_reader(
        paste: *mut c_void,
        mime: GhosttyString,
        writer: ffi::GhosttyWriter,
    ) -> bool {
        // SAFETY: `paste_reference` passes a `Paste` that lives during the call.
        unsafe {
            let paste = &*paste.cast_const().cast::<Paste>();
            let mime = slice(mime);
            let Some((_, data)) = paste.contents.iter().find(|(m, _)| m.as_bytes() == mime) else {
                return false;
            };
            let size = match paste.reader {
                Reader::Pieces(size) => size,
                _ => usize::MAX,
            };
            data.chunks(size)
                .all(|piece| (writer.write)(writer.userdata, piece.as_ptr(), piece.len()))
                && !matches!(paste.reader, Reader::Fails)
        }
    }
}

/// # Safety
///
/// `value` must have the type that `option` names.
unsafe fn set(terminal: ffi::GhosttyTerminal, option: c_int, value: *const c_void) {
    // SAFETY: as above, and callers pass a live terminal.
    let result = unsafe { ffi::ghostty_terminal_set(terminal, option, value) };
    assert_eq!(result, ffi::GHOSTTY_SUCCESS, "option {option}");
}

fn paste_reference(terminal: ffi::GhosttyTerminal, paste: &Paste) -> Result<bool, c_int> {
    let mimes: Vec<_> = paste
        .contents
        .iter()
        .map(|(mime, _)| string(mime.as_bytes()))
        .collect();
    let request = ffi::GhosttyPaste {
        size: size_of::<ffi::GhosttyPaste>(),
        location: paste.location.map_or(0, code),
        source: c_int::from(paste.location.is_none()),
        mimes: mimes.as_ptr(),
        mimes_len: mimes.len(),
        reader: ffi::GhosttyMimeReader {
            read: callbacks::paste_reader,
            userdata: (&raw const *paste).cast_mut().cast(),
        },
        allow_unsafe: paste.allow_unsafe,
    };
    let mut pasted = false;
    // SAFETY: the terminal is live, and everything in the request outlives the call.
    match unsafe { ffi::ghostty_terminal_paste(terminal, &request, &mut pasted) } {
        ffi::GHOSTTY_SUCCESS => Ok(pasted),
        error => Err(error),
    }
}

fn run_reference(steps: &[Step]) -> Vec<Seen> {
    // Reached only through this pointer until the terminal is gone.
    let host = Box::into_raw(Box::<Host>::default());
    let mut terminal = std::ptr::null_mut();
    // SAFETY: the options get the types they name. `host` outlives the terminal, and is only
    // borrowed here while the library isn't running.
    unsafe {
        let result = ffi::ghostty_terminal_new(null(), &mut terminal, 80, 24);
        assert_eq!(result, ffi::GHOSTTY_SUCCESS);
        set(
            terminal,
            ffi::GHOSTTY_TERMINAL_OPT_USERDATA,
            host.cast_const().cast(),
        );
        let seen = steps
            .iter()
            .map(|step| {
                match step {
                    Step::Feed(bytes) => {
                        ffi::ghostty_terminal_vt_write(terminal, bytes.as_ptr(), bytes.len());
                    }
                    Step::Limit(limit) => set(
                        terminal,
                        ffi::GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE_MAX_BYTES,
                        limit.as_ref().map_or(null(), |n| (&raw const *n).cast()),
                    ),
                    Step::Paste(paste) => {
                        let result = paste_reference(terminal, paste);
                        (*host).log.push(format!("pasted {result:?}"));
                    }
                    Step::Entropy(on) => RANDOM.set(on.then_some(0)),
                    Step::Support { read, write, pty } => {
                        for (option, on, callback) in [
                            (
                                ffi::GHOSTTY_TERMINAL_OPT_CLIPBOARD_READ,
                                read,
                                callbacks::clipboard_read as *const c_void,
                            ),
                            (
                                ffi::GHOSTTY_TERMINAL_OPT_CLIPBOARD_WRITE,
                                write,
                                callbacks::clipboard_write as *const c_void,
                            ),
                            (
                                ffi::GHOSTTY_TERMINAL_OPT_WRITE_PTY,
                                pty,
                                callbacks::write_pty as *const c_void,
                            ),
                        ] {
                            set(terminal, option, if *on { callback } else { null() });
                        }
                    }
                    Step::Reads(answers) => (*host).reads.clone_from(answers),
                    Step::Writes(answer) => (*host).write = *answer,
                }
                (*host).take(step)
            })
            .collect();
        ffi::ghostty_terminal_free(terminal);
        drop(Box::from_raw(host));
        seen
    }
}

// --- comparing ---

/// How much a run exercised, to notice cases that do nothing.
#[derive(Default)]
struct Totals {
    requests: usize,
    replies: usize,
}

fn compare(name: &str, steps: &[Step]) -> Result<Totals, String> {
    use_fixed_random_bytes();
    let mut script = vec![Step::Entropy(true)];
    script.extend_from_slice(steps);
    // Shows whether a sequence was left open.
    script.push(Step::Feed(b"end\x1b[6n".to_vec()));
    let theirs = run_reference(&script);
    let ours = run_rust(&script);
    let mut totals = Totals::default();
    for (i, (theirs, ours)) in theirs.iter().zip(&ours).enumerate() {
        if theirs != ours {
            let from = i.saturating_sub(4);
            return Err(format!(
                "{name}, step {i}: {:#?}\n  reference {theirs:#?}\n  rust      {ours:#?}",
                &script[from..=i]
            ));
        }
        totals.requests += theirs.log.len();
        totals.replies += usize::from(!theirs.pty.is_empty());
    }
    Ok(totals)
}

fn report(results: Vec<Result<Totals, String>>) -> Totals {
    let count = results.len();
    let (mut totals, mut problems) = (Totals::default(), Vec::new());
    for result in results {
        match result {
            Ok(one) => {
                totals.requests += one.requests;
                totals.replies += one.replies;
            }
            Err(problem) => problems.push(problem),
        }
    }
    assert!(
        problems.is_empty(),
        "{} of {count} scripts differ:\n{}",
        problems.len(),
        problems
            .iter()
            .take(4)
            .map(|p| format!("{p}\n"))
            .collect::<String>()
    );
    eprintln!(
        "{} requests and {} replies agree in {count} scripts",
        totals.requests, totals.replies
    );
    totals
}

// --- scripts ---

const TEXT: &str = "text/plain";
const HTML: &str = "text/html";
const ON: Step = Step::Support {
    read: true,
    write: true,
    pty: true,
};

fn b64(data: impl AsRef<[u8]>) -> String {
    STANDARD.encode(data)
}

fn feed(text: impl Into<Vec<u8>>) -> Step {
    Step::Feed(text.into())
}

/// An OSC 5522 packet with this metadata, which has no base64 in it yet.
fn packet(metadata: &str, payload: &str) -> Step {
    feed(format!("\x1b]5522;{metadata};{payload}\x1b\\"))
}

fn start(metadata: &str) -> Step {
    feed(format!("\x1b]5522;type=write{metadata}\x1b\\"))
}

fn data(mime: &str, payload: &str) -> Step {
    packet(&format!("type=wdata:mime={}", b64(mime)), payload)
}

fn alias(target: &str, names: &str) -> Step {
    packet(&format!("type=walias:mime={}", b64(target)), &b64(names))
}

fn commit() -> Step {
    feed("\x1b]5522;type=wdata\x1b\\")
}

fn read(metadata: &str, mimes: &str) -> Step {
    packet(&format!("type=read{metadata}"), &b64(mimes))
}

fn secret(name: &str, password: &str) -> String {
    format!(":name={}:pw={}", b64(name), b64(password))
}

fn owned(contents: &[(&str, &[u8])]) -> Owned {
    contents
        .iter()
        .map(|(mime, data)| (mime.to_string(), data.to_vec()))
        .collect()
}

fn reply(contents: &[(&str, &[u8])], available: &[&str], remember: bool) -> Step {
    Step::Reads(vec![ReadAnswer {
        result: SUCCESS,
        contents: owned(contents),
        available: available.iter().map(|m| m.to_string()).collect(),
        remember,
    }])
}

fn failure(result: c_int) -> Step {
    Step::Reads(vec![ReadAnswer {
        result,
        ..Default::default()
    }])
}

fn written(result: c_int, remember: bool) -> Step {
    Step::Writes(Some(WriteAnswer { result, remember }))
}

/// Bytes of every value.
fn long(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i * 7 + i / 251) as u8).collect()
}

#[test]
fn osc_52() {
    let mut steps = vec![ON];
    // Every way to answer, then no reply, then two replies.
    let answers = (0..READ_RESULTS)
        .map(|result| vec![(result, "made up")])
        .chain([
            vec![],
            vec![(0, "first"), (0, "second")],
            vec![(1, ""), (0, "late")],
        ]);
    for answers in answers {
        steps.push(Step::Reads(
            answers
                .into_iter()
                .map(|(result, text)| ReadAnswer {
                    result,
                    contents: owned(&[(TEXT, text.as_bytes())]),
                    ..Default::default()
                })
                .collect(),
        ));
        for kind in ["c", "s", "p", "0", "x", "", "cs", "q7"] {
            for end in ["\x1b\\", "\x07"] {
                steps.push(feed(format!("\x1b]52;{kind};?{end}")));
            }
        }
        steps.push(feed(b"\x1b]52;\xff;?\x07"));
    }
    // Which representation counts as text, and which comes first.
    for mime in [
        TEXT,
        "text/plain;charset=utf-8",
        "UTF8_STRING",
        "TEXT",
        "STRING",
        "Text/Plain",
        HTML,
    ] {
        steps.push(reply(
            &[(HTML, b"<b>"), (mime, b"one"), (TEXT, b"two")],
            &[],
            true,
        ));
        steps.push(feed("\x1b]52;c;?\x07"));
    }
    steps.push(reply(&[(TEXT, &long(9_000))], &[], false));
    steps.push(feed("\x1b]52;c;?\x07"));

    let payloads = [
        "aGVsbG8=",
        "aGVsbG8",
        "aGVsbG8==",
        "aGk=",
        "aGk",
        "aG",
        "a",
        "",
        "!!!!",
        "aGVs\nbG8=",
        "aGVs bG8=",
        "/+8=",
        "_-8=",
        "=",
        "====",
        "aGk=aGk=",
        "??",
        "? ",
    ];
    for result in 0..WRITE_RESULTS {
        steps.push(written(result, result == 0));
        for kind in ["c", "s", "p", "0", "x", "", "cs"] {
            for payload in payloads {
                steps.push(feed(format!("\x1b]52;{kind};{payload}\x07")));
            }
        }
    }
    steps.push(feed(b"\x1b]52;\xff;aGk=\x07"));
    steps.push(Step::Writes(None));
    steps.push(feed(
        "\x1b]52;c;aGk=\x1b\\\x1b]52;c\x07\x1b]52\x07\x1b]52;;\x07",
    ));
    steps.push(feed(format!("\x1b]52;c;{}\x07", b64(long(200_000)))));
    for (read, write, pty) in [
        (false, true, true),
        (true, false, true),
        (true, true, false),
    ] {
        steps.push(Step::Support { read, write, pty });
        steps.push(feed("\x1b]52;c;aGk=\x07\x1b]52;c;?\x07"));
    }
    report(vec![compare("osc 52", &steps)]);
}

#[test]
fn kitty_reads() {
    let mut steps = vec![ON];
    let everything: [(&str, &[u8]); 3] = [
        (TEXT, b"plain"),
        (HTML, b"<b>"),
        ("image/png", &[0, 255, 27]),
    ];
    let names = [TEXT, HTML, "image/png", "a/b c", ""];
    steps.push(reply(&everything, &names, false));
    let long_id = format!(":id={}", "i".repeat(600));
    let long_name = format!(":name={}", b64("n".repeat(257)));
    let long_mime = format!(":mime={}", b64("m".repeat(257)));
    for metadata in [
        "",
        ":loc=primary",
        ":loc=other",
        ":id=abc",
        ":id=a b;c",
        ":id=a!@#$%^&*()_+-.z~",
        ":id=é世",
        &long_id,
        ":id=1:id=2",
        ":name=!!",
        ":name=bWU=",
        ":name=bWU",
        &long_name,
        &long_mime,
        ":name=//8=",
        ":pw=//8=",
        ":other=1",
        ":broken",
        ":",
        ":status=OK",
        ":type=write",
        ":loc=primary:loc=",
        ":mime=dGV4dC9wbGFpbg==",
    ] {
        steps.push(read(metadata, TEXT));
        steps.push(feed(format!(
            "\x1b]5522;type=read{metadata};{}\x07",
            b64(".")
        )));
    }
    for mimes in [
        ".",
        "text/html text/plain",
        "text/plain text/plain",
        ". text/html",
        "text/html .",
        "a b c d image/png",
        "image/png a b c text/plain",
        ". a b text/html image/png text/plain",
        "  text/plain   text/html ",
        "text/plain\ttext/html",
        "missing/type",
        "",
        " ",
        "text/pläin",
        "TEXT/plain",
        "text/plain\0",
    ] {
        steps.push(read(":id=m", mimes));
    }
    // Payloads that aren't base64 text, and none at all.
    for payload in ["", "!!!", "dGV4dC9wbGFpbg", "//8=", "Lg", "Lg==Lg=="] {
        steps.push(packet("type=read:id=p", payload));
    }
    steps.push(feed("\x1b]5522;type=read\x07\x1b]5522;type=read;\x07\x1b]5522;\x07\x1b]5522\x07\x1b]5522;type=\x07"));
    // Data around the size of one packet.
    for len in [0, 1, 4095, 4096, 4097, 8192, 12_300] {
        steps.push(reply(&[(TEXT, &long(len))], &[TEXT], false));
        steps.push(read(":id=long:loc=primary", ". text/plain"));
    }
    // More types than are listed, and long ones.
    let many: Vec<_> = (0..400)
        .map(|i| format!("type/{i}{}", "x".repeat(i)))
        .collect();
    let many: Vec<_> = many.iter().map(String::as_str).collect();
    for count in [1, 63, 64, 65, 255, 256, 257, 400] {
        steps.push(reply(&[], &many[..count], false));
        steps.push(read("", "."));
    }
    for result in 0..READ_RESULTS {
        steps.push(failure(result));
        steps.push(read(":id=e", "text/plain"));
        steps.push(read(":id=e:loc=primary", ". text/plain"));
    }
    let ok = |text: &str| ReadAnswer {
        contents: owned(&[(TEXT, text.as_bytes())]),
        ..Default::default()
    };
    let denied = ReadAnswer {
        result: 1,
        ..Default::default()
    };
    for answers in [vec![], vec![ok("one"), ok("two")], vec![denied, ok("late")]] {
        steps.push(Step::Reads(answers));
        steps.push(read(":id=r", ". text/plain"));
    }
    for (read_, pty) in [(false, true), (true, false), (false, false)] {
        steps.push(Step::Support {
            read: read_,
            write: true,
            pty,
        });
        steps.push(read(":id=s:loc=primary", ". text/plain"));
    }
    report(vec![compare("kitty reads", &steps)]);
}

#[test]
fn kitty_writes() {
    let mut steps = vec![ON, written(SUCCESS, false)];
    let mut write = |metadata: &str, packets: &[Step]| {
        steps.push(start(metadata));
        steps.extend_from_slice(packets);
        steps.push(commit());
        // A second end has nothing to end.
        steps.push(commit());
    };
    let text = b64(long(100));
    for size in 1..=text.len() {
        let packets: Vec<_> = text
            .as_bytes()
            .chunks(size)
            .map(|c| data(TEXT, std::str::from_utf8(c).unwrap()))
            .collect();
        write(":id=split", &packets);
    }
    for payloads in [
        &["aGk="][..],
        &["aGk"],
        &["aGk=", "aGk="],
        &["aGk", "aGk="],
        &["aG", "k=", "aGk="],
        &["aGk", "=", "aGk="],
        &["aGk=aGk="],
        &["aGk=="],
        &["aG=", "="],
        &["aG", "=="],
        &["====", ""],
        &["", ""],
        &["!"],
        &["aGk=", "!"],
        &["a", "G", "k", "="],
        &["aGl=", "aGk="],
        &["_-8="],
        &["aGk= "],
        &["aGk\n"],
    ] {
        let one: Vec<_> = payloads.iter().map(|p| data(TEXT, p)).collect();
        write(":id=pad", &one);
        let mut two = one;
        two.push(data(HTML, "PGI+"));
        write(":id=pad2", &two);
    }
    let (one, two, three) = (b64("one"), b64("two."), b64("three"));
    write("", &[]);
    write(":loc=primary", &[data(TEXT, &one)]);
    write(
        "",
        &[data(TEXT, &one), data(HTML, &two), data(TEXT, &three)],
    );
    write("", &[data(TEXT, &one), data(HTML, &two), data(TEXT, "")]);
    write("", &[data(TEXT, "")]);
    // Aliases: before the data, of aliases, in a circle, of nothing, and over a real type.
    write("", &[alias(TEXT, "A B  C"), data(TEXT, &one)]);
    write(
        "",
        &[
            data(TEXT, &one),
            alias(TEXT, "A"),
            alias("A", "B"),
            alias("B", "C"),
        ],
    );
    write(
        "",
        &[
            data(TEXT, &one),
            alias("B", "C"),
            alias("A", "B"),
            alias(TEXT, "A"),
        ],
    );
    write(
        "",
        &[
            data(TEXT, &one),
            alias("A", "B"),
            alias("B", "A"),
            alias("gone", "D"),
        ],
    );
    write(
        "",
        &[
            data(TEXT, &one),
            data(HTML, &two),
            alias(TEXT, HTML),
            alias(HTML, "E"),
        ],
    );
    write(
        "",
        &[
            data(TEXT, &one),
            alias(TEXT, "A"),
            data(HTML, &two),
            alias(HTML, "A"),
        ],
    );
    write(
        "",
        &[
            data(TEXT, &one),
            alias(TEXT, TEXT),
            alias(TEXT, ""),
            alias(TEXT, " . "),
        ],
    );
    write("", &[data(TEXT, "b25"), alias(TEXT, "A"), data(TEXT, "l")]);
    for len in [255, 256, 257] {
        let name = "n".repeat(len);
        write("", &[data(TEXT, &one), alias(TEXT, &format!("A {name} B"))]);
        write("", &[data(&name, &one)]);
        write("", &[data(TEXT, &one), alias(&name, "A")]);
    }
    for count in [63, 64, 65, 70] {
        let types: Vec<_> = (0..count)
            .map(|i| data(&format!("t/{i}"), &b64(format!("{i}"))))
            .collect();
        write(":id=types", &types);
        let mut again = types.clone();
        again.extend([
            data("t/3", &one),
            data("t/69", "!!"),
            data("t/69", &two),
            data("t/4", "b25l"),
        ]);
        write(":id=again", &again);
        let mut packets = vec![data(TEXT, &one), data(HTML, &two)];
        packets.extend((0..count).map(|i| alias(TEXT, &format!("a/{i}"))));
        packets.push(alias(HTML, "a/3 a/69 a/5"));
        write(":id=aliases", &packets);
        let names: Vec<_> = (0..count).map(|i| format!("a/{i}")).collect();
        write(
            ":id=at once",
            &[data(TEXT, &one), alias(TEXT, &names.join(" "))],
        );
    }
    // Packets that end a write, are ignored, or replace it.
    for bad in [
        packet("type=walias", &b64("A")),
        packet("type=walias:mime=", &b64("A")),
        packet("type=walias:mime=!!", &b64("A")),
        packet(&format!("type=walias:mime={}", b64(TEXT)), "!!"),
        packet(&format!("type=walias:mime={}", b64(TEXT)), "//8="),
        packet("type=wdata:mime=!!", &one),
        packet("type=wdata:mime=//8=", &one),
        packet("type=wdata:name=!!", &one),
        packet("type=wdata:pw=!!", &one),
        packet(&format!("type=wdata:pw={}", b64("p".repeat(129))), ""),
        packet("type=wdata:broken", &one),
        packet("type=other", &one),
        packet("type=wdata", &one),
        packet("type=read:name=!!", ""),
        packet("type=write:name=!!", ""),
        packet("type=write:id=new", ""),
        packet("type=write:id=new", "ignored"),
        read(":id=during", TEXT),
        feed("\x1b]52;c;aGk=\x07"),
        feed("\x1b[!p"),
        feed("\x1bc"),
        feed("\x1b]5522;type=wdata:mime="),
    ] {
        write(":id=old", &[data(TEXT, &one), bad, data(HTML, &two)]);
    }
    for limit in [Some(0), Some(1), Some(5), Some(6), Some(7), None] {
        let packets = [data(TEXT, &one), data(HTML, &one)];
        write(
            ":id=before",
            &[Step::Limit(limit), packets[0].clone(), packets[1].clone()],
        );
        write(":id=limit", &packets);
        write(
            ":id=limit",
            &[data(TEXT, &one), data(HTML, "!!"), data(TEXT, &two)],
        );
        write(
            ":id=reused",
            &[data(TEXT, &one), data(HTML, "eA=="), data(TEXT, &one)],
        );
    }
    for result in 0..WRITE_RESULTS {
        write(":id=result", &[written(result, false), data(TEXT, &one)]);
    }
    write(":id=none", &[Step::Writes(None), data(TEXT, &one)]);
    // Callbacks that go away or arrive during a write.
    let support = |write, pty| Step::Support {
        read: true,
        write,
        pty,
    };
    write(":id=gone", &[data(TEXT, &one), support(false, true)]);
    write(":id=never", &[data(TEXT, &one)]);
    write(":id=arrives", &[support(true, true), data(TEXT, &one)]);
    write(
        ":id=back",
        &[support(false, true), data(TEXT, &one), support(true, true)],
    );
    write(":id=silent", &[support(true, false), data(TEXT, &one)]);
    write(":id=error", &[support(true, true), data(TEXT, "!!")]);
    // The id and terminator of a reply come from different packets.
    write(
        ":id=first",
        &[feed(format!(
            "\x1b]5522;type=wdata:id=second:mime={};aGk=\x07",
            b64(TEXT)
        ))],
    );
    steps.push(start(":id=first"));
    steps.push(feed("\x1b]5522;type=wdata:id=second\x07"));
    report(vec![compare("kitty writes", &steps)]);
}

#[test]
fn passwords() {
    let mut steps = vec![
        ON,
        reply(&[(TEXT, b"made up")], &[TEXT], true),
        written(SUCCESS, true),
    ];
    let mut ask = |secret: &str| {
        steps.push(read(secret, TEXT));
        steps.push(read(secret, "."));
        steps.push(start(secret));
        steps.push(data(TEXT, "aGk="));
        steps.push(commit());
    };
    let password = |i: usize| secret("app", &format!("pw{i}"));
    // Asked twice, the second request is already granted.
    for i in 0..3 {
        ask(&password(i));
        ask(&password(i));
    }
    let nameless = format!(":pw={}", b64("pw0"));
    let other_name = secret("other", "pw0");
    for secret in [
        &nameless,
        &other_name,
        &secret("app", ""),
        &secret("", "pw0"),
    ] {
        ask(secret);
        ask(secret);
    }
    for len in [127, 128, 129, 200] {
        let secret = secret("app", &"p".repeat(len));
        ask(&secret);
        ask(&secret);
    }
    // Only so many are kept.
    for i in (0..40).chain([0, 5, 20, 39, 0, 1]) {
        ask(&password(i));
    }
    // Which are left, without adding any: the latest 32.
    steps.push(feed("\x1bc"));
    for i in 0..40 {
        steps.push(read(&password(i), TEXT));
    }
    steps.push(reply(&[(TEXT, b"made up")], &[TEXT], false));
    for i in 0..40 {
        steps.push(read(&password(i), TEXT));
    }
    steps.push(reply(&[(TEXT, b"made up")], &[TEXT], true));
    steps.push(feed("\x1b[!p"));
    steps.push(read(&password(39), TEXT));
    steps.push(feed("\x1bc"));
    steps.push(read(&password(39), TEXT));
    // One direction at a time, and an answer that isn't remembered or isn't a success.
    steps.push(feed("\x1bc"));
    let write = |i| [start(&password(i)), data(TEXT, "aGk="), commit()];
    steps.push(read(&password(1), TEXT));
    steps.extend(write(1));
    steps.push(written(SUCCESS, false));
    steps.extend(write(1));
    steps.extend(write(2));
    steps.push(read(&password(2), TEXT));
    steps.push(written(1, true));
    steps.extend(write(3));
    steps.extend(write(3));
    steps.push(Step::Reads(vec![ReadAnswer {
        result: 1,
        remember: true,
        ..Default::default()
    }]));
    steps.push(read(&password(4), TEXT));
    steps.push(read(&password(4), TEXT));
    report(vec![compare("passwords", &steps)]);
}

/// The password of the first paste event in a script, which depends only on the random bytes.
fn first_password() -> String {
    let script = [
        Step::Entropy(true),
        ON,
        feed("\x1b[?5522h"),
        Step::Paste(Paste {
            location: Some(Location::Standard),
            contents: Vec::new(),
            allow_unsafe: false,
            reader: Reader::Pieces(1),
        }),
    ];
    use_fixed_random_bytes();
    let seen = run_reference(&script);
    let start = seen[3]
        .pty
        .find("pw=")
        .expect("a paste event has a password")
        + 3;
    let rest = &seen[3].pty[start..];
    let end = rest
        .find(|c: char| !c.is_ascii_alphanumeric() && !"+/=".contains(c))
        .unwrap_or(rest.len());
    rest[..end].to_string()
}

#[test]
fn pastes() {
    let big = long(20_000);
    let contents: Vec<Owned> = vec![
        owned(&[]),
        owned(&[(TEXT, b"")]),
        owned(&[(TEXT, b"plain words")]),
        owned(&[(TEXT, b"one\ntwo\r\nthree\r")]),
        owned(&[(TEXT, b"a\x1b[201~b")]),
        owned(&[(TEXT, b"\x00\x03\x04\x08\x0a\x0d\x1a\x1b\x7f\x9b\xff")]),
        owned(&[(HTML, b"<b>"), ("image/png", b"png")]),
        owned(&[(HTML, b"<b>"), ("STRING", b"string"), (TEXT, b"text")]),
        owned(&[("UTF8_STRING", "é世\u{1f600}".as_bytes())]),
        owned(&[(TEXT, &b"x".repeat(4096))]),
        owned(&[(TEXT, &b"x".repeat(4097))]),
        owned(&[(TEXT, &"ab\n".repeat(5_000).into_bytes())]),
        owned(&[(TEXT, &big)]),
        (0..300)
            .map(|i| (format!("type/{i}"), Vec::new()))
            .collect(),
    ];
    let password = first_password();
    let mut scripts = Vec::new();
    for bracketed in [false, true] {
        for events in [false, true] {
            for location in [
                None,
                Some(Location::Standard),
                Some(Location::Selection),
                Some(Location::Primary),
            ] {
                for reader in [
                    Reader::Memory,
                    Reader::Pieces(1000),
                    Reader::Pieces(7),
                    Reader::Fails,
                ] {
                    let mut steps = vec![
                        ON,
                        reply(&[(TEXT, b"made up")], &[TEXT], false),
                        feed(format!(
                            "\x1b[?2004{}\x1b[?5522{}",
                            if bracketed { 'h' } else { 'l' },
                            if events { 'h' } else { 'l' }
                        )),
                    ];
                    for support in [
                        ON,
                        Step::Support {
                            read: false,
                            write: true,
                            pty: true,
                        },
                        Step::Support {
                            read: true,
                            write: true,
                            pty: false,
                        },
                    ] {
                        steps.push(support);
                        for contents in &contents {
                            for allow_unsafe in [false, true] {
                                steps.push(Step::Entropy(true));
                                steps.push(Step::Paste(Paste {
                                    location,
                                    contents: contents.clone(),
                                    allow_unsafe,
                                    reader,
                                }));
                                // The event's password works for one read. Listing doesn't use it.
                                let secret = format!(":name={}:pw={password}", b64("app"));
                                steps.push(read(&secret, "."));
                                steps.push(read(&secret, TEXT));
                                steps.push(read(&secret, TEXT));
                                steps.push(feed("\x1bc"));
                                steps.push(steps[2].clone());
                            }
                        }
                    }
                    steps.push(ON);
                    steps.push(Step::Entropy(false));
                    steps.push(Step::Paste(Paste {
                        location,
                        contents: contents[2].clone(),
                        allow_unsafe: false,
                        reader,
                    }));
                    scripts.push(steps);
                }
            }
        }
    }
    let totals = report(in_parallel(scripts.len(), |i| {
        compare(&format!("paste {i}"), &scripts[i])
    }));
    assert!(totals.replies > 1_000);
}

#[test]
fn mode_5522_is_known_only_with_a_reader() {
    let mut steps = Vec::new();
    for read in [true, false, true] {
        for write in [true, false] {
            steps.push(Step::Support {
                read,
                write,
                pty: true,
            });
            for change in [
                "",
                "\x1b[?5522h",
                "\x1b[?5522s\x1b[?5522l",
                "\x1b[?5522r",
                "\x1b[!p",
                "\x1bc",
            ] {
                steps.push(feed(format!("{change}\x1b[?5522$p\x1b[?2004$p\x1b[5522$p")));
            }
        }
    }
    report(vec![compare("mode 5522", &steps)]);
}

// --- generated scripts ---

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick<'a, T: ?Sized>(&mut self, from: &[&'a T]) -> &'a T {
        from[self.below(from.len())]
    }

    fn bytes(&mut self, max: usize) -> Vec<u8> {
        let len = self.below(max);
        (0..len).map(|_| self.below(256) as u8).collect()
    }
}

const MIMES: &[&str] = &[TEXT, HTML, "UTF8_STRING", "image/png", "A", "B", "C", ""];

fn metadata(rng: &mut Rng) -> String {
    let mut out = String::new();
    if rng.one_in(2) {
        out += rng.pick(&[":id=one", ":id=two", ":id=t!w@o", ":id="]);
    }
    if rng.one_in(4) {
        out += rng.pick(&[":loc=primary", ":loc=", ":loc=primary:loc=x"]);
    }
    if rng.one_in(2) {
        out += &secret(
            rng.pick(&["app", "app", "other", ""]),
            rng.pick(&["p1", "p2", "p3", ""]),
        );
    }
    if rng.one_in(30) {
        out += rng.pick(&[":name=!!", ":pw=!!", ":broken", ":mime=!!", ":unknown=1"]);
    }
    out
}

/// Base64 for some data, split into packets for one type, now and then with a mistake.
fn data_packets(rng: &mut Rng, out: &mut Vec<String>) {
    let mime = rng.pick(MIMES);
    let mut payload = b64(rng.bytes(24));
    match rng.below(24) {
        0 => payload = payload.trim_end_matches('=').to_string(),
        1 => payload.insert(rng.below(payload.len() + 1), '!'),
        2 => payload.insert(rng.below(payload.len() + 1), '='),
        3 => payload.truncate(rng.below(payload.len() + 1)),
        _ => {}
    }
    let mut rest = payload.as_str();
    loop {
        let (now, later) = rest.split_at(match rng.below(3) {
            0 => rest.len(),
            _ => rng.below(rest.len() + 1),
        });
        out.push(format!("type=wdata:mime={};{now}", b64(mime)));
        rest = later;
        if rest.is_empty() {
            break;
        }
        // Something else may come between the parts.
        if rng.one_in(12) {
            out.push(format!(
                "type=walias:mime={};{}",
                b64(rng.pick(MIMES)),
                b64(rng.pick(MIMES))
            ));
        }
    }
}

fn generated(index: usize) -> Vec<Step> {
    let mut rng = Rng((index as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let rng = &mut rng;
    let mut steps = vec![
        ON,
        written(SUCCESS, true),
        reply(&[(TEXT, b"made up")], &[TEXT], true),
    ];
    for _ in 0..40 {
        let mut packets = Vec::new();
        match rng.below(20) {
            0..=8 => {
                packets.push(format!("type=write{}", metadata(rng)));
                for _ in 0..rng.below(5) {
                    data_packets(rng, &mut packets);
                    if rng.one_in(3) {
                        let names = [rng.pick(MIMES), rng.pick(MIMES)].join(" ");
                        packets.push(format!(
                            "type=walias:mime={};{}",
                            b64(rng.pick(MIMES)),
                            b64(names)
                        ));
                    }
                }
                packets.push(format!(
                    "type=wdata{}",
                    if rng.one_in(8) {
                        metadata(rng)
                    } else {
                        String::new()
                    }
                ));
                // Out of order, lost or repeated.
                for _ in 0..rng.below(3) {
                    let (a, b) = (rng.below(packets.len()), rng.below(packets.len()));
                    match rng.below(3) {
                        0 => packets.swap(a, b),
                        1 => packets[a] = packets[b].clone(),
                        _ => drop(packets.remove(a)),
                    }
                    if packets.is_empty() {
                        break;
                    }
                }
            }
            9..=11 => {
                let mimes: Vec<_> = (0..rng.below(7))
                    .map(|_| rng.pick(&[TEXT, HTML, ".", "A", "image/png"]))
                    .collect();
                packets.push(format!(
                    "type=read{};{}",
                    metadata(rng),
                    b64(mimes.join(" "))
                ));
            }
            12 => {
                let payload = match rng.below(4) {
                    0 => "?".to_string(),
                    1 => b64(rng.bytes(12)).trim_end_matches('=').to_string(),
                    _ => b64(rng.bytes(12)),
                };
                steps.push(feed(format!(
                    "\x1b]52;{};{payload}\x07",
                    rng.pick(&["c", "s", "p", "x", ""])
                )));
            }
            13 => {
                let contents: Owned = (0..rng.below(4))
                    .map(|_| (rng.pick(MIMES).to_string(), rng.bytes(30)))
                    .collect();
                let result = if rng.one_in(3) {
                    rng.below(READ_RESULTS as usize) as c_int
                } else {
                    SUCCESS
                };
                let answer = ReadAnswer {
                    result,
                    available: contents.iter().map(|(mime, _)| mime.clone()).collect(),
                    contents,
                    remember: rng.one_in(2),
                };
                steps.push(Step::Reads(if rng.one_in(8) {
                    vec![]
                } else {
                    vec![answer]
                }));
            }
            14 => {
                let result = if rng.one_in(3) {
                    rng.below(WRITE_RESULTS as usize) as c_int
                } else {
                    SUCCESS
                };
                let answer = WriteAnswer {
                    result,
                    remember: rng.one_in(2),
                };
                steps.push(Step::Writes((!rng.one_in(8)).then_some(answer)));
            }
            15 => steps.push(Step::Support {
                read: !rng.one_in(5),
                write: !rng.one_in(5),
                pty: !rng.one_in(8),
            }),
            16 => steps.push(Step::Limit(rng.one_in(2).then(|| rng.below(80)))),
            17 => steps.push(feed(rng.pick(&[
                "\x1b[?5522h",
                "\x1b[?5522h",
                "\x1b[?5522l",
                "\x1b[?2004h",
                "\x1b[?2004l",
                "\x1b[?5522$p",
                "\x1bc",
            ]))),
            _ => steps.push(Step::Paste(Paste {
                location: [
                    None,
                    Some(Location::Standard),
                    Some(Location::Selection),
                    Some(Location::Primary),
                ][rng.below(4)],
                contents: (0..rng.below(4))
                    .map(|_| (rng.pick(MIMES).to_string(), rng.bytes(30)))
                    .collect(),
                allow_unsafe: rng.one_in(2),
                reader: [Reader::Memory, Reader::Pieces(3), Reader::Fails][rng.below(3)],
            })),
        }
        let mut bytes = Vec::new();
        for packet in packets {
            let end = rng.pick(&["\x1b\\", "\x1b\\", "\x07", "\x18"]);
            bytes.extend_from_slice(format!("\x1b]5522;{packet}{end}").as_bytes());
        }
        // Writes end anywhere, also inside a packet.
        while !bytes.is_empty() {
            let rest = bytes.split_off(1 + rng.below(bytes.len()));
            steps.push(Step::Feed(std::mem::replace(&mut bytes, rest)));
        }
    }
    steps
}

#[test]
fn generated_scripts() {
    let count = 20_000;
    let totals = report(in_parallel(count, |i| {
        compare(&format!("generated {i}"), &generated(i))
    }));
    assert!(totals.requests > 2 * count && totals.replies > 5 * count);
}
