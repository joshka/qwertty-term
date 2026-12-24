//! What both engines are asked to format, beyond the three default formats.

use crate::esc::{encode_escaped_stream, escape_invalid_utf8};
use crate::state::{Aspect, State};

/// An output format, numbered as in `GhosttyFormatterFormat`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Emit {
    Plain,
    Vt,
    Html,
}

/// The two ends of a selection as (column, row from the top of history), and whether it is a block.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Select {
    pub start: (usize, usize),
    pub end: (usize, usize),
    pub rectangle: bool,
}

/// One call of the formatter.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Call {
    pub emit: Emit,
    pub trim: bool,
    pub unwrap: bool,
    /// Every extra there is, or none.
    pub extras: bool,
    pub select: Option<Select>,
}

impl Call {
    /// The whole screen, trimmed, without extras.
    pub fn new(emit: Emit) -> Call {
        Call {
            emit,
            trim: true,
            unwrap: false,
            extras: false,
            select: None,
        }
    }
}

/// Selections for a grid of `cols` by `rows`. The cursor position varies them between cases.
pub(crate) fn selections(cols: usize, rows: usize, cursor: (usize, usize)) -> [Select; 3] {
    let (last_col, last_row) = (cols.saturating_sub(1), rows.saturating_sub(1));
    let column = |n: usize| n % cols.max(1);
    let row = |n: usize| n % rows.max(1);
    let near = (column(cursor.0 + cols / 3), row(rows / 3 + cursor.1 / 2));
    let far = (column(cursor.0 * 2 + cols / 2), last_row - last_row / 4);
    [
        Select {
            start: near,
            end: far,
            rectangle: false,
        },
        // Dragged up and to the left, or up and to the right.
        Select {
            start: far,
            end: near,
            rectangle: true,
        },
        // Starts past the first column of the first row, and ends in the last cell.
        Select {
            start: (1.min(last_col), 0),
            end: (last_col, last_row),
            rectangle: false,
        },
    ]
}

/// Record all formatter output, calling `format` for each.
pub(crate) fn capture(
    state: &mut State,
    (cols, rows): (usize, usize),
    cursor: (usize, usize),
    format: impl Fn(&Call) -> Vec<u8>,
) {
    let text = |call: &Call| {
        let bytes = format(call);
        match call.emit {
            Emit::Vt => encode_escaped_stream(&bytes).replace("\\n", "\n"),
            Emit::Plain | Emit::Html => escape_invalid_utf8(&bytes),
        }
    };
    let formats = [
        (Aspect::Plain, Emit::Plain),
        (Aspect::Vt, Emit::Vt),
        (Aspect::Html, Emit::Html),
    ];
    let mut options = String::new();
    for (aspect, emit) in formats {
        let default = Call::new(emit);
        state.set(aspect, text(&default));

        let mut add = |name: &str, call: Call| {
            options.push_str(&format!("== {emit:?} {name}\n{}\n", text(&call)));
        };
        for (name, trim, unwrap) in [
            ("untrimmed", false, false),
            ("unwrapped", true, true),
            ("untrimmed, unwrapped", false, true),
        ] {
            add(
                name,
                Call {
                    trim,
                    unwrap,
                    ..default
                },
            );
        }
        for select in selections(cols, rows, cursor) {
            for on in [false, true] {
                // Copying uses both, so compare that and neither.
                let name = format!("{select:?}, trim and unwrap {on}");
                add(
                    &name,
                    Call {
                        trim: on,
                        unwrap: on,
                        select: Some(select),
                        ..default
                    },
                );
            }
        }
    }
    state.set(Aspect::Options, options);

    let extras = Call {
        extras: true,
        ..Call::new(Emit::Vt)
    };
    state.set(Aspect::Extras, text(&extras));
}
