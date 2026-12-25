//! Messages about input that the engine ignores or can't carry out.
//!
//! The levels, scopes and texts are those of libghostty-vt 1.1.0 (`std.log` through
//! `src/terminal/c/sys.zig`), including which messages its release build leaves out. Nothing is
//! formatted unless a terminal has a [`Log`] with an enabled sink, and there is no global state:
//! give the same log to several terminals to share it.
//!
//! ```
//! use qwertty_term_vt::log::{Level, Log, LogSink};
//! use qwertty_term_vt::stream::{Stream, TerminalHandler};
//! use qwertty_term_vt::terminal::{Options, Terminal};
//! use std::sync::{Arc, Mutex};
//!
//! #[derive(Clone, Default)]
//! struct Lines(Arc<Mutex<Vec<String>>>);
//!
//! impl LogSink for Lines {
//!     fn log(&self, _: Level, scope: &str, message: &[u8]) {
//!         let message = String::from_utf8_lossy(message);
//!         self.0.lock().unwrap().push(format!("{scope}: {message}"));
//!     }
//! }
//!
//! let lines = Lines::default();
//! let mut terminal = Terminal::new(Options { cols: 10, rows: 2, ..Default::default() }).unwrap();
//! terminal.set_log(Log::new(lines.clone()));
//! Stream::new(TerminalHandler::new(terminal)).feed(b"\x1b[1;2K");
//! assert_eq!(
//!     *lines.0.lock().unwrap(),
//!     ["stream: invalid erase line command: ESC [  { 1, 2 } K"],
//! );
//! ```

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// How serious a message is.
///
/// There is no debug level, because libghostty's release build leaves those messages out.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Level {
    Error,
    Warning,
    Info,
}

/// Receives log messages.
///
/// It is called while the terminal handles input, so it can't use the terminal.
pub trait LogSink: Send + Sync {
    /// Whether messages are wanted now. If not, they aren't formatted.
    fn enabled(&self) -> bool {
        true
    }

    /// Take a message. `scope` names the part of the engine it comes from, and is empty for a few.
    ///
    /// The message can hold bytes that a program sent, so it need not be UTF-8. One longer than
    /// 2048 bytes arrives in several calls.
    fn log(&self, level: Level, scope: &str, message: &[u8]);
}

/// Where a terminal sends its messages. The default discards them.
///
/// Some messages are sent only once for each unsupported value, so that a program can't flood the
/// log. Clones share that record as well as the sink.
#[derive(Clone, Default)]
pub struct Log(Option<Arc<Shared<dyn LogSink>>>);

struct Shared<S: ?Sized> {
    seen: Seen,
    sink: S,
}

impl fmt::Debug for Log {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.0.is_some() {
            "Log(sink)"
        } else {
            "Log(none)"
        })
    }
}

impl Log {
    /// A log that sends its messages to `sink`.
    pub fn new(sink: impl LogSink + 'static) -> Log {
        Log(Some(Arc::new(Shared {
            seen: Seen::default(),
            sink,
        })))
    }

    /// The log that discards its messages.
    pub fn none() -> &'static Log {
        static NONE: Log = Log(None);
        &NONE
    }

    /// Send a message made by `write`, which runs only if the message is wanted.
    #[cold]
    pub(crate) fn write(&self, level: Level, scope: &str, write: impl FnOnce(&mut Message<'_>)) {
        let Some(shared) = &self.0 else {
            return;
        };
        if !shared.sink.enabled() {
            return;
        }
        let mut message = Message {
            sink: &shared.sink,
            level,
            scope,
            buffer: [0; CHUNK],
            len: 0,
        };
        write(&mut message);
        if message.len > 0 {
            message.flush();
        }
    }

    #[cold]
    pub(crate) fn warn(&self, scope: &str, message: fmt::Arguments<'_>) {
        self.write(Level::Warning, scope, |m| m.text(message));
    }

    #[cold]
    pub(crate) fn info(&self, scope: &str, message: fmt::Arguments<'_>) {
        self.write(Level::Info, scope, |m| m.text(message));
    }

    /// Like [`write`](Self::write) for a warning from the stream, but only for the first
    /// 16 different keys, once each. Port of `stream.zig`'s `logUnsupportedOnce`.
    ///
    /// Upstream means each message to have its own keys. In libghostty-vt 1.1.0 they share one
    /// table, because Zig makes a type that doesn't use the function's parameters only once, so an
    /// unimplemented mode 8 also silences `ESC 8`. A key counts even when nothing listens.
    #[cold]
    pub(crate) fn once(&self, key: u16, write: impl FnOnce(&mut Message<'_>)) {
        if let Some(shared) = &self.0
            && shared.seen.insert(key)
        {
            self.write(Level::Warning, "stream", write);
        }
    }
}

/// A small set of keys. When it's full, every other key counts as seen.
struct Seen([AtomicU32; 16]);

impl Seen {
    /// Not a possible key.
    const EMPTY: u32 = u32::MAX;

    /// Add a key, and return whether it's new.
    fn insert(&self, key: u16) -> bool {
        let key = u32::from(key);
        for slot in &self.0 {
            match slot.compare_exchange(Self::EMPTY, key, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return true,
                Err(found) if found == key => return false,
                Err(_) => {}
            }
        }
        false
    }
}

impl Default for Seen {
    fn default() -> Self {
        Self([const { AtomicU32::new(Seen::EMPTY) }; 16])
    }
}

/// The size of `sys.zig`'s `LogEmitter` buffer.
const CHUNK: usize = 2048;

/// A message being written. Port of `sys.zig`'s `LogEmitter`, including where it splits a long
/// message: a piece that doesn't fit first sends what came before it.
pub(crate) struct Message<'a> {
    sink: &'a dyn LogSink,
    level: Level,
    scope: &'a str,
    buffer: [u8; CHUNK],
    len: usize,
}

