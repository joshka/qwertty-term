//! What a renderer sees: the 1.1 render state, updated after every step of a case.
//!
//! The `render` aspect is everything there is to draw at the end. The `dirty` aspect is what each
//! update said had changed: a renderer draws the wrong thing if a row is missing, and wastes time
//! if there are too many. The `row-ids` aspect is which rows kept their identity, for example
//! `3<4` for a row that was row 4 before the update and `5new` for one that was not there.

use std::fmt::Write as _;

use crate::state::{Aspect, State};

/// The result of an update, with rows from top to bottom.
pub(crate) struct Update {
    /// 0 for nothing, 1 for some rows, 2 for everything.
    pub dirty: u32,
    /// Whether each row is dirty, and its identity.
    pub rows: Vec<(bool, [u64; 2])>,
    /// Changes when the image placements do.
    pub images: u64,
}

/// Every update of a case as text.
#[derive(Default)]
pub(crate) struct UpdateLog {
    count: usize,
    ids: Vec<[u64; 2]>,
    images: u64,
    dirty: String,
    moved: String,
}

impl UpdateLog {
    /// Add an update.
    pub fn push(&mut self, update: Update) {
        let kind = ["clean", "partial", "full"][update.dirty as usize];
        let _ = write!(self.dirty, "{}: {kind}", self.count);
        let _ = write!(self.moved, "{}:", self.count);
        for (y, (dirty, id)) in update.rows.iter().enumerate() {
            if *dirty {
                let _ = write!(self.dirty, " {y}");
            }
            // IDs differ between engines, so print where a row was before rather than its ID.
            match self.ids.iter().position(|old| old == id) {
                Some(before) if before == y => {}
                Some(before) => {
                    let _ = write!(self.moved, " {y}<{before}");
                }
                None => {
                    let _ = write!(self.moved, " {y}new");
                }
            }
        }
        if update.images != self.images {
            self.dirty.push_str(" images");
        }
        self.dirty.push('\n');
        self.moved.push('\n');
        self.count += 1;
        self.images = update.images;
        self.ids = update.rows.into_iter().map(|(_, id)| id).collect();
    }

    /// The dirty rows since the last call.
    pub fn take_dirty(&mut self) -> String {
        std::mem::take(&mut self.dirty)
    }

    /// Record both aspects.
    ///
    /// Later updates are numbered from zero, and still compared with the last one.
    pub fn finish(&mut self, state: &mut State) {
        state.set(Aspect::Dirty, std::mem::take(&mut self.dirty));
        state.set(Aspect::RowIds, std::mem::take(&mut self.moved));
        self.count = 0;
    }
}

/// An image to draw: the values in `GhosttyRenderStateImageData` from `LAYER` to `KITTY_KIND`.
pub(crate) type ImageValues = [i64; 16];

/// Everything there is to draw.
pub(crate) struct Drawing {
    pub size: (u16, u16),
    /// Rows captured above and below the viewport.
    pub overscan: (u16, u16),
    /// Position in the viewport, and whether it is on the second half of a wide character.
    pub cursor: Option<(u16, u16, bool)>,
    /// Shape, visible, blinking, password input.
    pub cursor_look: (u32, bool, bool, bool),
    pub foreground: (u8, u8, u8),
    pub background: (u8, u8, u8),
    pub cursor_color: Option<(u8, u8, u8)>,
    /// [`row_text`] of each row.
    pub rows: String,
    /// Image ID and the rest of its values.
    pub images: Vec<(u32, ImageValues)>,
}

/// A row at `y` in the viewport, or nothing if it has no `cells` and no `selected` columns.
pub(crate) fn row_text(y: i32, cells: &str, selected: Option<(u16, u16)>) -> String {
    let selected = selected.map(|(start, end)| format!(" selected {start}-{end}"));
    if cells.is_empty() && selected.is_none() {
        return String::new();
    }
    format!("{y}{cells}{}\n", selected.unwrap_or_default())
}

impl Drawing {
    pub fn text(mut self) -> String {
        self.images.sort_unstable();
        let mut out = format!(
            "size {:?} overscan {:?}\ncursor {:?} look {:?}\ncolors {:?} {:?} {:?}\n{}",
            self.size,
            self.overscan,
            self.cursor,
            self.cursor_look,
            self.foreground,
            self.background,
            self.cursor_color,
            self.rows
        );
        const NAMES: [&str; 16] = [
            "layer",
            "z",
            "col",
            "row",
            "cols",
            "rows",
            "offset_x",
            "offset_y",
            "width",
            "height",
            "source_x",
            "source_y",
            "source_width",
            "source_height",
            "placement",
            "kind",
        ];
        for (id, values) in &self.images {
            let _ = write!(out, "image {id}");
            for (name, value) in NAMES.iter().zip(values) {
                let _ = write!(out, " {name}={value}");
            }
            out.push('\n');
        }
        out
    }
}
