//! Selecting words, lines and output, and working with selections.
//!
//! Ports `src/terminal/c/selection.zig` at `vt-1.1.0`.

use super::grid::{pin_at, pin_of, point_of, ref_c};
use super::support::{put, sized_ok};
use super::terminal::terminal_ref;
use super::*;
use qwertty_term_vt::screen::selection::{Adjustment, Order, Selection as EngineSelection};
use qwertty_term_vt::screen::{DEFAULT_LINE_WHITESPACE, DEFAULT_WORD_BOUNDARIES, SelectLine};

pub(super) fn selection_c(sel: &EngineSelection) -> Selection {
    Selection {
        start: ref_c(sel.start()),
        end: ref_c(sel.end()),
        rectangle: sel.rectangle,
    }
}

/// # Safety
///
/// `sel` must be null or valid, with references as for `pin_of`.
pub(super) unsafe fn selection_of(sel: *const Selection) -> Option<EngineSelection> {
    // SAFETY: Upheld by the caller.
    unsafe {
        let sel = sel.as_ref()?;
        Some(EngineSelection::init(
            pin_of(sel.start)?,
            pin_of(sel.end)?,
            sel.rectangle,
        ))
    }
}

/// Write a found selection.
///
/// # Safety
///
/// `out` must be null or writable.
pub(super) unsafe fn found(out: *mut Selection, sel: Option<EngineSelection>) -> Result::Type {
    match sel {
        // SAFETY: Upheld by the caller.
        Some(sel) => unsafe { put(out.cast(), selection_c(&sel)) },
        None => Result::NO_VALUE,
    }
}

/// A caller's set of codepoints, or `default` when there is none. An empty set is still a set.
///
/// # Safety
///
/// `ptr` must be null or valid for `len` elements.
unsafe fn codepoints<'a>(ptr: *const u32, len: usize, default: &'a [u32]) -> Option<&'a [u32]> {
    if ptr.is_null() {
        return (len == 0).then_some(default);
    }
    // SAFETY: Upheld by the caller.
    unsafe { support::slice(ptr, len) }
}

pub unsafe extern "C" fn ghostty_terminal_select_word(
    terminal: Terminal,
    options: *const TerminalSelectWordOptions,
    out_selection: *mut Selection,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(t), Some(o), false) = (
            terminal_ref(terminal),
            options
                .as_ref()
                .filter(|o| sized_ok::<TerminalSelectWordOptions>(o.size)),
            out_selection.is_null(),
        ) else {
            return Result::INVALID_VALUE;
        };
        let (Some(set), Some(pin)) = (
            codepoints(
                o.boundary_codepoints,
                o.boundary_codepoints_len,
                &DEFAULT_WORD_BOUNDARIES,
            ),
            pin_of(o.ref_),
        ) else {
            return Result::INVALID_VALUE;
        };
        found(out_selection, t.screen().select_word(pin, set))
    }
}

pub unsafe extern "C" fn ghostty_terminal_select_word_between(
    terminal: Terminal,
    options: *const TerminalSelectWordBetweenOptions,
    out_selection: *mut Selection,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(t), Some(o), false) = (
            terminal_ref(terminal),
            options
                .as_ref()
                .filter(|o| sized_ok::<TerminalSelectWordBetweenOptions>(o.size)),
            out_selection.is_null(),
        ) else {
            return Result::INVALID_VALUE;
        };
        let (Some(set), Some(start), Some(end)) = (
            codepoints(
                o.boundary_codepoints,
                o.boundary_codepoints_len,
                &DEFAULT_WORD_BOUNDARIES,
            ),
            pin_of(o.start),
            pin_of(o.end),
        ) else {
            return Result::INVALID_VALUE;
        };
        found(
            out_selection,
            t.screen().select_word_between(start, end, set),
        )
    }
}

pub unsafe extern "C" fn ghostty_terminal_select_line(
    terminal: Terminal,
    options: *const TerminalSelectLineOptions,
    out_selection: *mut Selection,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(t), Some(o), false) = (
            terminal_ref(terminal),
            options
                .as_ref()
                .filter(|o| sized_ok::<TerminalSelectLineOptions>(o.size)),
            out_selection.is_null(),
        ) else {
            return Result::INVALID_VALUE;
        };
        let (Some(whitespace), Some(pin)) = (
            codepoints(o.whitespace, o.whitespace_len, &DEFAULT_LINE_WHITESPACE),
            pin_of(o.ref_),
        ) else {
            return Result::INVALID_VALUE;
        };
        let line = SelectLine {
            pin,
            whitespace: Some(whitespace),
            semantic_prompt_boundary: o.semantic_prompt_boundary,
        };
        found(out_selection, t.screen().select_line(line))
    }
}

