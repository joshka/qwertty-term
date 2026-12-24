//! References to grid positions.
//!
//! Ports `grid_ref.zig` and `grid_ref_tracked.zig` from `src/terminal/c/` at `vt-1.1.0`.

use super::support::fill;
use super::terminal::{Wrapper, terminal_ref, wrapper};
use super::*;
use qwertty_term_vt::pagelist::{PageList, Pin};
use qwertty_term_vt::point::{Coordinate, Point as EnginePoint, Tag};
use qwertty_term_vt::terminal::ScreenKey;

pub(super) fn ref_c(pin: Pin) -> GridRef {
    let (node, x, y) = pin.into_raw();
    GridRef { node, x, y }
}

/// The pin a C grid reference names, if it has a page.
///
/// # Safety
///
/// A non-null page must come from a reference this library made, and the terminal must not have
/// changed since.
pub(super) unsafe fn pin_of(r: GridRef) -> Option<Pin> {
    // SAFETY: Upheld by the caller.
    (!r.node.is_null()).then(|| unsafe { Pin::from_raw(r.node, r.x, r.y) })
}

/// The pin behind a pointer to a reference.
///
/// # Safety
///
/// As [`pin_of`], and `r` must be null or valid.
pub(super) unsafe fn pin_at(r: *const GridRef) -> Option<Pin> {
    // SAFETY: Upheld by the caller.
    unsafe { r.as_ref().and_then(|r| pin_of(*r)) }
}

pub(super) fn tag_of(tag: PointTag::Type) -> Option<Tag> {
    Some(match tag {
        PointTag::ACTIVE => Tag::Active,
        PointTag::VIEWPORT => Tag::Viewport,
        PointTag::SCREEN => Tag::Screen,
        PointTag::HISTORY => Tag::History,
        _ => return None,
    })
}

pub(super) fn point_of(p: Point) -> Option<EnginePoint> {
    let tag = tag_of(p.tag)?;
    // SAFETY: Every field of the union is plain bytes, and every tag uses `coordinate`.
    let at = unsafe { p.value.coordinate };
    Some(EnginePoint::new(tag, Coordinate::new(at.x, at.y)))
}

