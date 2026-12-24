//! Terminal search: literal case-insensitive-ASCII substring search over a `PageList`.
//!
//! Port of `src/terminal/search/*.zig` (Ghostty 1.1.0). See
//! `docs/analysis/search.md` for the maintainer-grade survey.
//!
//! **Key fact:** upstream search is *not* regex — it is `std.ascii.indexOfIgnoreCase`
//! over encoded page text. The Rust port therefore needs **no regex crate and no feature
//! flag**; the matcher is a small ASCII-case-insensitive windowed scan.
//!
//! # Modules
//!
//! - [`sliding_window`] — the incremental matcher: a circular byte buffer of encoded page
//!   text plus per-node metadata, pruned as the search advances. Returns
//!   [`crate::highlight::Flattened`] match ranges.
//! - [`active`] — [`ActiveSearch`], the mutable active-area entry point (forward window).
//! - [`viewport`] — [`ViewportSearch`], the viewport entry point with change detection.
//! - [`pagelist`] — [`PageListSearch`], the whole-list reverse (history) entry point.
//!
//! - [`screen`] — [`ScreenSearch`], which combines the two for one screen, keeps every result, and
//!   tracks the selected one while the screen changes.
//! - [`terminal`] — [`TerminalSearch`], a search of every screen of a terminal plus its viewport.
//!   Most callers want this.
//!
//! `Thread.zig` belongs to the Ghostty app and has no port. Everything here is synchronous: a thread
//! can call `feed` and `select` while it holds a lock on the terminal, and `tick` without one.
//!
//! # Unsafe boundary
//!
//! Like the pagelist and highlight modules, the searchers hold raw `*mut Node`/`*mut Pin`
//! handles vended by the same [`PageList`](crate::pagelist::PageList). The contracts are
//! documented per-method; `clippy::not_unsafe_ptr_arg_deref` is allowed module-wide for the
//! same reason as `pagelist/mod.rs`.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

pub mod active;
pub mod pagelist;
pub mod screen;
pub mod sliding_window;
pub mod terminal;
pub mod viewport;

pub use active::ActiveSearch;
pub use pagelist::PageListSearch;
pub use screen::{ScreenSearch, Select};
pub use sliding_window::{Direction, SlidingWindow};
pub use terminal::{Results, SelectScroll, Status, TerminalSearch, Tick};
pub use viewport::ViewportSearch;

use crate::highlight::Flattened;
use crate::pagelist::Node;

impl Flattened {
    /// If the last cell of this match is on one of these pages.
    fn ends_on(&self, pages: &[(*mut Node, u64)]) -> bool {
        self.chunks
            .last()
            .is_some_and(|c| pages.contains(&(c.node, c.serial)))
    }
}

#[cfg(test)]
fn history_page(first: &[u8], last: &[u8], wrap: bool) -> crate::page::Page {
    let page = crate::page::Page::init(crate::page::Capacity::new(10, 2));
    for (y, line) in [first, last].into_iter().enumerate() {
        for (x, &ch) in line.iter().enumerate() {
            unsafe {
                *page.get_row_and_cell(x, y).1 = crate::page::Cell::init(ch.into());
            }
        }
    }
    unsafe {
        (*page.get_row(1)).set_wrap(wrap);
    }
    page
}
