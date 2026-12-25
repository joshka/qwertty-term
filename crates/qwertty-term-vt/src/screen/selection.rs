//! A single highlight region on the screen (port of `src/terminal/Selection.zig`,
//! commit `2da015cd6`).
//!
//! See `docs/analysis/selection.md` for the maintainer-grade map. A [`Selection`]
//! is a pair of pins (start/end, in any order) plus a `rectangle` flag. It names
//! cells as of the last screen mutation. The screen keeps its own selection as a
//! `TrackedSelection`, whose pins follow the text through [`PageList`]'s pin-fixup
//! machinery, and gives it out as a plain [`Selection`]. All ordering (`topLeft`/`bottomRight`/
//! containment) is recovered lazily from screen points via [`Selection::order`].
//!
//! [`selection_gesture`](super::selection_gesture) turns pointer events into selections.

use crate::page::Cell;
use crate::pagelist::{Direction, PageList, Pin};
use crate::point::Tag;

/// The order of a selection. Port of `Selection.Order`.
///
/// - `Forward`: start is before end (top-left → bottom-right).
/// - `Reverse`: end is before start (bottom-right → top-left).
/// - `MirroredForward`/`MirroredReverse`: rectangle-only. A rectangle orientation
///   flips a single axis, so top-right→bottom-left and bottom-left→top-right are
///   *mirrored* rather than plain forward/reverse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Forward,
    Reverse,
    MirroredForward,
    MirroredReverse,
}

/// Possible adjustments to a selection. Port of `Selection.Adjustment`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Adjustment {
    Left,
    Right,
    Up,
    Down,
    Home,
    End,
    PageUp,
    PageDown,
    BeginningOfLine,
    EndOfLine,
}

/// A single highlight region. Port of `Selection`.
///
/// It can be kept after the screen changes, or is gone. It then no longer follows the text:
/// everything that takes a selection checks its pins first, and treats one that the page list no
/// longer has as selecting nothing. [`Screen::selection`](crate::screen::Screen::selection) always
/// has the current position of the screen's own selection.
#[derive(Debug, Clone, Copy)]
pub struct Selection {
    /// `start` and `end` can be in any order: a backwards drag makes `start` the later one.
    start: Pin,
    end: Pin,
    /// Whether this selection is a rectangle rather than whole lines. In this
    /// mode start/end are the top-left and bottom-right (or vice versa if
    /// backwards). Port of `Selection.rectangle`.
    pub rectangle: bool,
}

/// The maximum valid column index for the page owning `p` (its width minus
/// one). Used to clamp a swapped rectangle-corner column to the corner's own
/// page during incomplete reflow. Port of the `p.node.cols() - 1` clamp in
/// upstream `b6f34be44`.
///
/// `p` must be a pin that a live page list just gave out. [`PageList::max_x`] takes any pin.
pub(super) fn pin_max_x(p: Pin) -> crate::page::size::CellCountInt {
    // SAFETY: upheld by the caller.
    unsafe { (*p.node).data.size.cols }.saturating_sub(1)
}

/// A selection whose pins the page list keeps on the selected text.
///
/// Only the screen has one, and it releases the pins. Copies of the pointers must not get out.
#[derive(Debug, Clone, Copy)]
pub(crate) struct TrackedSelection {
    pub(crate) start: *mut Pin,
    pub(crate) end: *mut Pin,
    pub(crate) rectangle: bool,
}

impl TrackedSelection {
    /// Port of `track`. `None` if a pin is not in `pages`.
    pub(crate) fn new(sel: Selection, pages: &mut PageList) -> Option<Self> {
        let sel = sel.validated(pages)?;
        Some(Self {
            start: pages.track_pin(sel.start),
            end: pages.track_pin(sel.end),
            rectangle: sel.rectangle,
        })
    }

    /// Port of `deinit`.
    pub(crate) fn untrack(self, pages: &mut PageList) {
        pages.untrack_pin(self.start);
        pages.untrack_pin(self.end);
    }

    /// Where the selection is now.
    ///
    /// `Screen::pages` is public, so the pins may belong to a list that was replaced. They are only
    /// read if `pages` tracks them.
    pub(crate) fn get(&self, pages: &PageList) -> Option<Selection> {
        let find = |pin| pages.tracked_pins().iter().copied().find(|&p| p == pin);
        let (start, end) = (find(self.start)?, find(self.end)?);
        // SAFETY: the list keeps the pins it tracks alive.
        let (start, end) = unsafe { (*start, *end) };
        Selection::init(start, end, self.rectangle).validated(pages)
    }
}

impl Selection {
    /// A new selection. Port of `init`.
    pub fn init(start_pin: Pin, end_pin: Pin, rect: bool) -> Selection {
        Selection {
            start: start_pin,
            end: end_pin,
            rectangle: rect,
        }
    }

    /// The starting pin (NOT ordered). Port of `start`.
    pub fn start(&self) -> Pin {
        self.start
    }

    /// The ending pin (NOT ordered). Port of `end`.
    pub fn end(&self) -> Pin {
        self.end
    }

