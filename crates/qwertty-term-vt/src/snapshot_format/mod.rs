//! Terminal binary snapshots, wire version 1 (upstream vt-1.1.0,
//! src/terminal/snapshot/snapshot.ksy). This is separate from the renderer
//! snapshot: empty cells, semantic flags, saved cursors and history matter here.

mod record;

// A few wire bytes can describe a huge sparse page. Account for its decoded rows
// and cells before materializing them. `grid::Budget` bounds native memory.
const MAX_PAGE_BYTES: usize = 256 * 1024 * 1024;

// A record's bytes are only stored as they arrive, so this just stops an endless
// one. It has to fit the pixels of the largest Kitty image, 400 MiB. Tests can't
// send that much.
const MAX_RECORD_BYTES: usize = if cfg!(test) { 8 << 20 } else { 512 << 20 };

// `LiveDecoder` holds everything up to READY.
const MAX_READY_BYTES: usize = if cfg!(test) {
    4 << 20
} else {
    MAX_RECORD_BYTES
};

fn charge(budget: &mut usize, n: usize) -> Result<()> {
    *budget = budget.checked_sub(n).ok_or(Error::LimitExceeded)?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    Truncated,
    Io,
    LimitExceeded,
    ContinuationTooLong,
    Checksum,
    UnexpectedTag { expected: u16, actual: u16 },
    Invalid(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io => f.write_str("snapshot read failed"),
            Self::LimitExceeded => f.write_str("snapshot limit exceeded"),
            Self::ContinuationTooLong => f.write_str("continuation exceeds configured limit"),
            Self::Truncated => f.write_str("truncated snapshot"),
            Self::Checksum => f.write_str("snapshot record checksum mismatch"),
            Self::UnexpectedTag { expected, actual } => {
                write!(f, "expected snapshot tag {expected}, got {actual}")
            }
            Self::Invalid(reason) => write!(f, "invalid snapshot: {reason}"),
        }
    }
}

impl std::error::Error for Error {}
pub type Result<T> = std::result::Result<T, Error>;

#[cfg(test)]
fn fixture(hex: &str) -> Vec<u8> {
    hex.lines()
        .flat_map(|line| line.split('#').next().unwrap().split_whitespace())
        .map(|byte| u8::from_str_radix(byte, 16).unwrap())
        .collect()
}

mod continuation;
pub use continuation::ContinuationError;
pub(crate) use continuation::Tracker;
pub mod kitty;
mod terminal;
pub use terminal::Header;
mod grid;
mod screen;
pub use grid::{Cell, Content, Row};
pub use screen::{SavedCursor, ScreenHeader};

mod decode;
pub use decode::{Decoder, Progress};

use crate::terminal::{ScreenKey, Terminal};
use kitty::Graphics;

/// Logical state, ordered by screen key. The stream suffix is separate from
/// Terminal and is empty for a bare Terminal capture.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct State {
    pub header: Header,
    pub screens: Vec<Screen>,
    pub continuation: Vec<u8>,
}

/// Rows run from the oldest retained history through the active area.
/// Page boundaries are transport details except when used by image pins.
#[derive(Clone, Debug)]
pub struct Screen {
    pub header: ScreenHeader,
    pub rows: Vec<Row>,
    pub graphics: Graphics,
    // History page lengths are newest first, screen lengths oldest first.
    history: Vec<u16>,
    active: Vec<u16>,
}

impl PartialEq for Screen {
    fn eq(&self, other: &Self) -> bool {
        let mut header = self.header.clone();
        header.page_count = other.header.page_count;
        header == other.header && self.rows == other.rows && self.graphics == other.graphics
    }
}
impl Eq for Screen {}

const KEYS: [ScreenKey; 2] = [ScreenKey::Primary, ScreenKey::Alternate];

impl State {
    /// Capture the grid, terminal settings and cursor state of both screens.
    /// A bare terminal has no parser suffix. Compare continuation separately.
    pub fn capture(t: &Terminal) -> Self {
        let header = Header::capture(t);
        let mut screens = Vec::new();
        for (key, name) in KEYS.into_iter().enumerate() {
            let Some(s) = t.screens.get(name) else {
                continue;
            };
            let header = ScreenHeader::capture(s, key as u16);
            let (rows, mut history) = grid::capture(s);
            let active = history.split_off(history.len() - usize::from(header.page_count));
            history.reverse();
            screens.push(Screen {
                header,
                rows,
                graphics: Graphics::capture(s, key as u16, history.len()),
                history,
                active,
            });
        }
        Self {
            header,
            screens,
            continuation: Vec::new(),
        }
    }

    /// Read exactly one complete snapshot. Use decode_prefix for a transport
    /// that can carry multiple snapshots or trailing PTY bytes.
    pub fn decode(mut input: &[u8]) -> Result<Self> {
        let state = Self::decode_prefix(&mut input)?;
        if !input.is_empty() {
            return Err(Error::Invalid("trailing data"));
        }
        Ok(state)
    }

    pub fn decode_prefix(input: &mut &[u8]) -> Result<Self> {
        let mut decoder = Decoder::ready(input, 65 * 1024 * 1024)?;
        while decoder.advance(input)?.is_some() {}
        decoder.finish()
    }
}

#[cfg(test)]
mod tests;

mod encode;

mod live;
mod restore;
pub use live::{DecodeOptions, LiveDecoder, LiveProgress};
