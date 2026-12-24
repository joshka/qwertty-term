//! What a person does to a finished screen: scroll back, select, resize, and return to the bottom.
//!
//! The `view` aspect is what the render state has to draw after each of these. They run after every
//! other aspect was captured, because they change the terminal.

use std::fmt::Write as _;

use crate::format::{Select, selections};
use crate::render::Drawing;
use crate::state::{Aspect, State};

/// One thing to do before the next update of the render state.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Act {
    /// Ask for rows above and below the viewport.
    Overscan(u16, u16),
    Select(Option<Select>),
    Scroll(Scroll),
    Feed(&'static [u8]),
    Resize(u16, u16),
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum Scroll {
    Top,
    Bottom,
    Delta(isize),
    /// To a row, counted from the top of history.
    Row(usize),
    /// By prompts.
    Prompt(isize),
}

/// Record the `view` aspect. `act` does one thing, updates the render state and returns the
/// dirty rows and what there is to draw.
pub(crate) fn capture(
    state: &mut State,
    (cols, rows): (u16, u16),
    total: usize,
    cursor: (usize, usize),
    mut act: impl FnMut(Act) -> (String, Drawing),
) {
    let [text, block, all] = selections(usize::from(cols), total, cursor);
    let acts = [
        Act::Overscan(2, 1),
        Act::Select(Some(text)),
        Act::Scroll(Scroll::Delta(-2)),
        Act::Select(Some(block)),
        Act::Scroll(Scroll::Top),
        Act::Scroll(Scroll::Row(total / 3)),
        Act::Scroll(Scroll::Prompt(-1)),
        Act::Select(Some(all)),
        // The selection and the scrolled view have to follow their text from here on.
        Act::Feed(b"\r\nab\r\n"),
        Act::Resize(cols + 3, rows),
        Act::Resize(cols, rows + 1),
        Act::Overscan(0, 0),
        Act::Select(None),
        Act::Scroll(Scroll::Bottom),
    ];
    let mut out = String::new();
    for next in acts {
        let (dirty, drawing) = act(next);
        let _ = write!(out, "== {next:?}\n{dirty}{}", drawing.text());
    }
    state.set(Aspect::View, out);
}