    /// This selection with `pages`' own pins, if both are in `pages` and in bounds.
    ///
    /// The pins may come from anywhere, and are not followed.
    pub(crate) fn validated(&self, pages: &PageList) -> Option<Selection> {
        Some(Selection {
            start: pages.find_pin(self.start)?,
            end: pages.find_pin(self.end)?,
            rectangle: self.rectangle,
        })
    }

    /// Selection equality. Port of `eql`.
    pub fn eql(&self, other: &Selection) -> bool {
        self.start().eql(other.start())
            && self.end().eql(other.end())
            && self.rectangle == other.rectangle
    }

    /// The order of the selection. Port of `order`.
    ///
    /// # Panics
    ///
    /// If the selection is not in `pages`. This also goes for the methods that depend on the order.
    pub fn order(&self, pages: &PageList) -> Order {
        let start_pt = pages
            .point_from_pin(Tag::Screen, self.start())
            .expect("selection start pin not on screen")
            .coord;
        let end_pt = pages
            .point_from_pin(Tag::Screen, self.end())
            .expect("selection end pin not on screen")
            .coord;

        if self.rectangle {
            // Reverse (also handles single-column)
            if start_pt.y > end_pt.y && start_pt.x >= end_pt.x {
                return Order::Reverse;
            }
            if start_pt.y >= end_pt.y && start_pt.x > end_pt.x {
                return Order::Reverse;
            }
            // Mirror, bottom-left to top-right
            if start_pt.y > end_pt.y && start_pt.x < end_pt.x {
                return Order::MirroredReverse;
            }
            // Mirror, top-right to bottom-left
            if start_pt.y < end_pt.y && start_pt.x > end_pt.x {
                return Order::MirroredForward;
            }
            // Forward
            return Order::Forward;
        }

        if start_pt.y < end_pt.y {
            return Order::Forward;
        }
        if start_pt.y > end_pt.y {
            return Order::Reverse;
        }
        if start_pt.x <= end_pt.x {
            return Order::Forward;
        }
        Order::Reverse
    }

    /// The top-left pin of the selection. Port of `topLeft`.
    pub fn top_left(&self, pages: &PageList) -> Pin {
        match self.order(pages) {
            Order::Forward => self.start(),
            Order::Reverse => self.end(),
            // Rectangle orientation swaps the endpoint columns. During
            // incomplete reflow the other endpoint may live on a wider page, so
            // clamp the swapped column to the page that owns this corner pin —
            // otherwise the pin is out of bounds and panics when resolved. Port
            // of upstream b6f34be44.
            Order::MirroredForward => {
                let mut p = self.start();
                p.x = self.end().x().min(pages.max_x(p));
                p
            }
            Order::MirroredReverse => {
                let mut p = self.end();
                p.x = self.start().x().min(pages.max_x(p));
                p
            }
        }
    }

    /// The bottom-right pin of the selection. Port of `bottomRight`.
    pub fn bottom_right(&self, pages: &PageList) -> Pin {
        match self.order(pages) {
            Order::Forward => self.end(),
            Order::Reverse => self.start(),
            Order::MirroredForward => {
                let mut p = self.end();
                p.x = self.start().x().min(pages.max_x(p));
                p
            }
            Order::MirroredReverse => {
                let mut p = self.start();
                p.x = self.end().x().min(pages.max_x(p));
                p
            }
        }
    }

    /// Return the selection reordered as `desired` (a new untracked selection).
    /// Only `Forward`/`Reverse` are useful; any other desired order acts as
    /// forward. Port of `ordered`.
    pub fn ordered(&self, pages: &PageList, desired: Order) -> Selection {
        if self.order(pages) == desired {
            return Selection::init(self.start(), self.end(), self.rectangle);
        }
        let tl = self.top_left(pages);
        let br = self.bottom_right(pages);
        match desired {
            Order::Reverse => Selection::init(br, tl, self.rectangle),
            // forward and all mirrored/other orders act as forward
            _ => Selection::init(tl, br, self.rectangle),
        }
    }

    /// True if the selection contains `pin`. Port of `contains`.
    pub fn contains(&self, pages: &PageList, pin: Pin) -> bool {
        let tl_pin = self.top_left(pages);
        let br_pin = self.bottom_right(pages);

        let tl = pages.point_from_pin(Tag::Screen, tl_pin).unwrap().coord;
        let br = pages.point_from_pin(Tag::Screen, br_pin).unwrap().coord;
        let p = pages.point_from_pin(Tag::Screen, pin).unwrap().coord;

        if self.rectangle {
            return p.y >= tl.y && p.y <= br.y && p.x >= tl.x && p.x <= br.x;
        }

        // Same line
        if tl.y == br.y {
            return p.y == tl.y && p.x >= tl.x && p.x <= br.x;
        }
        // Top line: left of X
        if p.y == tl.y {
            return p.x >= tl.x;
        }
        // Bottom line: right of X
        if p.y == br.y {
            return p.x <= br.x;
        }
        // Between: always good
        p.y > tl.y && p.y < br.y
    }

