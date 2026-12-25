//! Replay-safe unfinished input for the standard terminal stream.
//!
//! Port of `stream_continuation.zig` and `snapshot/continuation.zig` at
//! `vt-1.1.0`. Only the unfinished suffix is retained, and only export
//! needs to scan it for already executed controls and C1 restarts.

use super::{Error, Result, record};
use crate::parser::{Action, Parser, State};
use crate::utf8_decoder::Utf8Decoder;

const TAG: u16 = 7;

/// Check a CONTINUATION payload before replay. Empty denotes ground.
/// A nonempty payload must reconstruct unfinished state without repeating
/// any action already committed to the terminal or its effect queues.
pub fn validate(bytes: &[u8]) -> Result<()> {
    if bytes.is_empty() {
        return Ok(());
    }
    if u32::try_from(bytes.len()).is_err() {
        return Err(Error::Invalid("continuation length"));
    }
    let mut scanner = Scanner::default();
    let mut committed = false;
    let mut restarted = false;
    for &byte in bytes {
        match scanner.step(byte) {
            Effect::Pending => {}
            Effect::Restart(_) => restarted = true,
            Effect::Committed | Effect::Omit => committed = true,
        }
    }
    let start = match (scanner.parser.state(), scanner.utf8.is_partial()) {
        (State::Ground, false) => return Err(Error::Invalid("completed continuation")),
        (State::Ground, true) => utf8_start(bytes),
        _ => vt_start(bytes),
    };
    if restarted || start != Some(0) {
        return Err(Error::Invalid("noncanonical continuation"));
    }
    if committed {
        return Err(Error::Invalid("continuation repeats work"));
    }
    Ok(())
}

pub(super) fn decode<'a>(input: &mut &'a [u8], max_bytes: usize) -> Result<&'a [u8]> {
    let bytes = record::expect_limited(input, TAG, max_bytes)?;
    validate(bytes)?;
    Ok(bytes)
}

pub(super) fn encode(out: &mut Vec<u8>, bytes: &[u8]) -> Result<()> {
    validate(bytes)?;
    record::write(out, TAG, bytes)
}

use std::io::{self, Write};
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum ContinuationError {
    Disabled,
    Unavailable,
}

#[derive(Default)]
pub(crate) struct Tracker {
    suffix: Vec<u8>,
    pub(crate) max_bytes: usize,
    broken: bool,
}
impl Tracker {
    pub(crate) fn configure(&mut self, limit: usize, ground: bool) {
        if limit == 0 {
            *self = Self::default();
            return;
        }
        if self.max_bytes == 0 {
            self.broken = !ground;
        }
        self.max_bytes = limit;
        if self.suffix.len() > limit {
            self.suffix.clear();
            self.broken = true;
        }
    }
    pub(crate) fn track(&mut self, input: &[u8], pending: (bool, bool)) {
        if self.max_bytes == 0 {
            return;
        }
        let start = match pending {
            (false, false) => {
                self.broken = false;
                self.suffix.clear();
                return;
            }
            (false, true) => utf8_start(input),
            (true, _) => vt_start(input),
        };
        let fragment = if let Some(start) = start {
            self.suffix.clear();
            self.broken = false;
            &input[start..]
        } else if self.broken {
            return;
        } else {
            input
        };
        if self.reserve(fragment.len()) {
            self.suffix.extend_from_slice(fragment);
        }
    }

    fn reserve(&mut self, additional: usize) -> bool {
        if additional > self.max_bytes - self.suffix.len()
            || self.suffix.try_reserve(additional).is_err()
        {
            self.broken = true;
            self.suffix.clear();
            return false;
        }
        true
    }

    /// Export the canonical continuation payload for this cut.
    pub(crate) fn continuation(&self) -> std::result::Result<Vec<u8>, ContinuationError> {
        if self.max_bytes == 0 {
            return Err(ContinuationError::Disabled);
        }

        let mut out = Vec::new();
        out.try_reserve(self.suffix.len())
            .map_err(|_| ContinuationError::Unavailable)?;
        self.write_continuation(&mut out)
            .map_err(|_| ContinuationError::Unavailable)?;
        Ok(out)
    }

