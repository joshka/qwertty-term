//! Read-only access to the stored grid, for comparing this engine with another one.
//!
//! [`crate::snapshot`] is the API for drawing a terminal, and it folds some stored detail away
//! (for example, it treats both kinds of wide-character spacer alike). This module copies the
//! grid out as it is stored. It is for `vt-diff` and tests, and is not a stable API.

use crate::page::hyperlink::LinkKey;
use crate::page::style::{DEFAULT_ID, Style};
use crate::page::{Cell, ContentTag, SemanticPrompt};
use crate::pagelist::{Direction, PageList};
use crate::point::{Coordinate, Point, Tag};

/// One stored row, oldest first in [`screen_rows`].
#[derive(Clone)]
pub struct InspectRow {
    /// The row continues on the next one.
    pub wrap: bool,
    /// The row continues the previous one.
    pub wrap_continuation: bool,
    /// The shell-integration mark on the row.
    pub semantic_prompt: SemanticPrompt,
    /// The row may hold Kitty graphics placeholders.
    pub kitty_virtual_placeholder: bool,
    /// The row or its page has changed since it was last drawn.
    pub dirty: bool,
    /// Every cell in the row.
    pub cells: Vec<InspectCell>,
}

/// One stored cell with its style, grapheme and hyperlink looked up.
#[derive(Clone)]
pub struct InspectCell {
    /// The cell's own bits.
    pub cell: Cell,
    /// Codepoints after the first one in the cell.
    pub extra_codepoints: Vec<u32>,
    /// The style the cell refers to.
    pub style: Style,
    /// The hyperlink the cell refers to.
    pub link: Option<LinkKey>,
}

/// Copy out every row of `pages`, including scrollback.
pub fn screen_rows(pages: &PageList) -> Vec<InspectRow> {
    let top = Point::new(Tag::Screen, Coordinate { x: 0, y: 0 });
    let mut rows = Vec::new();
    let mut it = pages.row_iterator(Direction::RightDown, top, None);
    // SAFETY: the iterator yields pins into live pages, `pages` is borrowed for the whole loop,
    // and every cell pointer is inside the row it was read from.
    unsafe {
        while let Some(pin) = it.next() {
            let (row_ptr, _) = pin.row_and_cell();
            let page = pages.node_data(pin.node);
            let row = *row_ptr;
            let first = page.get_cells(row_ptr) as *const Cell;
            let cells = (0..page.size.cols as usize)
                .map(|x| {
                    let ptr = first.add(x);
                    let cell = *ptr;
                    let extra_codepoints = if cell.content_tag() == ContentTag::CodepointGrapheme {
                        page.lookup_grapheme(ptr)
                            .map(|cps| (*cps).to_vec())
                            .unwrap_or_default()
                    } else {
                        Vec::new()
                    };
                    let style = if cell.style_id() == DEFAULT_ID {
                        Style::default()
                    } else {
                        *page.style_by_id(cell.style_id())
                    };
                    let link = cell.hyperlink().then(|| page.hyperlink_key(ptr)).flatten();
                    InspectCell {
                        cell,
                        extra_codepoints,
                        style,
                        link,
                    }
                })
                .collect();
            rows.push(InspectRow {
                wrap: row.wrap(),
                wrap_continuation: row.wrap_continuation(),
                semantic_prompt: row.semantic_prompt(),
                kitty_virtual_placeholder: row.kitty_virtual_placeholder(),
                dirty: page.dirty || row.dirty(),
                cells,
            });
        }
    }
    rows
}
