//! Kitty OSC 72 drag and drop. See Ghostty vt-1.1.0 terminal/dnd.zig.
//! Neither direction is enabled until the embedder installs its effect.
//! The engine never reads files or contacts a remote host.
mod source;
mod target;
mod wire;

use crate::osc::{KittyDndProtocol, Terminator};
use std::collections::VecDeque;
use wire::{Meta, reply};

/// Operation selected by a drop target.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[repr(u32)]
pub enum Operation {
    #[default]
    None,
    Copy,
    Move,
}
impl From<u32> for Operation {
    fn from(n: u32) -> Self {
        match n {
            1 => Self::Copy,
            2 => Self::Move,
            _ => Self::None,
        }
    }
}

/// Operations the source permits.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Operations {
    pub copy: bool,
    pub r#move: bool,
}

/// Pointer coordinates in cells and pixels, passed through as supplied by the host.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Position {
    pub cell_x: u32,
    pub cell_y: u32,
    pub pixel_x: i32,
    pub pixel_y: i32,
}

/// A native move or drop and the MIME types currently available.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Motion {
    pub position: Position,
    pub operations: Operations,
    pub mimes: Vec<Vec<u8>>,
}

/// Program response to a native drop. Request indices are zero-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropEvent {
    Registration {
        accepting: bool,
        mimes: Vec<Vec<u8>>,
    },
    Acceptance {
        operation: Operation,
        mimes: Vec<Vec<u8>>,
    },
    DataRequest {
        id: u32,
        mime_index: u32,
        mime: Vec<u8>,
    },
    Concluded(Operation),
}

/// Native input to TerminalHandler::drop_input. Echo the current request ID when serving data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DropInput {
    Move(Motion),
    Leave,
    Drop(Motion),
    Data { id: u32, bytes: Vec<u8> },
    End(u32),
    Fail { id: u32, reason: DropError },
}

/// Reason the host could not read a requested item.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropError {
    Io,
    NotFound,
    Denied,
    TooLarge,
    OutOfMemory,
}

/// Why the terminal could not handle a host action.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputError {
    /// The program is not accepting this input. A native drop may fall back to paste.
    Inactive,
    /// A stale request ID or a start result in the wrong phase.
    Rejected,
}

/// Native input to TerminalHandler::drag_input. Finished carries the cancellation flag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragInput {
    Gesture(Position),
    StartResult(StartResult),
    Accepted(Option<u32>),
    Operation(Operation),
    Dropped,
    Finished(bool),
    RequestData(u32),
}

/// Outcome of starting a native drag requested by the program.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartResult {
    Started,
    Denied,
    Failed,
}

/// Program request to start or update an outgoing drag.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DragEvent {
    Offers(bool),
    Start(Offer),
    Image(Option<u32>),
    Data {
        index: u32,
        bytes: Vec<u8>,
        status: Status,
    },
    Cancel,
}

/// Whether a drag item needs more data, finished successfully, or failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Pending,
    Complete,
    Failed,
}

/// A drag offer. The image index refers to the compact list of nonempty images.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Offer {
    pub operations: Operations,
    pub items: Vec<Item>,
    pub images: Vec<Image>,
    pub image: Option<u32>,
}

/// An offered type. None requests lazy delivery, while Some may contain empty data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Item {
    pub mime: Vec<u8>,
    pub pre_sent: Option<Vec<u8>>,
}

/// Drag preview as supplied by the program. Treat the bytes as untrusted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub format: ImageFormat,
    pub width: u32,
    pub height: u32,
    pub opacity: u32,
    pub data: Vec<u8>,
}

/// RGB thumbnails are expanded to RGBA. PNG and text are passed through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Rgba,
    Png,
    Text,
}

/// Per-terminal transfer budgets. Both default to 64 MiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// Separate budgets for pre-sent content and thumbnails, before base64 decoding.
    pub present_bytes: usize,
    /// Upper bound on decoded data waiting for delivery to the host.
    pub buffered_bytes: usize,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            present_bytes: 64 << 20,
            buffered_bytes: 64 << 20,
        }
    }
}

const MAX_MIMES: usize = 1 << 20;
fn mimes(bytes: &[u8], separator: u8) -> impl Iterator<Item = &[u8]> {
    bytes
        .split(move |&b| b == separator)
        .filter(|s| !s.is_empty())
}

#[derive(Default)]
pub(crate) struct State {
    chunk: Option<Meta>,
    target: target::Target,
    source: source::Source,
}
pub(crate) enum Event {
    Write(Vec<u8>),
    Drop(DropEvent),
    Drag(DragEvent),
}
#[derive(Default)]
pub(crate) struct Output {
    bytes: Vec<u8>,
    events: VecDeque<Event>,
}
impl Output {
    pub(crate) fn finish(mut self) -> VecDeque<Event> {
        if !self.bytes.is_empty() {
            self.events.push_front(Event::Write(self.bytes));
        }
        self.events
    }
    fn drop_event(&mut self, e: DropEvent) {
        self.events.push_back(Event::Drop(e));
    }
    fn drag_event(&mut self, e: DragEvent) {
        self.events.push_back(Event::Drag(e));
    }
}

impl State {
    pub(crate) fn reset_chunk(&mut self) {
        self.chunk = None;
    }
    pub(crate) fn command(
        slot: &mut Option<Box<Self>>,
        cmd: &KittyDndProtocol,
        drop: bool,
        drag: bool,
        limits: Limits,
    ) -> Output {
        let mut out = Output::default();
        let Some(raw) = str::from_utf8(&cmd.metadata).ok().and_then(Meta::parse) else {
            return out;
        };
        let end = cmd.terminator;
        match raw.kind {
            b'a' | b'A' | b'm' | b'r' if !drop => return out,
            b'o' | b'p' | b'P' | b'e' | b'E' | b'k' if !drag => {
                if raw.kind == b'p' || raw.kind == b'P' || (raw.kind == b'o' && raw.x == 0) {
                    reply(
                        &mut out.bytes,
                        "t=E",
                        raw.id,
                        b"EPERM:drag out is not supported by this terminal",
                        false,
                        end,
                    );
                }
                return out;
            }
            _ => {}
        }
        // Only registration and offer enablement allocate persistent state.
        let mut scratch;
        let state = if slot.is_some()
            || (raw.kind == b'a' && raw.x != 1)
            || (raw.kind == b'o' && raw.x == 1)
        {
            slot.get_or_insert_default().as_mut()
        } else {
            scratch = Self::default();
            &mut scratch
        };
        let continued = state.chunk.is_some();
        let m = Meta {
            more: raw.more,
            ..state.chunk.unwrap_or(raw)
        };
        state.chunk = m.more.then_some(m);
        let p = cmd.payload.as_deref().unwrap_or_default();
        match m.kind {
            b'q' => reply(&mut out.bytes, "t=q", m.id, &[], false, end),
            b'a' | b'A' | b'm' | b'r' => state.target.command(m, p, continued, end, &mut out),
            _ => state.source.command(m, p, continued, end, limits, &mut out),
        }
        if !state.target.registered && !state.source.enabled {
            *slot = None;
        }
        out
    }
    pub(crate) fn drop_input(&mut self, input: DropInput) -> Result<Output, InputError> {
        let mut out = Output::default();
        self.target.input(input, &mut out)?;
        Ok(out)
    }
    pub(crate) fn drag_input(&mut self, input: DragInput) -> Result<Output, InputError> {
        let mut out = Output::default();
        self.source.input(input, &mut out)?;
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