    /// Write canonical replay bytes without allocating a second buffer.
    /// Writer failure does not disturb the retained input.
    pub fn write_continuation(&self, mut out: impl Write) -> io::Result<()> {
        if self.max_bytes == 0 {
            return Err(io::Error::other("continuation disabled"));
        }
        if self.broken {
            return Err(io::Error::other("continuation unavailable"));
        }
        // A writer cannot rewind. Locate the final effective C1 restart
        // before writing anything, then replay from its ESC equivalent.
        let mut scanner = Scanner::default();
        let mut restart = None;
        for (i, &byte) in self.suffix.iter().enumerate() {
            if let Effect::Restart(final_byte) = scanner.step(byte) {
                restart = Some((i, final_byte));
            }
        }
        let mut scanner = Scanner::default();
        let mut start = 0;
        if let Some((i, final_byte)) = restart {
            let intro = [0x1b, final_byte];
            out.write_all(&intro)?;
            for byte in intro {
                scanner.step(byte);
            }
            start = i + 1;
        }
        for (i, &byte) in self.suffix.iter().enumerate().skip(start) {
            if scanner.step(byte) == Effect::Omit {
                out.write_all(&self.suffix[start..i])?;
                start = i + 1;
            }
        }
        out.write_all(&self.suffix[start..])
    }
}
fn vt_start(input: &[u8]) -> Option<usize> {
    input.iter().rposition(|&byte| byte == 0x1b)
}

fn utf8_start(input: &[u8]) -> Option<usize> {
    // At most three bytes can belong to an unfinished UTF-8 scalar.
    let offset = input.len().saturating_sub(3);
    input[offset..]
        .iter()
        .rposition(|&byte| byte >= 0xc0)
        .map(|i| offset + i)
}

#[derive(Debug, PartialEq, Eq)]
enum Effect {
    Pending,
    Committed,
    // A control executed without changing the unfinished parser state.
    Omit,
    // A C1 introducer discarded the previous sequence.
    Restart(u8),
}

#[derive(Default)]
struct Scanner {
    parser: Parser,
    utf8: Utf8Decoder,
}

impl Scanner {
    fn step(&mut self, byte: u8) -> Effect {
        let old = self.parser.state();
        if old == State::Ground {
            // A malformed continuation emits U+FFFD and retries this byte.
            let (cp, consumed) = self.utf8.next(byte);
            let cp = if consumed { cp } else { self.utf8.next(byte).0 };
            if cp == Some('\x1b') {
                self.parser.clear();
                self.parser.set_state(State::Escape);
            }
            return if !consumed || cp.is_some_and(|c| c != '\x1b') {
                Effect::Committed
            } else {
                Effect::Pending
            };
        }

        let committed = self.parser.next(byte).into_iter().flatten().any(|action| {
            // Rust's OSC builder lives outside Parser, so its start and put
            // events also reconstruct unfinished input.
            !matches!(
                action,
                Action::DcsHook(_)
                    | Action::DcsPut(_)
                    | Action::ApcStart
                    | Action::ApcPut(_)
                    | Action::OscStart
                    | Action::OscPut(_)
            )
        });
        let new = self.parser.state();
        if old != new {
            // OSC and DCS take high bytes as data. Only a transition to
            // the introduced state counts as a restart.
            match (byte, new) {
                (0x90, State::DcsEntry)
                | (0x98 | 0x9e | 0x9f, State::SosPmApcString)
                | (0x9b, State::CsiEntry)
                | (0x9d, State::OscString) => return Effect::Restart(byte - 0x40),
                _ => {}
            }
        }
        if !committed {
            Effect::Pending
        } else if old == new {
            Effect::Omit
        } else {
            Effect::Committed
        }
    }
}

#[cfg(test)]
mod tests;
