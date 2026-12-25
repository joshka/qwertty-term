//! Highlights: contiguous runs of cells to call out (port of `src/terminal/highlight.zig`,
//! commit `2da015cd6`).
//!
//! A highlight is a generic range of cells — text selection is the headline use, but search
//! results and semantic prompt/input/output zones are the same concept. See
//! `docs/analysis/highlight.md` for the maintainer-grade survey this ports.
//!
//! Three storage flavors differ only in how the endpoints are stored and how robust they are
//! to terminal mutation:
//!
//! - [`Untracked`] — two [`Pin`]s, valid only for the current terminal state (cheap, transient).
//! - [`Tracked`] — two tracked pins that [`PageList`] keeps valid across mutations.
//! - [`Flattened`] — a list of page chunks, traversable without reading terminal state or
//!   dereferencing possibly-pruned pins.
//!
//! Invariant across all three: `start` MUST be before-or-equal-to `end` (top-left before
//! bottom-right in screen order). Rectangle shape is the *consumer's* interpretation of the
//! two endpoints; this module never encodes shape.
//!
//! Highlights can be kept for as long as you like. The page list checks their pins before it
//! follows them.

use crate::page::size::CellCountInt;
use crate::pagelist::{Direction, PageList, Pin, TrackedPin};

// `Node` is pagelist-private (`pub(crate)`); reachable within the crate for the flattened form.
use crate::pagelist::Node;

/// An untracked highlight stores its area as a top-left/bottom-right screen [`Pin`] pair.
///
/// Since it is untracked, the pins are valid only for the current terminal state and may not
/// be safe to use after any terminal modification. For rectangle highlights the downstream
/// consumer interprets the pins in whatever shape it wants.
///
/// `start` MUST be before-or-equal-to `end`. Port of `highlight.Untracked`.
#[derive(Debug, Clone, Copy)]
pub struct Untracked {
    pub start: Pin,
    pub end: Pin,
}

impl Untracked {
    /// Promote to a [`Tracked`] highlight by tracking both pins, or `None` if one is not in
    /// `pages`. Port of `Untracked.track`.
    pub fn track(&self, pages: &mut PageList) -> Option<Tracked> {
        Some(Tracked {
            start: pages.track(self.start)?,
            end: pages.track(self.end)?,
        })
    }

    /// Endpoint-wise pin equality. Port of `Untracked.eql`.
    pub fn eql(self, other: Untracked) -> bool {
        self.start.eql(other.start) && self.end.eql(other.end)
    }
}

/// A tracked highlight stores its area as tracked pins within a [`PageList`].
///
/// Tracked pins stay valid as the terminal state changes, so tracked highlights have more
/// operations available — at the cost of tracking overhead. Dropping it stops the tracking.
///
/// Port of `highlight.Tracked`.
#[derive(Debug)]
pub struct Tracked {
    pub start: TrackedPin,
    pub end: TrackedPin,
}

impl Tracked {
    /// Where the highlight is now, or `None` if `pages` is not the list that tracks it.
    pub fn untracked(&self, pages: &PageList) -> Option<Untracked> {
        Some(Untracked {
            start: pages.resolve(&self.start)?,
            end: pages.resolve(&self.end)?,
        })
    }
}

/// A flattened highlight stores its area as a list of page chunks, so the whole area can be
/// traversed without reading terminal state or dereferencing page nodes (which may have been
/// pruned). Port of `highlight.Flattened`.
///
/// The chunk list handles the y-bounds: `chunks[0].start` is the first highlighted row and
/// `chunks[len - 1].end` is the last highlighted row (exclusive). `bot_x` may be numerically
/// less than `top_x` for a typical left-to-right highlight (the selection can start right of
/// the end on a higher row).
///
/// Zig stores the chunks as a `MultiArrayList` (struct-of-arrays micro-opt); the Rust port uses
/// a plain `Vec<Chunk>`.
#[derive(Debug, Clone, Default)]
pub struct Flattened {
    pub chunks: Vec<Chunk>,
    pub top_x: CellCountInt,
    pub bot_x: CellCountInt,
}

