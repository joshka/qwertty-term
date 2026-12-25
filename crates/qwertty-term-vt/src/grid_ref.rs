//! Reading one cell of the grid.

use crate::page::Cell;
use crate::page::style::Style;
use crate::pagelist::{PageList, Pin};
use crate::point::{Coordinate, Point, Tag};
use crate::terminal::Terminal;

/// A cell of a terminal, from [`Terminal::grid_ref`].
///
/// It borrows the terminal, so it can't be used after the terminal changes or is gone:
///
/// ```compile_fail,E0505
/// use qwertty_term_vt::point::Point;
/// use qwertty_term_vt::terminal::{Options, Terminal};
///
/// let terminal = Terminal::new(Options { cols: 80, rows: 24, ..Default::default() }).unwrap();
/// let here = terminal.grid_ref(Point::active(0, 0)).unwrap();
/// drop(terminal);
/// here.cell();
/// ```
///
/// To follow a cell while the terminal changes, use [`PageList::track`] with [`GridRef::pin`].
#[derive(Clone, Copy)]
pub struct GridRef<'t> {
    pin: Pin,
    pages: &'t PageList,
}

impl Terminal {
    /// The cell at `point` on the active screen, or `None` if it is out of bounds.
    ///
    /// ```
    /// use qwertty_term_vt::point::Point;
    /// use qwertty_term_vt::stream::{Stream, TerminalHandler};
    /// use qwertty_term_vt::terminal::{Options, Terminal};
    ///
    /// let terminal = Terminal::new(Options { cols: 80, rows: 24, ..Default::default() }).unwrap();
    /// let mut stream = Stream::new(TerminalHandler::new(terminal));
    /// stream.feed(b"\x1b[1mhi");
    /// let here = stream.terminal().grid_ref(Point::active(1, 0)).unwrap();
    /// assert_eq!(here.cell().codepoint(), u32::from('i'));
    /// assert!(here.style().flags.bold);
    /// ```
    pub fn grid_ref(&self, point: Point) -> Option<GridRef<'_>> {
        let pages = &self.screen().pages;
        let pin = pages.pin(point)?;
        Some(GridRef { pin, pages })
    }
}

impl<'t> GridRef<'t> {
    /// The cell as stored. Its style and any further codepoints are kept elsewhere.
    pub fn cell(&self) -> Cell {
        // SAFETY: The pin is from `pages`, which can't change while it is borrowed.
        unsafe { self.pin.read().1 }
    }

    pub fn style(&self) -> Style {
        // SAFETY: As in `cell`.
        unsafe { self.pin.style() }
    }

    /// The codepoints after the first one in the cell.
    pub fn extra_codepoints(&self) -> &'t [u32] {
        // SAFETY: As in `cell`, and the result has the lifetime of that borrow.
        unsafe { self.pin.extra_codepoints() }
    }

    /// The URI of the cell's hyperlink.
    pub fn hyperlink_uri(&self) -> Option<Vec<u8>> {
        // SAFETY: As in `cell`.
        unsafe { self.pin.hyperlink_uri() }
    }

    /// The position counted from the top of `tag`, or `None` if the cell is not in that area.
    pub fn point(&self, tag: Tag) -> Option<Coordinate> {
        Some(self.pages.point_from_pin(tag, self.pin)?.coord)
    }

    /// The position in the form that selections and tracking take.
    pub fn pin(&self) -> Pin {
        self.pin
    }
}
