//! Allocate from the actual contents, never from wire capacity hints.
use super::*;
use crate::pagelist::PageList;
use page::{HyperlinkInsertId, Page};
use std::borrow::Cow;

/// Bounds the memory of all pages restored into one terminal. A few bytes can
/// describe a page that owns a standard allocation, so memory past the first
/// `BASE` bytes has to be paid for by rows and cells that the snapshot holds.
pub(in crate::snapshot_format) struct Budget(usize);

impl Budget {
    const BASE: usize = 256 * 1024 * 1024;
    /// Native bytes per stored cell. The three bytes of a row's header count as
    /// three cells.
    const PER_CELL: usize = 64;
    /// A row also pays for its own cells up to this width, even if it is blank.
    /// So history of any length fits, but a few bytes can't buy 65,535 columns.
    const FREE_COLS: u16 = 512;

    pub(in crate::snapshot_format) fn new() -> Self {
        Self(Self::BASE)
    }

    #[cfg(test)]
    pub(in crate::snapshot_format) fn empty() -> Self {
        Self(0)
    }

    fn pay(&mut self, rows: &[Row], cols: u16) {
        let cells: usize = rows.iter().map(|row| row.cells.len() + 3).sum();
        let blank = rows.len() * usize::from(cols.min(Self::FREE_COLS)) * size_of::<page::Cell>();
        self.0 = self.0.saturating_add(cells * Self::PER_CELL + blank);
    }
}

/// Build native pages for one wire page, oldest first. This is one page unless
/// it has more cells than a style or link can count references to. Upstream
/// never writes such a page, but accepts it and lets the count overflow.
///
/// The pages are `cols` wide, whatever the wire page is. Upstream keeps its
/// width, but its renderer asserts that the widths match (render.zig:1208), and
/// other readers index past the end of a narrower page.
///
/// `fill` leaves room for new rows in the last page (PageList.fillPooled).
pub(in crate::snapshot_format) fn native(
    rows: &[Row],
    cols: u16,
    fill: bool,
    budget: &mut Budget,
) -> Result<Vec<Page>> {
    let width = rows.first().ok_or(Error::Invalid("empty page"))?.cols;
    if width == 0 || cols == 0 {
        return Err(Error::Invalid("page dimensions"));
    }
    if rows.iter().any(|row| row.cols != width) {
        return Err(Error::Invalid("inconsistent page widths"));
    }
    budget.pay(rows, cols);
    let rows: Cow<[Row]> = if width == cols {
        rows.into()
    } else {
        rows.iter().map(|row| fit_width(row, cols)).collect()
    };
    let chunks = rows.chunks((page::MAX_CELL_REFS / usize::from(cols)).max(1));
    let last = chunks.len() - 1;
    chunks
        .enumerate()
        .map(|(i, rows)| build(rows, budget, fill && i == last))
        .collect()
}

/// Pad or cut a row like a resize without reflow (PageList.resizeWithoutReflow).
fn fit_width(row: &Row, cols: u16) -> Row {
    let width = usize::from(cols);
    let mut cells = row.cells[..row.cells.len().min(width)].to_vec();
    if let Some(last) = cells.last_mut() {
        // The first half of a wide character that is cut in two, or a spacer
        // that is no longer in the last column.
        let cut = row.cols > cols && row.cells.len() >= width && last.wide == Wide::Wide;
        if cut || (row.cols < cols && last.wide == Wide::SpacerHead) {
            *last = Cell::default();
        }
    }
    Row {
        cols,
        cells,
        wrap: row.wrap,
        wrap_continuation: row.wrap_continuation,
        semantic_prompt: row.semantic_prompt,
    }
}

/// Prepend the pages of one wire page. Returns false, and adds nothing, if they
/// exceed the scrollback limits or the budget. Older pages can't follow then.
pub(in crate::snapshot_format) fn prepend(
    list: &mut PageList,
    rows: &[Row],
    budget: &mut Budget,
    compress: bool,
) -> Result<bool> {
    let pages = match native(rows, list.cols(), false, budget) {
        Err(Error::LimitExceeded) => return Ok(false),
        pages => pages?,
    };
    let bytes: usize = pages.iter().map(Page::byte_len).sum();
    Ok(
        list.page_size_bytes().saturating_add(bytes) <= list.max_size()
            && list.total_rows() - usize::from(list.rows()) + rows.len() <= list.max_lines()
            && pages
                .into_iter()
                .rev()
                .all(|p| list.prepend_history(p, compress)),
    )
}