pub unsafe extern "C" fn ghostty_grid_ref_cell(
    ref_: *const GridRef,
    out_cell: *mut Cell,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(pin) = pin_at(ref_) else {
            return Result::INVALID_VALUE;
        };
        if let Some(out) = out_cell.as_mut() {
            *out = pin.read().1.cval();
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_grid_ref_row(
    ref_: *const GridRef,
    out_row: *mut Row,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(pin) = pin_at(ref_) else {
            return Result::INVALID_VALUE;
        };
        if let Some(out) = out_row.as_mut() {
            *out = pin.read().0.cval();
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_grid_ref_graphemes(
    ref_: *const GridRef,
    buf: *mut u32,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(pin) = pin_at(ref_) else {
            return Result::INVALID_VALUE;
        };
        let cell = pin.read().1;
        let mut codepoints = Vec::new();
        if cell.has_text() {
            codepoints.push(cell.codepoint());
            codepoints.extend_from_slice(pin.extra_codepoints());
        }
        fill(&codepoints, buf, buf_len, out_written)
    }
}

pub unsafe extern "C" fn ghostty_grid_ref_hyperlink_uri(
    ref_: *const GridRef,
    buf: *mut u8,
    buf_len: usize,
    out_written: *mut usize,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(pin) = pin_at(ref_) else {
            return Result::INVALID_VALUE;
        };
        fill(
            &pin.hyperlink_uri().unwrap_or_default(),
            buf,
            buf_len,
            out_written,
        )
    }
}

pub unsafe extern "C" fn ghostty_grid_ref_style(
    ref_: *const GridRef,
    out_style: *mut Style,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(pin) = pin_at(ref_) else {
            return Result::INVALID_VALUE;
        };
        if let Some(out) = out_style.as_mut() {
            *out = basic::style_c(&pin.style());
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_terminal_grid_ref(
    terminal: Terminal,
    point: Point,
    out_ref: *mut GridRef,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(t) = terminal_ref(terminal) else {
            return Result::INVALID_VALUE;
        };
        let Some(pin) = point_of(point).and_then(|p| t.screen().pages.pin(p)) else {
            return Result::INVALID_VALUE;
        };
        if let Some(out) = out_ref.as_mut() {
            *out = ref_c(pin);
        }
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_terminal_point_from_grid_ref(
    terminal: Terminal,
    ref_: *const GridRef,
    tag: PointTag::Type,
    out: *mut PointCoordinate,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(t), Some(pin), Some(tag)) = (terminal_ref(terminal), pin_at(ref_), tag_of(tag))
        else {
            return Result::INVALID_VALUE;
        };
        write_point(&t.screen().pages, pin, tag, out)
    }
}

/// # Safety
///
/// `out` must be null or writable, and `pin` valid.
unsafe fn write_point(
    pages: &PageList,
    pin: Pin,
    tag: Tag,
    out: *mut PointCoordinate,
) -> Result::Type {
    let Some(point) = pages.point_from_pin(tag, pin) else {
        return Result::NO_VALUE;
    };
    // SAFETY: Upheld by the caller.
    if let Some(out) = unsafe { out.as_mut() } {
        out.x = point.coord.x;
        out.y = point.coord.y;
    }
    Result::SUCCESS
}

/// A position that follows its cell as the grid changes.
pub(super) struct Tracked {
    /// Null once the terminal is freed.
    terminal: Terminal,
    key: ScreenKey,
    /// Differs from the screen's own count when the screen has been replaced, and the pin freed.
    generation: usize,
    pin: *mut Pin,
}

impl Tracked {
    /// Start tracking a point on the active screen.
    fn new(terminal: Terminal, w: &Wrapper, point: Point) -> Option<Self> {
        // SAFETY: `w` is the live terminal, and no other reference to it is in use.
        let t = unsafe { &mut w.handler().terminal };
        let pin = t.screen().pages.pin(point_of(point)?)?;
        let key = t.screens.active_key();
        Some(Self {
            terminal,
            key,
            generation: t.screens.generation(key),
            pin: t.screen_mut().pages.track_pin(pin),
        })
    }

    /// The page list that owns the pin, unless its screen is gone.
    ///
    /// # Safety
    ///
    /// No other reference to the terminal may be in use.
    unsafe fn pages(&self) -> Option<&mut PageList> {
        // SAFETY: The terminal clears `terminal` when it is freed.
        let t = unsafe { terminal_ref(self.terminal)? };
        if t.screens.generation(self.key) != self.generation {
            return None;
        }
        t.screens.get_mut(self.key).map(|s| &mut s.pages)
    }

    /// The pin and its page list, unless the cell was discarded.
    ///
    /// # Safety
    ///
    /// As [`Tracked::pages`].
    unsafe fn pin(&self) -> Option<(&mut PageList, Pin)> {
        // SAFETY: The page list keeps tracked pins alive.
        unsafe {
            let pages = self.pages()?;
            let pin = *self.pin;
            (!pin.garbage).then_some((pages, pin))
        }
    }

    /// Stop tracking.
    ///
    /// # Safety
    ///
    /// As [`Tracked::pages`].
    pub(super) unsafe fn untrack(&self) {
        // SAFETY: Upheld by the caller.
        if let Some(pages) = unsafe { self.pages() } {
            pages.untrack_pin(self.pin);
        }
    }

    /// Detach a reference that outlives its terminal.
    ///
    /// # Safety
    ///
    /// `this` must be live.
    pub(super) unsafe fn detach(this: *mut Self) {
        // SAFETY: Upheld by the caller.
        unsafe { (*this).terminal = core::ptr::null_mut() };
    }
}

pub unsafe extern "C" fn ghostty_terminal_grid_ref_track(
    terminal: Terminal,
    point: Point,
    out_ref: *mut TrackedGridRef,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(w), Some(out)) = (wrapper(terminal), out_ref.as_mut()) else {
            return Result::INVALID_VALUE;
        };
        *out = core::ptr::null_mut();
        let Some(tracked) = Tracked::new(terminal, w, point) else {
            return Result::INVALID_VALUE;
        };
        let result = support::new_handle(out, tracked);
        w.tracked.borrow_mut().insert(out.cast());
        result
    }
}

pub unsafe extern "C" fn ghostty_tracked_grid_ref_free(ref_: TrackedGridRef) {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(tracked) = ref_.cast::<Tracked>().as_ref() else {
            return;
        };
        if let Some(w) = wrapper(tracked.terminal) {
            w.tracked.borrow_mut().remove(&ref_.cast());
        }
        tracked.untrack();
        support::free_handle::<Tracked, _>(ref_);
    }
}

pub unsafe extern "C" fn ghostty_tracked_grid_ref_has_value(ref_: TrackedGridRef) -> bool {
    // SAFETY: Upheld by the caller.
    unsafe {
        ref_.cast::<Tracked>()
            .as_ref()
            .is_some_and(|r| r.pin().is_some())
    }
}

pub unsafe extern "C" fn ghostty_tracked_grid_ref_point(
    ref_: TrackedGridRef,
    tag: PointTag::Type,
    out_point: *mut PointCoordinate,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(tracked), Some(tag)) = (ref_.cast::<Tracked>().as_ref(), tag_of(tag)) else {
            return Result::INVALID_VALUE;
        };
        match tracked.pin() {
            Some((pages, pin)) => write_point(pages, pin, tag, out_point),
            None => Result::NO_VALUE,
        }
    }
}

pub unsafe extern "C" fn ghostty_tracked_grid_ref_set(
    ref_: TrackedGridRef,
    terminal: Terminal,
    point: Point,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(tracked), Some(w)) = (ref_.cast::<Tracked>().as_mut(), wrapper(terminal)) else {
            return Result::INVALID_VALUE;
        };
        if tracked.terminal != terminal {
            return Result::INVALID_VALUE;
        }
        let Some(next) = Tracked::new(terminal, w, point) else {
            return Result::INVALID_VALUE;
        };
        tracked.untrack();
        *tracked = next;
    }
    Result::SUCCESS
}

pub unsafe extern "C" fn ghostty_tracked_grid_ref_snapshot(
    ref_: TrackedGridRef,
    out_ref: *mut GridRef,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let Some(tracked) = ref_.cast::<Tracked>().as_ref() else {
            return Result::INVALID_VALUE;
        };
        let Some((_, pin)) = tracked.pin() else {
            return Result::NO_VALUE;
        };
        if let Some(out) = out_ref.as_mut() {
            *out = ref_c(pin);
        }
    }
    Result::SUCCESS
}