    /// The single-row sub-selection for `pin`'s row, or `None` if that row is
    /// outside the selection. Port of `containedRow`.
    pub fn contained_row(&self, pages: &PageList, pin: Pin) -> Option<Selection> {
        let pin = pages.find_pin(pin)?;
        let tl_pin = self.top_left(pages);
        let br_pin = self.bottom_right(pages);
        let tl = pages.point_from_pin(Tag::Screen, tl_pin).unwrap().coord;
        let br = pages.point_from_pin(Tag::Screen, br_pin).unwrap().coord;
        let p = pages.point_from_pin(Tag::Screen, pin).unwrap().coord;
        self.contained_row_cached(pages, tl_pin, br_pin, pin, tl, br, p)
    }

    /// Same as `contained_row` but with pre-computed pins/points cached across
    /// calls. Port of `containedRowCached`.
    ///
    /// `pin` must be a live pin of `pages`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn contained_row_cached(
        &self,
        pages: &PageList,
        tl_pin: Pin,
        br_pin: Pin,
        pin: Pin,
        tl: crate::point::Coordinate,
        br: crate::point::Coordinate,
        p: crate::point::Coordinate,
    ) -> Option<Selection> {
        // Widths come from the row's own page (`pin`), not the pagelist — a
        // mid-reflow page may be narrower, and a retained tl/br column or the
        // pagelist width could fall outside it. Port of upstream a9f5b7eba.
        let _ = pages;

        if p.y < tl.y || p.y > br.y {
            return None;
        }

        // Rectangle: the x range is always the same for a contained row.
        if self.rectangle {
            let mut start = pin;
            start.x = tl.x.min(pin_max_x(start));
            let mut end = pin;
            end.x = br.x.min(pin_max_x(end));
            return Some(Selection::init(start, end, true));
        }

        if p.y == tl.y {
            // If the selection is JUST this line, return it as-is.
            if p.y == br.y {
                return Some(Selection::init(tl_pin, br_pin, false));
            }
            // Selection top-left line matches only.
            let mut end = pin;
            end.x = pin_max_x(end);
            return Some(Selection::init(tl_pin, end, false));
        }

        // Bottom selection row (selection is multi-line by the above).
        if p.y == br.y {
            debug_assert!(p.y != tl.y);
            let mut start = pin;
            start.x = 0;
            return Some(Selection::init(start, br_pin, false));
        }

        // A middle row: the full line.
        let mut start = pin;
        start.x = 0;
        let mut end = pin;
        end.x = pin_max_x(end);
        Some(Selection::init(start, end, false))
    }

    /// Adjust the selection by `adjustment`. Always moves the `end` pin (end is
    /// the last mouse point, so up/down drags both behave). Port of `adjust`.
    ///
    /// Does nothing if the selection is not in `pages`.
    pub fn adjust(&mut self, pages: &PageList, adjustment: Adjustment) {
        let Some(valid) = self.validated(pages) else {
            return;
        };
        *self = valid;
        match adjustment {
            Adjustment::Up => {
                // SAFETY: pins' nodes are live.
                match unsafe { self.end().up(1) } {
                    Some(new_end) => self.end = new_end,
                    None => self.adjust(pages, Adjustment::BeginningOfLine),
                }
            }

            Adjustment::Down => {
                // Find the next non-blank row.
                let mut current = self.end();
                let mut found = false;
                // SAFETY: pins' nodes are live.
                unsafe {
                    while let Some(next) = current.down(1) {
                        let (row, _) = next.row_and_cell();
                        let cells = &*(*next.node).data.get_cells(row);
                        if Cell::has_text_any(cells) {
                            self.end = next;
                            found = true;
                            break;
                        }
                        current = next;
                    }
                }
                if !found {
                    self.adjust(pages, Adjustment::EndOfLine);
                }
            }

            Adjustment::Left => {
                // SAFETY: pins' nodes are live.
                unsafe {
                    let mut it = self.end().cell_iterator(Direction::LeftUp, None);
                    let _ = it.next(); // skip self
                    while let Some(next) = it.next() {
                        let (_, cell) = next.row_and_cell();
                        if (*cell).has_text() {
                            self.end = next;
                            break;
                        }
                    }
                }
            }

            Adjustment::Right => {
                // SAFETY: pins' nodes are live.
                unsafe {
                    let mut it = self.end().cell_iterator(Direction::RightDown, None);
                    let _ = it.next(); // skip self
                    while let Some(next) = it.next() {
                        let (_, cell) = next.row_and_cell();
                        if (*cell).has_text() {
                            self.end = next;
                            break;
                        }
                    }
                }
            }

            Adjustment::PageUp => {
                // SAFETY: pins' nodes are live.
                match unsafe { self.end().up(pages.rows() as usize) } {
                    Some(new_end) => self.end = new_end,
                    None => self.adjust(pages, Adjustment::Home),
                }
            }

            Adjustment::PageDown => {
                // SAFETY: pins' nodes are live.
                match unsafe { self.end().down(pages.rows() as usize) } {
                    Some(new_end) => self.end = new_end,
                    None => self.adjust(pages, Adjustment::End),
                }
            }

            Adjustment::Home => {
                let new_end = pages
                    .pin(crate::point::Point::screen(0, 0))
                    .expect("screen origin pin");
                self.end = new_end;
            }

            Adjustment::End => {
                let mut it =
                    pages.row_iterator(Direction::LeftUp, crate::point::Point::screen(0, 0), None);
                // SAFETY: iterator yields valid pins.
                unsafe {
                    while let Some(next) = it.next() {
                        let (row, _) = next.row_and_cell();
                        let cells = &*(*next.node).data.get_cells(row);
                        if Cell::has_text_any(cells) {
                            let mut e = next;
                            e.x = (cells.len() - 1) as crate::page::size::CellCountInt;
                            self.end = e;
                            break;
                        }
                    }
                }
            }

            Adjustment::BeginningOfLine => {
                let mut e = self.end();
                e.x = 0;
                self.end = e;
            }

            Adjustment::EndOfLine => {
                let mut e = self.end();
                // SAFETY: pin node live.
                let cols = unsafe { (*e.node).data.size.cols };
                e.x = cols - 1;
                self.end = e;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::size::CellCountInt;
    use crate::point::Point;
    use crate::screen::{Options, Screen};

    fn init(cols: CellCountInt, rows: CellCountInt, max_scrollback: usize) -> Screen {
        Screen::init(Options {
            cols,
            rows,
            max_scrollback_bytes: Some(max_scrollback),
            ..Default::default()
        })
    }

    fn pin(s: &Screen, pt: Point) -> Pin {
        s.pages.pin(pt).unwrap()
    }

    /// Screen (x, y) of a pin.
    fn screen_pt(s: &Screen, p: Pin) -> (CellCountInt, u32) {
        let c = s.pages.point_from_pin(Tag::Screen, p).unwrap().coord;
        (c.x, c.y)
    }

    // Regression (upstream b6f34be44): a mirrored rectangle corner must clamp
    // its swapped column to the corner's own (possibly narrower) page, so
    // bottom_right/top_left return valid pins even during incomplete reflow.
    #[test]
    fn rectangle_corners_clamp_across_mixed_width_pages() {
        let mut s = init(4, 2, 0);
        let first = s.pages.first_node();
        s.pages.split(Pin::with(first, 1, 0)).unwrap();
        let second = unsafe { (*first).next };
        // Simulate a mid-reflow narrower destination page.
        unsafe { (*second).data.size.cols = 2 };

        let sel = Selection::init(Pin::with(first, 0, 3), Pin::with(second, 0, 1), true);
        assert_eq!(sel.order(&s.pages), Order::MirroredForward);

        // start.x = 3 is out of bounds for `second` (cols 2); it must clamp to 1.
        let br = sel.bottom_right(&s.pages);
        assert_eq!(br.node, second);
        assert_eq!(br.x, 1);
        assert!(s.pages.pin_is_valid(br)); // panicked before the fix
    }

    // ---- adjust ----------------------------------------------------------

    // Port of `test "Selection: adjust right"`.
    #[test]
    fn adjust_right() {
        let mut s = init(10, 10, 0);
        s.test_write_string("A1234\nB5678\nC1234\nD5678");

        // Simple movement right
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(3, 3)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Right);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (4, 3));
        }

        // Already at end of the line.
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(4, 1)),
                pin(&s, Point::screen(4, 2)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Right);
            assert_eq!(screen_pt(&s, sel.start()), (4, 1));
            assert_eq!(screen_pt(&s, sel.end()), (0, 3));
        }

        // Already at end of the screen
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(4, 3)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Right);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (4, 3));
        }
    }

    // Port of `test "Selection: adjust left"`.
    #[test]
    fn adjust_left() {
        let mut s = init(10, 10, 0);
        s.test_write_string("A1234\nB5678\nC1234\nD5678");

        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(3, 3)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Left);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (2, 3));
        }

        // Already at beginning of the line.
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(0, 3)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Left);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (4, 2));
        }
    }

    // Port of `test "Selection: adjust left skips blanks"`.
    #[test]
    fn adjust_left_skips_blanks() {
        let mut s = init(10, 10, 0);
        s.test_write_string("A1234\nB5678\nC12\nD56");

        // Same line
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(4, 3)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Left);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (2, 3));
        }

        // Edge
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(0, 3)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Left);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (2, 2));
        }
    }

    // Port of `test "Selection: adjust up"`.
    #[test]
    fn adjust_up() {
        let mut s = init(10, 10, 0);
        s.test_write_string("A\nB\nC\nD\nE");

        // Not on the first line
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(3, 3)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Up);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (3, 2));
        }

        // On the first line
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(3, 0)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Up);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (0, 0));
        }
    }

    // Port of `test "Selection: adjust down"`.
    #[test]
    fn adjust_down() {
        let mut s = init(10, 10, 0);
        s.test_write_string("A\nB\nC\nD\nE");

        // Not on the first line
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(3, 3)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Down);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (3, 4));
        }

        // On the last line
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(4, 1)),
                pin(&s, Point::screen(3, 4)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::Down);
            assert_eq!(screen_pt(&s, sel.start()), (4, 1));
            assert_eq!(screen_pt(&s, sel.end()), (9, 4));
        }
    }

    // Port of `test "Selection: adjust down with not full screen"`.
    #[test]
    fn adjust_down_not_full_screen() {
        let mut s = init(10, 10, 0);
        s.test_write_string("A\nB\nC");

        let mut sel = Selection::init(
            pin(&s, Point::screen(4, 1)),
            pin(&s, Point::screen(3, 2)),
            false,
        );
        sel.adjust(&s.pages, Adjustment::Down);
        assert_eq!(screen_pt(&s, sel.start()), (4, 1));
        assert_eq!(screen_pt(&s, sel.end()), (9, 2));
    }

    // Port of `test "Selection: adjust home"`.
    #[test]
    fn adjust_home() {
        let mut s = init(10, 10, 0);
        s.test_write_string("A\nB\nC");

        let mut sel = Selection::init(
            pin(&s, Point::screen(4, 1)),
            pin(&s, Point::screen(1, 2)),
            false,
        );
        sel.adjust(&s.pages, Adjustment::Home);
        assert_eq!(screen_pt(&s, sel.start()), (4, 1));
        assert_eq!(screen_pt(&s, sel.end()), (0, 0));
    }

    // Port of `test "Selection: adjust end with not full screen"`.
    #[test]
    fn adjust_end_not_full_screen() {
        let mut s = init(10, 10, 0);
        s.test_write_string("A\nB\nC");

        let mut sel = Selection::init(
            pin(&s, Point::screen(4, 0)),
            pin(&s, Point::screen(1, 1)),
            false,
        );
        sel.adjust(&s.pages, Adjustment::End);
        assert_eq!(screen_pt(&s, sel.start()), (4, 0));
        assert_eq!(screen_pt(&s, sel.end()), (9, 2));
    }

    // Port of `test "Selection: adjust beginning of line"`.
    #[test]
    fn adjust_beginning_of_line() {
        let mut s = init(8, 10, 0);
        s.test_write_string("A12 B34\nC12 D34");

        // Not at beginning of the line
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(5, 1)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::BeginningOfLine);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (0, 1));
        }

        // Already at beginning of the line
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(0, 1)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::BeginningOfLine);
            assert_eq!(screen_pt(&s, sel.start()), (5, 1));
            assert_eq!(screen_pt(&s, sel.end()), (0, 1));
        }

        // End pin moves to start pin
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(0, 1)),
                pin(&s, Point::screen(5, 1)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::BeginningOfLine);
            assert_eq!(screen_pt(&s, sel.start()), (0, 1));
            assert_eq!(screen_pt(&s, sel.end()), (0, 1));
        }
    }

    // Port of `test "Selection: adjust end of line"`.
    #[test]
    fn adjust_end_of_line() {
        let mut s = init(8, 10, 0);
        s.test_write_string("A12 B34\nC12 D34");

        // Not at end of the line
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(1, 0)),
                pin(&s, Point::screen(1, 0)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::EndOfLine);
            assert_eq!(screen_pt(&s, sel.start()), (1, 0));
            assert_eq!(screen_pt(&s, sel.end()), (7, 0));
        }

        // Already at end of the line
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(1, 0)),
                pin(&s, Point::screen(7, 0)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::EndOfLine);
            assert_eq!(screen_pt(&s, sel.start()), (1, 0));
            assert_eq!(screen_pt(&s, sel.end()), (7, 0));
        }

        // End pin moves to start pin
        {
            let mut sel = Selection::init(
                pin(&s, Point::screen(7, 0)),
                pin(&s, Point::screen(1, 0)),
                false,
            );
            sel.adjust(&s.pages, Adjustment::EndOfLine);
            assert_eq!(screen_pt(&s, sel.start()), (7, 0));
            assert_eq!(screen_pt(&s, sel.end()), (7, 0));
        }
    }

    // ---- order / topLeft / bottomRight / ordered -------------------------

    // Port of `test "Selection: order, standard"`.
    #[test]
    fn order_standard() {
        let s = init(100, 100, 1);

        // forward, multi-line
        let sel = Selection::init(
            pin(&s, Point::screen(2, 1)),
            pin(&s, Point::screen(2, 2)),
            false,
        );
        assert_eq!(sel.order(&s.pages), Order::Forward);

        // reverse, multi-line
        let sel = Selection::init(
            pin(&s, Point::screen(2, 2)),
            pin(&s, Point::screen(2, 1)),
            false,
        );
        assert_eq!(sel.order(&s.pages), Order::Reverse);

        // forward, same-line
        let sel = Selection::init(
            pin(&s, Point::screen(2, 1)),
            pin(&s, Point::screen(3, 1)),
            false,
        );
        assert_eq!(sel.order(&s.pages), Order::Forward);

        // forward, single char
        let sel = Selection::init(
            pin(&s, Point::screen(2, 1)),
            pin(&s, Point::screen(2, 1)),
            false,
        );
        assert_eq!(sel.order(&s.pages), Order::Forward);

        // reverse, single line
        let sel = Selection::init(
            pin(&s, Point::screen(2, 1)),
            pin(&s, Point::screen(1, 1)),
            false,
        );
        assert_eq!(sel.order(&s.pages), Order::Reverse);
    }

    // Port of `test "Selection: order, rectangle"`.
    #[test]
    fn order_rectangle() {
        let s = init(100, 100, 1);

        // forward (TL -> BR)
        let sel = Selection::init(
            pin(&s, Point::screen(1, 1)),
            pin(&s, Point::screen(2, 2)),
            true,
        );
        assert_eq!(sel.order(&s.pages), Order::Forward);

        // reverse (BR -> TL)
        let sel = Selection::init(
            pin(&s, Point::screen(2, 2)),
            pin(&s, Point::screen(1, 1)),
            true,
        );
        assert_eq!(sel.order(&s.pages), Order::Reverse);

        // mirrored_forward (TR -> BL)
        let sel = Selection::init(
            pin(&s, Point::screen(3, 1)),
            pin(&s, Point::screen(1, 3)),
            true,
        );
        assert_eq!(sel.order(&s.pages), Order::MirroredForward);

        // mirrored_reverse (BL -> TR)
        let sel = Selection::init(
            pin(&s, Point::screen(1, 3)),
            pin(&s, Point::screen(3, 1)),
            true,
        );
        assert_eq!(sel.order(&s.pages), Order::MirroredReverse);

        // forward, single line (left -> right)
        let sel = Selection::init(
            pin(&s, Point::screen(1, 1)),
            pin(&s, Point::screen(3, 1)),
            true,
        );
        assert_eq!(sel.order(&s.pages), Order::Forward);

        // reverse, single line (right -> left)
        let sel = Selection::init(
            pin(&s, Point::screen(3, 1)),
            pin(&s, Point::screen(1, 1)),
            true,
        );
        assert_eq!(sel.order(&s.pages), Order::Reverse);

        // forward, single column (top -> bottom)
        let sel = Selection::init(
            pin(&s, Point::screen(2, 1)),
            pin(&s, Point::screen(2, 3)),
            true,
        );
        assert_eq!(sel.order(&s.pages), Order::Forward);

        // reverse, single column (bottom -> top)
        let sel = Selection::init(
            pin(&s, Point::screen(2, 3)),
            pin(&s, Point::screen(2, 1)),
            true,
        );
        assert_eq!(sel.order(&s.pages), Order::Reverse);

        // forward, single cell
        let sel = Selection::init(
            pin(&s, Point::screen(1, 1)),
            pin(&s, Point::screen(1, 1)),
            true,
        );
        assert_eq!(sel.order(&s.pages), Order::Forward);
    }

    // Port of `test "topLeft"`.
    #[test]
    fn top_left() {
        let s = init(10, 10, 0);

        // forward
        let sel = Selection::init(
            pin(&s, Point::screen(1, 1)),
            pin(&s, Point::screen(3, 1)),
            true,
        );
        assert_eq!(screen_pt(&s, sel.top_left(&s.pages)), (1, 1));

        // reverse
        let sel = Selection::init(
            pin(&s, Point::screen(3, 1)),
            pin(&s, Point::screen(1, 1)),
            true,
        );
        assert_eq!(screen_pt(&s, sel.top_left(&s.pages)), (1, 1));

        // mirrored_forward
        let sel = Selection::init(
            pin(&s, Point::screen(3, 1)),
            pin(&s, Point::screen(1, 3)),
            true,
        );
        assert_eq!(screen_pt(&s, sel.top_left(&s.pages)), (1, 1));

        // mirrored_reverse
        let sel = Selection::init(
            pin(&s, Point::screen(1, 3)),
            pin(&s, Point::screen(3, 1)),
            true,
        );
        assert_eq!(screen_pt(&s, sel.top_left(&s.pages)), (1, 1));
    }

    // Port of `test "bottomRight"`.
    #[test]
    fn bottom_right() {
        let s = init(10, 10, 0);

        // forward
        let sel = Selection::init(
            pin(&s, Point::screen(1, 1)),
            pin(&s, Point::screen(3, 1)),
            false,
        );
        assert_eq!(screen_pt(&s, sel.bottom_right(&s.pages)), (3, 1));

        // reverse
        let sel = Selection::init(
            pin(&s, Point::screen(3, 1)),
            pin(&s, Point::screen(1, 1)),
            false,
        );
        assert_eq!(screen_pt(&s, sel.bottom_right(&s.pages)), (3, 1));

        // mirrored_forward
        let sel = Selection::init(
            pin(&s, Point::screen(3, 1)),
            pin(&s, Point::screen(1, 3)),
            true,
        );
        assert_eq!(screen_pt(&s, sel.bottom_right(&s.pages)), (3, 3));

        // mirrored_reverse
        let sel = Selection::init(
            pin(&s, Point::screen(1, 3)),
            pin(&s, Point::screen(3, 1)),
            true,
        );
        assert_eq!(screen_pt(&s, sel.bottom_right(&s.pages)), (3, 3));
    }

    // Port of `test "ordered"`.
    #[test]
    fn ordered_test() {
        let s = init(10, 10, 0);

        // forward
        {
            let sel = Selection::init(
                pin(&s, Point::screen(1, 1)),
                pin(&s, Point::screen(3, 1)),
                false,
            );
            let sel_reverse = Selection::init(
                pin(&s, Point::screen(3, 1)),
                pin(&s, Point::screen(1, 1)),
                false,
            );
            assert!(sel.ordered(&s.pages, Order::Forward).eql(&sel));
            assert!(sel.ordered(&s.pages, Order::Reverse).eql(&sel_reverse));
            assert!(sel.ordered(&s.pages, Order::MirroredForward).eql(&sel));
        }

        // reverse
        {
            let sel = Selection::init(
                pin(&s, Point::screen(3, 1)),
                pin(&s, Point::screen(1, 1)),
                false,
            );
            let sel_forward = Selection::init(
                pin(&s, Point::screen(1, 1)),
                pin(&s, Point::screen(3, 1)),
                false,
            );
            assert!(sel.ordered(&s.pages, Order::Forward).eql(&sel_forward));
            assert!(sel.ordered(&s.pages, Order::Reverse).eql(&sel));
            assert!(
                sel.ordered(&s.pages, Order::MirroredForward)
                    .eql(&sel_forward)
            );
        }

        // mirrored_forward
        {
            let sel = Selection::init(
                pin(&s, Point::screen(3, 1)),
                pin(&s, Point::screen(1, 3)),
                true,
            );
            let sel_forward = Selection::init(
                pin(&s, Point::screen(1, 1)),
                pin(&s, Point::screen(3, 3)),
                true,
            );
            let sel_reverse = Selection::init(
                pin(&s, Point::screen(3, 3)),
                pin(&s, Point::screen(1, 1)),
                true,
            );
            assert!(sel.ordered(&s.pages, Order::Forward).eql(&sel_forward));
            assert!(sel.ordered(&s.pages, Order::Reverse).eql(&sel_reverse));
            assert!(
                sel.ordered(&s.pages, Order::MirroredReverse)
                    .eql(&sel_forward)
            );
        }

        // mirrored_reverse
        {
            let sel = Selection::init(
                pin(&s, Point::screen(1, 3)),
                pin(&s, Point::screen(3, 1)),
                true,
            );
            let sel_forward = Selection::init(
                pin(&s, Point::screen(1, 1)),
                pin(&s, Point::screen(3, 3)),
                true,
            );
            let sel_reverse = Selection::init(
                pin(&s, Point::screen(3, 3)),
                pin(&s, Point::screen(1, 1)),
                true,
            );
            assert!(sel.ordered(&s.pages, Order::Forward).eql(&sel_forward));
            assert!(sel.ordered(&s.pages, Order::Reverse).eql(&sel_reverse));
            assert!(
                sel.ordered(&s.pages, Order::MirroredForward)
                    .eql(&sel_forward)
            );
        }
    }

    // ---- contains / containedRow -----------------------------------------

    // Port of `test "Selection: contains"`.
    #[test]
    fn contains() {
        let s = init(10, 10, 0);

        {
            let sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(3, 2)),
                false,
            );
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(6, 1))));
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(1, 2))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(1, 1))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(5, 2))));
        }

        // Reverse
        {
            let sel = Selection::init(
                pin(&s, Point::screen(3, 2)),
                pin(&s, Point::screen(5, 1)),
                false,
            );
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(6, 1))));
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(1, 2))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(1, 1))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(5, 2))));
        }

        // Single line
        {
            let sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(8, 1)),
                false,
            );
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(6, 1))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(2, 1))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(9, 1))));
        }
    }

    // Port of `test "Selection: contains, rectangle"`.
    #[test]
    fn contains_rectangle() {
        let s = init(15, 15, 0);

        {
            let sel = Selection::init(
                pin(&s, Point::screen(3, 3)),
                pin(&s, Point::screen(7, 9)),
                true,
            );
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(5, 6)))); // Center
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(3, 6)))); // Left border
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(7, 6)))); // Right border
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(5, 3)))); // Top border
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(5, 9)))); // Bottom border

            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(5, 2))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(5, 10))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(2, 6))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(8, 6))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(8, 3))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(2, 9))));
        }

        // Reverse
        {
            let sel = Selection::init(
                pin(&s, Point::screen(7, 9)),
                pin(&s, Point::screen(3, 3)),
                true,
            );
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(5, 6))));
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(3, 6))));
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(7, 6))));
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(5, 3))));
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(5, 9))));

            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(5, 2))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(5, 10))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(2, 6))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(8, 6))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(8, 3))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(2, 9))));
        }

        // Single line
        {
            let sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(10, 1)),
                true,
            );
            assert!(sel.contains(&s.pages, pin(&s, Point::screen(6, 1))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(2, 1))));
            assert!(!sel.contains(&s.pages, pin(&s, Point::screen(12, 1))));
        }
    }

    // Regression (upstream a9f5b7eba): a contained cache row clamps its columns
    // to the row's own page, which mid-reflow may be narrower than the pagelist.
    #[test]
    fn contained_row_clamps_mixed_width_pages() {
        let mut s = init(4, 3, 0);
        let first = s.pages.first_node();
        s.pages.split(Pin::with(first, 2, 0)).unwrap();
        s.pages.split(Pin::with(first, 1, 0)).unwrap();
        let middle = unsafe { (*first).next };
        let last = unsafe { (*middle).next };
        unsafe { (*middle).data.size.cols = 2 }; // narrower row page

        // Linear: the middle row's end clamps to middle's last column (1).
        let linear = Selection::init(Pin::with(first, 0, 1), Pin::with(last, 0, 1), false);
        let row = linear.contained_row(&s.pages, Pin::at(middle)).unwrap();
        assert!(s.pages.pin_is_valid(row.end()));
        assert_eq!((row.start().node, row.start().x), (middle, 0));
        assert_eq!((row.end().node, row.end().x), (middle, 1));

        // Rectangle: br.x = 3 clamps to 1.
        let rect = Selection::init(Pin::with(first, 0, 1), Pin::with(last, 0, 3), true);
        let row = rect.contained_row(&s.pages, Pin::at(middle)).unwrap();
        assert!(s.pages.pin_is_valid(row.end()));
        assert_eq!(row.start().x, 1);
        assert_eq!(row.end().x, 1);
    }

    // Port of `test "Selection: containedRow"`.
    #[test]
    fn contained_row() {
        let s = init(10, 5, 0);
        let cols = s.pages.cols();

        {
            let sel = Selection::init(
                pin(&s, Point::screen(5, 1)),
                pin(&s, Point::screen(3, 3)),
                false,
            );

            // Not contained
            assert!(
                sel.contained_row(&s.pages, pin(&s, Point::screen(1, 4)))
                    .is_none()
            );

            // Start line
            let r = sel
                .contained_row(&s.pages, pin(&s, Point::screen(1, 1)))
                .unwrap();
            assert_eq!(screen_pt(&s, r.start()), (5, 1));
            assert_eq!(screen_pt(&s, r.end()), (cols - 1, 1));

            // End line
            let r = sel
                .contained_row(&s.pages, pin(&s, Point::screen(2, 3)))
                .unwrap();
            assert_eq!(screen_pt(&s, r.start()), (0, 3));
            assert_eq!(screen_pt(&s, r.end()), (3, 3));

            // Middle line
            let r = sel
                .contained_row(&s.pages, pin(&s, Point::screen(2, 2)))
                .unwrap();
            assert_eq!(screen_pt(&s, r.start()), (0, 2));
            assert_eq!(screen_pt(&s, r.end()), (cols - 1, 2));
        }

        // Rectangle
        {
            let sel = Selection::init(
                pin(&s, Point::screen(3, 1)),
                pin(&s, Point::screen(6, 3)),
                true,
            );

            assert!(
                sel.contained_row(&s.pages, pin(&s, Point::screen(1, 4)))
                    .is_none()
            );

            let r = sel
                .contained_row(&s.pages, pin(&s, Point::screen(1, 1)))
                .unwrap();
            assert_eq!(screen_pt(&s, r.start()), (3, 1));
            assert_eq!(screen_pt(&s, r.end()), (6, 1));
            assert!(r.rectangle);

            let r = sel
                .contained_row(&s.pages, pin(&s, Point::screen(2, 3)))
                .unwrap();
            assert_eq!(screen_pt(&s, r.start()), (3, 3));
            assert_eq!(screen_pt(&s, r.end()), (6, 3));

            let r = sel
                .contained_row(&s.pages, pin(&s, Point::screen(2, 2)))
                .unwrap();
            assert_eq!(screen_pt(&s, r.start()), (3, 2));
            assert_eq!(screen_pt(&s, r.end()), (6, 2));
        }

        // Single-line selection
        {
            let sel = Selection::init(
                pin(&s, Point::screen(2, 1)),
                pin(&s, Point::screen(6, 1)),
                false,
            );

            assert!(
                sel.contained_row(&s.pages, pin(&s, Point::screen(1, 0)))
                    .is_none()
            );
            assert!(
                sel.contained_row(&s.pages, pin(&s, Point::screen(1, 2)))
                    .is_none()
            );

            let r = sel
                .contained_row(&s.pages, pin(&s, Point::screen(1, 1)))
                .unwrap();
            assert_eq!(screen_pt(&s, r.start()), (2, 1));
            assert_eq!(screen_pt(&s, r.end()), (6, 1));
        }
    }
}
