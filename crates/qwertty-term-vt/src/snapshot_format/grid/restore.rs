//! Allocate from the actual contents, never from wire capacity hints.
use super::*;
use page::{HyperlinkInsertId, Page};

pub(in crate::snapshot_format) fn native(rows: &[Row], budget: &mut usize) -> Result<Page> {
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
    let cap = encoder.capacity(cols, rows.len() as u16)?;
    *budget = budget
        .checked_sub(page::layout_total_size(cap))
        .ok_or(Error::LimitExceeded)?;
    let mut p = Page::init(cap);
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