fn build(rows: &[Row], budget: &mut Budget, fill: bool) -> Result<Page> {
    let cols = rows.first().ok_or(Error::Invalid("empty page"))?.cols;
    if cols == 0 || rows.len() > u16::MAX as usize {
        return Err(Error::Invalid("page dimensions"));
    }
    let mut encoder = encode::Encoder::default();
    for (y, row) in rows.iter().enumerate() {
        encoder.row(row, y as u16)?;
    }
    let mut cap = encoder.capacity(cols, rows.len() as u16)?;
    // Like a pooled page, a small one owns a whole standard allocation, so the
    // scrollback byte limit counts it the same way.
    let std_size = page::size_of_std_page();
    if fill && page::layout_total_size(cap) <= std_size {
        cap = cap.fit_rows(std_size).unwrap_or(cap);
    }
    crate::snapshot_format::charge(&mut budget.0, page::layout_total_size(cap).max(std_size))?;
    let mut p = Page::init_at_least(cap, std_size);
    p.size.rows = rows.len() as u16;
    let mut links = HashMap::new();
    for (y, row) in rows.iter().enumerate() {
        let r = p.get_row(y);
        // SAFETY: each row and its checked cell prefix belong to this
        // newly allocated fixed-size page. No operation below relocates it.
        unsafe {
            (*r).set_wrap(row.wrap);
            (*r).set_wrap_continuation(row.wrap_continuation);
            (*r).set_semantic_prompt(row.semantic_prompt);
            (*r).mark_written();
            for (x, c) in row.cells.iter().enumerate() {
                let (_, dst) = p.get_row_and_cell(x, y);
                match c.content {
                    Content::Codepoint(ch) => (*dst).set_codepoint(ch as u32),
                    Content::Palette(i) => (*dst).set_color_palette(i),
                    Content::Rgb(rgb) => (*dst).set_color_rgb(rgb.r, rgb.g, rgb.b),
                }
                (*dst).set_wide(c.wide);
                (*dst).set_protected(c.protected);
                (*dst).set_semantic_content(c.semantic_content);
                if (*dst).codepoint() == crate::kitty::unicode::PLACEHOLDER {
                    (*r).set_kitty_virtual_placeholder(true);
                }
            }
            // Finish all wide pairs before any managed operation checks integrity.
            for (x, c) in row.cells.iter().enumerate() {
                let (_, dst) = p.get_row_and_cell(x, y);
                let mem = p.memory_mut();
                if !c.style.is_default() {
                    let id = p
                        .styles()
                        .add(mem, c.style)
                        .map_err(|_| Error::Invalid("page style"))?;
                    // Only a single row of the maximum width gets here.
                    if usize::from(p.styles().ref_count(mem, id)) > page::MAX_CELL_REFS {
                        return Err(Error::LimitExceeded);
                    }
                    (*dst).set_style_id(id);
                    (*r).set_styled(true);
                }
                if let Some(link) = &c.link {
                    let key = match link.as_ref() {
                        LinkKey::Explicit(id, u) => encode::Link::Explicit(id, u),
                        LinkKey::Implicit(id, u) => encode::Link::Implicit(*id, u),
                    };
                    let id = if let Some(&id) = links.get(&key) {
                        p.hyperlink_set_mut().use_id(mem, id);
                        id
                    } else {
                        let (uri, kind) = match link.as_ref() {
                            LinkKey::Implicit(id, uri) => (uri, HyperlinkInsertId::Implicit(*id)),
                            LinkKey::Explicit(id, uri) => (uri, HyperlinkInsertId::Explicit(id)),
                        };
                        let id = p
                            .insert_hyperlink(uri, kind)
                            .map_err(|_| Error::Invalid("page hyperlink"))?;
                        links.insert(key, id);
                        id
                    };
                    if usize::from(p.hyperlink_set_mut().ref_count(mem, id)) > page::MAX_CELL_REFS {
                        return Err(Error::LimitExceeded);
                    }
                    p.set_hyperlink(r, dst, id)
                        .map_err(|_| Error::Invalid("hyperlink map"))?;
                }
                if !c.graphemes.is_empty() {
                    let cps: Vec<_> = c.graphemes.iter().map(|&cp| cp as u32).collect();
                    p.set_graphemes(r, dst, &cps)
                        .map_err(|_| Error::Invalid("page grapheme"))?;
                }
            }
        }
    }
    Ok(p)
}