pub unsafe extern "C" fn ghostty_terminal_select_all(
    terminal: Terminal,
    out_selection: *mut Selection,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        match terminal_ref(terminal) {
            Some(t) if !out_selection.is_null() => found(out_selection, t.screen().select_all()),
            _ => Result::INVALID_VALUE,
        }
    }
}

pub unsafe extern "C" fn ghostty_terminal_select_output(
    terminal: Terminal,
    ref_: *const GridRef,
    out_selection: *mut Selection,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        match (terminal_ref(terminal), pin_at(ref_)) {
            (Some(t), Some(pin)) if !out_selection.is_null() => {
                found(out_selection, t.screen().select_output(pin))
            }
            _ => Result::INVALID_VALUE,
        }
    }
}

pub unsafe extern "C" fn ghostty_terminal_selection_adjust(
    terminal: Terminal,
    selection: *mut Selection,
    adjustment: SelectionAdjust::Type,
) -> Result::Type {
    use SelectionAdjust as A;
    let adjustment = match adjustment {
        A::LEFT => Adjustment::Left,
        A::RIGHT => Adjustment::Right,
        A::UP => Adjustment::Up,
        A::DOWN => Adjustment::Down,
        A::HOME => Adjustment::Home,
        A::END => Adjustment::End,
        A::PAGE_UP => Adjustment::PageUp,
        A::PAGE_DOWN => Adjustment::PageDown,
        A::BEGINNING_OF_LINE => Adjustment::BeginningOfLine,
        A::END_OF_LINE => Adjustment::EndOfLine,
        _ => return Result::INVALID_VALUE,
    };
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(t), Some(mut sel)) = (terminal_ref(terminal), selection_of(selection)) else {
            return Result::INVALID_VALUE;
        };
        sel.adjust(t.screen().pages(), adjustment);
        put(selection.cast(), selection_c(&sel))
    }
}

pub unsafe extern "C" fn ghostty_terminal_selection_order(
    terminal: Terminal,
    selection: *const Selection,
    out_order: *mut SelectionOrder::Type,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(t), Some(sel)) = (terminal_ref(terminal), selection_of(selection)) else {
            return Result::INVALID_VALUE;
        };
        let order = match sel.order(t.screen().pages()) {
            Order::Forward => SelectionOrder::FORWARD,
            Order::Reverse => SelectionOrder::REVERSE,
            Order::MirroredForward => SelectionOrder::MIRRORED_FORWARD,
            Order::MirroredReverse => SelectionOrder::MIRRORED_REVERSE,
        };
        put(out_order.cast(), order)
    }
}

pub unsafe extern "C" fn ghostty_terminal_selection_ordered(
    terminal: Terminal,
    selection: *const Selection,
    desired: SelectionOrder::Type,
    out_selection: *mut Selection,
) -> Result::Type {
    let desired = match desired {
        SelectionOrder::FORWARD => Order::Forward,
        SelectionOrder::REVERSE => Order::Reverse,
        SelectionOrder::MIRRORED_FORWARD => Order::MirroredForward,
        SelectionOrder::MIRRORED_REVERSE => Order::MirroredReverse,
        _ => return Result::INVALID_VALUE,
    };
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(t), Some(sel)) = (terminal_ref(terminal), selection_of(selection)) else {
            return Result::INVALID_VALUE;
        };
        let ordered = sel.ordered(t.screen().pages(), desired);
        put(out_selection.cast(), selection_c(&ordered))
    }
}

pub unsafe extern "C" fn ghostty_terminal_selection_contains(
    terminal: Terminal,
    selection: *const Selection,
    point: Point,
    out_contains: *mut bool,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (Some(t), Some(sel)) = (terminal_ref(terminal), selection_of(selection)) else {
            return Result::INVALID_VALUE;
        };
        let pages = t.screen().pages();
        let Some(pin) = point_of(point).and_then(|p| pages.pin(p)) else {
            return Result::INVALID_VALUE;
        };
        put(out_contains.cast(), sel.contains(pages, pin))
    }
}

pub unsafe extern "C" fn ghostty_terminal_selection_equal(
    terminal: Terminal,
    a: *const Selection,
    b: *const Selection,
    out_equal: *mut bool,
) -> Result::Type {
    // SAFETY: Upheld by the caller.
    unsafe {
        let (false, Some(a), Some(b)) = (terminal.is_null(), selection_of(a), selection_of(b))
        else {
            return Result::INVALID_VALUE;
        };
        put(out_equal.cast(), a.eql(&b))
    }
}
