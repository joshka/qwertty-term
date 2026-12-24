//! Stop after the byte that enters or leaves a control string, or when
//! both the VT parser and UTF-8 decoder are idle (stream.zig:3485-3745).

use super::{Handler, State, Stream};

/// A set of requested stops. Bit positions match the vt-1.1.0 C API.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Boundaries(u32);

impl Boundaries {
    pub const GROUND: Self = Self(1);
    pub const APC_START: Self = Self(1 << 1);
    pub const APC_END: Self = Self(1 << 2);
    pub const DCS_START: Self = Self(1 << 3);
    pub const DCS_END: Self = Self(1 << 4);
    pub const OSC_START: Self = Self(1 << 5);
    pub const OSC_END: Self = Self(1 << 6);

    pub const fn empty() -> Self {
        Self(0)
    }

    pub const fn all() -> Self {
        Self(0x7f)
    }

    pub const fn from_bits(bits: u32) -> Option<Self> {
        if bits & !Self::all().0 == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    pub const fn bits(self) -> u32 {
        self.0
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl std::ops::BitOr for Boundaries {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringKind {
    /// Also covers SOS and PM.
    Apc,
    Dcs,
    Osc,
}

impl StringKind {
    pub(super) fn family(state: State) -> Option<Self> {
        match state {
            State::SosPmApcString => Some(Self::Apc),
            State::DcsEntry
            | State::DcsParam
            | State::DcsIntermediate
            | State::DcsPassthrough
            | State::DcsIgnore => Some(Self::Dcs),
            State::OscString => Some(Self::Osc),
            _ => None,
        }
    }

    fn start(self) -> Boundaries {
        match self {
            Self::Apc => Boundaries::APC_START,
            Self::Dcs => Boundaries::DCS_START,
            Self::Osc => Boundaries::OSC_START,
        }
    }

    fn end(self) -> Boundaries {
        match self {
            Self::Apc => Boundaries::APC_END,
            Self::Dcs => Boundaries::DCS_END,
            Self::Osc => Boundaries::OSC_END,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Introducer {
    Esc,
    C1,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// ESC has been consumed. A following backslash remains in the input.
    StEsc,
    StC1,
    Cancelled,
    Aborted,
    Bel,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StringStart {
    pub kind: StringKind,
    pub introducer: Introducer,
    pub byte: u8,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StringEnd {
    pub kind: StringKind,
    pub reason: EndReason,
    pub byte: u8,
}

/// Only requested boundaries are included. A C1 introducer can end one
/// control string and start a different kind in the same byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stop {
    pub consumed: usize,
    pub reached: Boundaries,
    pub start: Option<StringStart>,
    pub end: Option<StringEnd>,
}

impl Stop {
    pub(super) fn ground(consumed: usize) -> Self {
        Self {
            consumed,
            reached: Boundaries::GROUND,
            start: None,
            end: None,
        }
    }

    pub(super) fn transition(
        boundaries: Boundaries,
        before: State,
        after: State,
        byte: u8,
        consumed: usize,
    ) -> Option<Self> {
        let from = StringKind::family(before);
        let to = StringKind::family(after);
        if from == to {
            return None;
        }
        let mut reached = Boundaries::empty();
        let end = from
            .filter(|kind| boundaries.contains(kind.end()))
            .map(|kind| {
                reached = reached | kind.end();
                StringEnd {
                    kind,
                    byte,
                    reason: match byte {
                        0x07 => EndReason::Bel,
                        0x18 | 0x1a => EndReason::Cancelled,
                        0x1b => EndReason::StEsc,
                        0x9c => EndReason::StC1,
                        _ => EndReason::Aborted,
                    },
                }
            });
        let start = to
            .filter(|kind| boundaries.contains(kind.start()))
            .map(|kind| {
                reached = reached | kind.start();
                StringStart {
                    kind,
                    byte,
                    introducer: if byte >= 0x80 {
                        Introducer::C1
                    } else {
                        Introducer::Esc
                    },
                }
            });
        // This transition comes from the non-UTF-8 path, where no
        // incomplete codepoint can be pending.
        if after == State::Ground && boundaries.contains(Boundaries::GROUND) {
            reached = reached | Boundaries::GROUND;
        }
        (reached != Boundaries::empty()).then_some(Self {
            consumed,
            reached,
            start,
            end,
        })
    }
}

impl<H: Handler> Stream<H> {
    pub fn parser_state(&self) -> State {
        self.parser.state()
    }

    pub fn has_partial_utf8(&self) -> bool {
        self.utf8.is_partial()
    }

    /// True at a safe point to inject VT sequences.
    pub fn is_ground(&self) -> bool {
        self.parser_state() == State::Ground && !self.has_partial_utf8()
    }

    /// Process the shortest prefix reaching a requested boundary, returning
    /// `None` if the entire input was consumed without a stop. Requesting
    /// ground when already grounded consumes zero bytes, even on empty input.
    pub fn feed_until(&mut self, input: &[u8], boundaries: Boundaries) -> Option<Stop> {
        if boundaries.contains(Boundaries::GROUND) && self.is_ground() {
            return Some(Stop::ground(0));
        }
        let stop = self.feed_inner::<true>(input, boundaries);
        self.track_input(&input[..stop.as_ref().map_or(input.len(), |s| s.consumed)]);
        stop
    }
}
