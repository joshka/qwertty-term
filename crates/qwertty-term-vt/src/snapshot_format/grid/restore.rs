//! Allocate from the actual contents, never from wire capacity hints.
use super::*;
use crate::pagelist::PageList;
use page::{HyperlinkInsertId, Page};

/// Reference counts are 16 bits wide. Keep one for the cursor.
const MAX_REFS: usize = u16::MAX as usize - 1;

/// Build native pages for one wire page, oldest first. This is one page unless
/// it has more cells than a style or link can count references to. Upstream
/// never writes such a page, but accepts it and lets the count overflow.
///
/// `fill` leaves room for new rows in the last page (PageList.fillPooled).
pub(in crate::snapshot_format) fn native(rows: &[Row], fill: bool) -> Result<Vec<Page>> {
    let cols = rows.first().ok_or(Error::Invalid("empty page"))?.cols;
    if cols == 0 {
        return Err(Error::Invalid("page dimensions"));
    }
    let chunks = rows.chunks((MAX_REFS / usize::from(cols)).max(1));
    let last = chunks.len() - 1;
    let mut budget = crate::snapshot_format::MAX_PAGE_BYTES;
    chunks
        .enumerate()
        .map(|(i, rows)| build(rows, &mut budget, fill && i == last))
        .collect()
}

/// Prepend the pages of one wire page, or none of them if they do not all fit.
pub(in crate::snapshot_format) fn prepend(
    list: &mut PageList,
    pages: Vec<Page>,
    compress: bool,
) -> bool {
    let bytes: usize = pages.iter().map(Page::byte_len).sum();
    let rows: usize = pages.iter().map(|p| usize::from(p.size.rows)).sum();
    list.page_size_bytes().saturating_add(bytes) <= list.max_size()
        && list.total_rows() - usize::from(list.rows()) + rows <= list.max_lines()
        && pages
            .into_iter()
            .rev()
            .all(|p| list.prepend_history(p, compress))
}

fn build(rows: &[Row], budget: &mut usize, fill: bool) -> Result<Page> {
    let cols = rows.first().ok_or(Error::Invalid("empty page"))?.cols;
    if cols == 0 || rows.len() > u16::MAX as usize {
        return Err(Error::Invalid("page dimensions"));
    }
    let mut encoder = encode::Encoder::default();
    for (y, row) in rows.iter().enumerate() {
        if row.cols != cols {
            return Err(Error::Invalid("inconsistent page widths"));
        }
        encoder.row(row, y as u16)?;
    }
    let mut cap = encoder.capacity(cols, rows.len() as u16)?;
    // Like a pooled page, a small one owns a whole standard allocation, so the
    // scrollback byte limit counts it the same way.
    let std_size = page::size_of_std_page();
    if fill && page::layout_total_size(cap) <= std_size {
        cap = cap.fit_rows(std_size).unwrap_or(cap);
    }
    crate::snapshot_format::charge(budget, page::layout_total_size(cap).max(std_size))?;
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
                    if usize::from(p.styles().ref_count(mem, id)) > MAX_REFS {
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
                    if usize::from(p.hyperlink_set_mut().ref_count(mem, id)) > MAX_REFS {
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
