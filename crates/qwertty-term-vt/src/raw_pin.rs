//! Grid positions as plain data, for APIs that hand them to code outside this crate.
//!
//! A [`Pin`] holds a pointer into a page. `qwertty-term-vt-compat` gives callers that pointer and
//! the coordinates, as `src/terminal/c/grid_ref.zig` does, and reads the cell from them later.

use crate::page::hyperlink::LinkKey;
use crate::page::style::{DEFAULT_ID, Style};
use crate::page::{Cell, Row};
use crate::pagelist::Pin;
use std::ffi::c_void;

impl Pin {
    /// The page pointer, x and y.
    pub fn into_raw(self) -> (*mut c_void, u16, u16) {
        (self.node.cast(), self.x, self.y)
    }

    /// The reverse of [`Pin::into_raw`].
    ///
    /// # Safety
    ///
    /// The values must come from `into_raw`. The terminal must not have changed since, or else the
    /// pin must not be used.
    pub unsafe fn from_raw(node: *mut c_void, x: u16, y: u16) -> Pin {
        Pin::with(node.cast(), y, x)
    }

    /// The row and cell as stored.
    ///
    /// # Safety
    ///
    /// The pin must be valid: its page is live and holds its coordinates.
    pub unsafe fn read(self) -> (Row, Cell) {
        // SAFETY: Upheld by the caller.
        unsafe {
            let (row, cell) = self.row_and_cell();
            (*row, *cell)
        }
    }

    /// The codepoints after the first one in the cell.
    ///
    /// # Safety
    ///
    /// The pin must be valid, and the terminal must not change while the result is in use.
    pub unsafe fn extra_codepoints<'a>(self) -> &'a [u32] {
        // SAFETY: Upheld by the caller.
        unsafe {
            let (_, cell) = self.row_and_cell();
            if !(*cell).has_grapheme() {
                return &[];
            }
            (*self.page())
                .lookup_grapheme(cell)
                .map_or(&[][..], |cps| &*cps)
        }
    }

    /// The URI of the cell's hyperlink.
    ///
    /// # Safety
    ///
    /// The pin must be valid.
    pub unsafe fn hyperlink_uri(self) -> Option<Vec<u8>> {
        // SAFETY: Upheld by the caller.
        let key = unsafe {
            let (_, cell) = self.row_and_cell();
            if !(*cell).hyperlink() {
                return None;
            }
            (*self.page()).hyperlink_key(cell)?
        };
        let (LinkKey::Implicit(_, uri) | LinkKey::Explicit(_, uri)) = key;
        Some(uri)
    }

    /// The style of the cell.
    ///
    /// # Safety
    ///
    /// The pin must be valid.
    pub unsafe fn style(self) -> Style {
        // SAFETY: Upheld by the caller.
        unsafe {
            match self.read().1.style_id() {
                DEFAULT_ID => Style::default(),
                id => *(*self.page()).style_by_id(id),
            }
        }
    }
}