impl Message<'_> {
    pub(crate) fn text(&mut self, text: fmt::Arguments<'_>) {
        // Writing can't fail, and neither do the types that are logged.
        let _ = fmt::Write::write_fmt(self, text);
    }

    /// Add bytes from the program as they are.
    pub(crate) fn bytes(&mut self, mut bytes: &[u8]) {
        while bytes.len() > CHUNK - self.len {
            if self.len > 0 {
                self.flush();
            }
            let (chunk, rest) = bytes.split_at(bytes.len().min(CHUNK));
            self.buffer[..chunk.len()].copy_from_slice(chunk);
            self.len = chunk.len();
            bytes = rest;
        }
        self.buffer[self.len..][..bytes.len()].copy_from_slice(bytes);
        self.len += bytes.len();
    }

    fn flush(&mut self) {
        let message = &self.buffer[..self.len];
        self.sink.log(self.level, self.scope, message);
        self.len = 0;
    }
}

impl fmt::Write for Message<'_> {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        self.bytes(s.as_bytes());
        Ok(())
    }
}

/// A list of numbers as Zig's `{any}` prints it.
pub(crate) struct List<'a, T>(pub(crate) &'a [T]);

impl<T: fmt::Display> fmt::Display for List<'_, T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("{ ")?;
        for (i, item) in self.0.iter().enumerate() {
            let comma = if i > 0 { ", " } else { "" };
            write!(f, "{comma}{item}")?;
        }
        f.write_str(" }")
    }
}

/// Bytes that are always ASCII, such as the intermediates of an escape sequence.
pub(crate) struct Ascii<'a>(pub(crate) &'a [u8]);

impl fmt::Display for Ascii<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0
            .iter()
            .try_for_each(|&b| fmt::Write::write_char(f, b.into()))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::Mutex;

    type Entry = (Level, String, Vec<u8>);

    /// Keeps what it is sent.
    #[derive(Clone, Default)]
    pub(crate) struct Record(Arc<Mutex<Vec<Entry>>>);

    impl LogSink for Record {
        fn log(&self, level: Level, scope: &str, message: &[u8]) {
            let entry = (level, scope.to_string(), message.to_vec());
            self.0.lock().unwrap().push(entry);
        }
    }

    impl Record {
        pub(crate) fn log(&self) -> Log {
            Log::new(self.clone())
        }

        /// Everything so far, as `level scope: message`.
        pub(crate) fn take(&self) -> Vec<String> {
            let entries = std::mem::take(&mut *self.0.lock().unwrap());
            let line = |(level, scope, message): Entry| {
                let message = String::from_utf8_lossy(&message).into_owned();
                format!("{level:?} {scope}: {message}")
            };
            entries.into_iter().map(line).collect()
        }

        fn lengths(&self) -> Vec<usize> {
            let entries = std::mem::take(&mut *self.0.lock().unwrap());
            entries.iter().map(|(_, _, m)| m.len()).collect()
        }
    }

    // Zig: c/sys.zig "logFn message exceeding chunk size is split" and the two after it.
    #[test]
    fn splits_long_messages_as_the_reference_does() {
        let record = Record::default();
        let log = record.log();
        let send = |parts: &[usize]| {
            log.write(Level::Info, "", |m| {
                parts.iter().for_each(|&n| m.bytes(&vec![b'x'; n]));
            });
            record.lengths()
        };
        assert_eq!(send(&[2048]), [2048]);
        assert_eq!(send(&[2049]), [2048, 1]);
        assert_eq!(send(&[4096]), [2048, 2048]);
        // What is already in the buffer goes first when the next piece doesn't fit.
        assert_eq!(send(&[10, 2040]), [10, 2040]);
        assert_eq!(send(&[10, 5000, 1]), [10, 2048, 2048, 905]);
    }

    // Zig: stream.zig `logUnsupportedOnce`.
    #[test]
    fn sends_an_unsupported_value_once() {
        let record = Record::default();
        let log = record.log();
        for key in [1, 2, 1, 0, u16::MAX, 0, u16::MAX] {
            log.clone().once(key, |m| m.text(format_args!("{key}")));
        }
        assert_eq!(
            record.take(),
            ["1", "2", "0", "65535"].map(|m| format!("Warning stream: {m}"))
        );
        // 16 keys fit. Later ones are not reported.
        for key in 100..200 {
            log.once(key, |m| m.text(format_args!("{key}")));
        }
        assert_eq!(record.take().len(), 12);
    }

    #[test]
    fn formats_nothing_without_a_listener() {
        struct Off;
        impl LogSink for Off {
            fn enabled(&self) -> bool {
                false
            }
            fn log(&self, _: Level, _: &str, _: &[u8]) {
                panic!("disabled");
            }
        }
        for log in [Log::default(), Log::new(Off)] {
            log.write(Level::Error, "", |_| panic!("formatted"));
            log.once(1, |_| panic!("formatted"));
        }
    }
}