/// A flattened chunk: like a `PageList` chunk but with the page serial flattened in, making the
/// flattened highlight robust for comparisons/validity checks against the [`PageList`].
/// Port of `Flattened.Chunk`.
#[derive(Debug, Clone, Copy)]
pub struct Chunk {
    /// The page node. `pub(crate)` to match the crate-private [`Node`] type (mirrors
    /// `Pin.node`); the node identity is an internal handle, not part of the public API.
    pub(crate) node: *mut Node,
    pub serial: u64,
    pub start: CellCountInt,
    pub end: CellCountInt,
}

impl Flattened {
    /// An empty flattened highlight. Port of `Flattened.empty`.
    pub fn empty() -> Flattened {
        Flattened {
            chunks: Vec::new(),
            top_x: 0,
            bot_x: 0,
        }
    }

    /// Build a flattened highlight covering `[start, end]`. Port of `Flattened.init`.
    ///
    /// NOTE: the Zig source (`highlight.zig:155-159`) writes `.end_x = end.x` into a struct
    /// whose field is `bot_x` — dead/untested upstream code (no `Flattened` tests, no in-tree
    /// consumer of `Flattened.init`). We use the field the struct actually declares: `bot_x`.
    ///
    /// # Safety
    /// `start`/`end` must be live pins in `_pages` with `start` before-or-equal-to `end`; the
    /// node chain they span must be live.
    pub unsafe fn init(_pages: &PageList, start: Pin, end: Pin) -> Flattened {
        let mut chunks: Vec<Chunk> = Vec::new();
        let mut it = unsafe { start.page_iterator(Direction::RightDown, Some(end)) };
        while let Some(chunk) = unsafe { it.next() } {
            let node = chunk.node;
            let serial = unsafe { (*node).serial };
            chunks.push(Chunk {
                node,
                serial,
                start: chunk.start,
                end: chunk.end,
            });
        }
        Flattened {
            chunks,
            top_x: start.x(),
            bot_x: end.x(),
        }
    }

    /// The top-left pin. Port of `Flattened.startPin`.
    pub fn start_pin(&self) -> Pin {
        let first = self.chunks[0];
        Pin::with(first.node, first.start, self.top_x)
    }

    /// The bottom-right pin (chunk end is exclusive, so `end - 1`). Port of `Flattened.endPin`.
    pub fn end_pin(&self) -> Pin {
        let last = self.chunks[self.chunks.len() - 1];
        Pin::with(last.node, last.end - 1, self.bot_x)
    }

    /// Whether every highlight still names cells of pages that are in `pages` and kept their rows.
    /// Not upstream. Highlights whose pages were freed are fine: those are never followed.
    pub(crate) fn all_live<'a>(
        pages: &PageList,
        highlights: impl IntoIterator<Item = &'a Flattened>,
    ) -> bool {
        let mut highlights = highlights.into_iter().peekable();
        if highlights.peek().is_none() {
            return true;
        }
        let mut live = std::collections::HashMap::new();
        let mut node = pages.first_node();
        while !node.is_null() {
            // SAFETY: the list's nodes are live.
            unsafe {
                live.insert(node, ((*node).serial, (*node).data.size));
                node = (*node).next;
            }
        }
        highlights.all(|h| {
            h.chunks.iter().all(|chunk| {
                live.get(&chunk.node).is_some_and(|(serial, size)| {
                    *serial == chunk.serial
                        && chunk.end <= size.rows
                        && h.top_x < size.cols
                        && h.bot_x < size.cols
                })
            })
        })
    }

    /// Collapse to an [`Untracked`] highlight. Port of `Flattened.untracked`.
    pub fn untracked(&self) -> Untracked {
        Untracked {
            start: self.start_pin(),
            end: self.end_pin(),
        }
    }
}
