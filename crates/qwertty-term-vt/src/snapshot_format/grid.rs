//! PAGE records and the compact row transport from snapshot/{page,grid}.zig
//! at 58deb5fb9. Resolve local table IDs before comparing different engines.
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use super::{Error, Result};
use crate::color::Rgb;
use crate::page::hyperlink::{HyperlinkSet, LinkKey};
use crate::page::style::{Style, StyleSet};
use crate::page::{self, ContentTag, SemanticContent, SemanticPrompt, Wide};
use crate::screen::Screen;

mod encode;
pub(super) use encode::encode;
mod packing;
mod restore;
pub(super) use restore::{native, prepend};
mod tables;
use packing::Packing;
pub(super) use tables::{decode_link, decode_style};
pub(super) use tables::{encode_link, encode_style};

/// A blank codepoint (NUL) is distinct from a printed space and from a
/// background-only cell created by an erase operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Content {
    Codepoint(char),
    Palette(u8),
    Rgb(Rgb),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cell {
    pub content: Content,
    pub wide: Wide,
    pub protected: bool,
    pub semantic_content: SemanticContent,
    pub style: Style,
    /// Share the same URI across all linked cells, including on untrusted input.
    pub link: Option<Arc<LinkKey>>,
    pub graphemes: Vec<char>,
}

impl Default for Cell {
    fn default() -> Self {
        Self {
            content: Content::Codepoint('\0'),
            wide: Wide::Narrow,
            protected: false,
            semantic_content: SemanticContent::Output,
            style: Style::default(),
            link: None,
            graphemes: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub cols: u16,
    pub wrap: bool,
    pub wrap_continuation: bool,
    pub semantic_prompt: SemanticPrompt,
    /// The suffix from cells.len() to cols consists of implicit default cells.
    pub cells: Vec<Cell>,
}

impl Row {
    fn trim(&mut self) {
        while self.cells.last() == Some(&Cell::default()) {
            self.cells.pop();
        }
    }

    /// Whether the row or any of its cells is marked as a shell prompt.
    pub(super) fn has_prompt(&self) -> bool {
        self.semantic_prompt != SemanticPrompt::None
            || self
                .cells
                .iter()
                .any(|cell| cell.semantic_content == SemanticContent::Prompt)
    }

    fn valid_width(&self, x: usize) -> bool {
        match self.cells[x].wide {
            Wide::Narrow => true,
            Wide::Wide => self
                .cells
                .get(x + 1)
                .is_some_and(|next| next.wide == Wide::SpacerTail),
            Wide::SpacerTail => x > 0 && self.cells[x - 1].wide == Wide::Wide,
            Wide::SpacerHead => self.wrap && x + 1 == usize::from(self.cols),
        }
    }
}

pub(super) fn capture(screen: &Screen) -> (Vec<Row>, Vec<u16>) {
    let mut node = screen.pages.head_node();
    let mut lengths = Vec::new();
    let mut rows = Vec::new();
    // SAFETY: the borrowed screen owns this entire list. The guard keeps a
    // decompressed page alive through its last row. Only owned values escape.
    unsafe {
        while !node.is_null() {
            let page = (*node).preserved_page();
            lengths.push(page.size.rows);
            let mut links = HashMap::new();
            for y in 0..usize::from(page.size.rows) {
                let row = page.get_row(y);
                let cols = page.size.cols;
                let slice = &*page.get_cells(row);
                let count = slice
                    .iter()
                    .rposition(|c| !c.is_zero())
                    .map_or(0, |x| x + 1);
                let mut cells = Vec::with_capacity(count);
                for c in &slice[..count] {
                    let content = match c.content_tag() {
                        ContentTag::Codepoint | ContentTag::CodepointGrapheme => {
                            Content::Codepoint(
                                char::from_u32(c.codepoint())
                                    .unwrap_or(char::REPLACEMENT_CHARACTER),
                            )
                        }
                        ContentTag::BgColorPalette => Content::Palette(c.color_palette()),
                        ContentTag::BgColorRgb => {
                            let (r, g, b) = c.color_rgb();
                            Content::Rgb(Rgb::new(r, g, b))
                        }
                    };
                    let mut graphemes = Vec::new();
                    if c.content_tag() == ContentTag::CodepointGrapheme
                        && let Some(slice) = page.lookup_grapheme(c)
                    {
                        graphemes.extend((&*slice).iter().copied().filter_map(char::from_u32));
                    }
                    let style = if c.style_id() == 0 {
                        Style::default()
                    } else {
                        *page.style_by_id(c.style_id())
                    };
                    let link = if c.hyperlink() {
                        page.lookup_hyperlink(c).and_then(|id| {
                            links
                                .entry(id)
                                .or_insert_with(|| page.hyperlink_key(c).map(Arc::new))
                                .clone()
                        })
                    } else {
                        None
                    };
                    cells.push(Cell {
                        content,
                        wide: c.wide(),
                        protected: c.protected(),
                        semantic_content: c.semantic_content(),
                        style,
                        link,
                        graphemes,
                    });
                }
                rows.push(Row {
                    cols,
                    wrap: (*row).wrap(),
                    wrap_continuation: (*row).wrap_continuation(),
                    semantic_prompt: (*row).semantic_prompt(),
                    cells,
                });
            }
            node = (*node).next;
        }
    }
    (rows, lengths)
}

fn take<'a>(input: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (bytes, rest) = input.split_at_checked(len).ok_or(Error::Truncated)?;
    *input = rest;
    Ok(bytes)
}

fn u16le(input: &mut &[u8]) -> Result<u16> {
    Ok(u16::from_le_bytes(take(input, 2)?.try_into().unwrap()))
}

fn u32le(input: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(take(input, 4)?.try_into().unwrap()))
}

#[derive(Default)]
struct Tables {
    styles: HashMap<u16, Style>,
    links: HashMap<u16, Option<Arc<LinkKey>>>,
    free_link_cells: usize,
}

impl Tables {
    fn read(input: &mut &[u8], cap: page::Capacity, styles: u16, links: u16) -> Result<Self> {
        // Mirroring page.zig: one capacity hint covers both the link set
        // and a separate, 80%-loaded map from cells to link IDs.
        let item_size = HyperlinkSet::item_size();
        let items = usize::from(cap.hyperlink_bytes) / item_size;
        let cells = usize::from(cap.hyperlink_cells);
        let slots = (cells * 100).div_ceil(80).next_power_of_two();
        let mut tables = Self {
            free_link_cells: slots * 80 / 100,
            ..Self::default()
        };
        let mut unique_styles = HashSet::new();
        let style_limit = StyleSet::layout(cap.styles.into()).cap.saturating_sub(1);
        for _ in 0..styles {
            let id = u16le(input)?;
            let style = decode_style(input)?.unwrap_or_default();
            if id != 0 && !tables.styles.contains_key(&id) {
                let key = tables::style_bytes(style);
                let value = if style.is_default() || unique_styles.contains(&key) {
                    style
                } else if unique_styles.len() < style_limit {
                    unique_styles.insert(key);
                    style
                } else {
                    Style::default()
                };
                tables.styles.insert(id, value);
            }
        }

        let mut unique_links = HashMap::new();
        let link_limit = HyperlinkSet::layout(items).cap.saturating_sub(1);
        let mut strings = Packing::<32>::new(cap.string_bytes);
        for _ in 0..links {
            let id = u16le(input)?;
            let before = *input;
            let link = tables::read_link(input, true)?;
            if id == 0 || tables.links.contains_key(&id) {
                continue;
            }
            let key = &before[..before.len() - input.len()];
            let value = link.and_then(|link| {
                if let Some(existing) = unique_links.get(key) {
                    return Some(Arc::clone(existing));
                }
                if unique_links.len() >= link_limit || !strings.link(&link) {
                    return None;
                }
                let link = Arc::new(link);
                unique_links.insert(key, Arc::clone(&link));
                Some(link)
            });
            tables.links.insert(id, value);
        }
        Ok(tables)
    }

    fn cell(&mut self, bits: u64) -> Cell {
        let data = ((bits >> 2) & 0xff_ffff) as u32;
        let content = match bits & 3 {
            2 => Content::Palette(data as u8),
            3 => Content::Rgb(Rgb::new(data as u8, (data >> 8) as u8, (data >> 16) as u8)),
            _ => Content::Codepoint(char::from_u32(data).unwrap_or(char::REPLACEMENT_CHARACTER)),
        };
        let style_id = (bits >> 26) as u16;
        let link_id = (bits >> 48) as u16;
        Cell {
            content,
            wide: match (bits >> 42) & 3 {
                1 => Wide::Wide,
                2 => Wide::SpacerTail,
                3 => Wide::SpacerHead,
                _ => Wide::Narrow,
            },
            protected: bits & (1 << 44) != 0,
            semantic_content: match (bits >> 46) & 3 {
                1 => SemanticContent::Input,
                2 => SemanticContent::Prompt,
                _ => SemanticContent::Output,
            },
            style: if style_id == 0 {
                Style::default()
            } else {
                self.styles.get(&style_id).copied().unwrap_or_default()
            },
            // Bit 45 is redundant. Only the ID establishes a link.
            link: if link_id == 0 || self.free_link_cells == 0 {
                None
            } else {
                self.links
                    .get(&link_id)
                    .cloned()
                    .flatten()
                    .inspect(|_| self.free_link_cells -= 1)
            },
            graphemes: Vec::new(),
        }
    }

    fn row(&mut self, input: &mut &[u8], cols: u16, budget: &mut usize) -> Result<Row> {
        let flags = take(input, 1)?[0];
        let count = u16le(input)?;
        if count > cols {
            return Err(Error::Invalid("row cell count"));
        }
        let width = 1 << ((flags >> 4) & 3);
        let data = take(input, usize::from(count) * width)?;
        super::charge(budget, usize::from(count) * size_of::<Cell>())?;
        let cells = data
            .chunks_exact(width)
            .map(|bytes| {
                let mut word = [0; 8];
                word[..width].copy_from_slice(bytes);
                let value = u64::from_le_bytes(word);
                self.cell(if width <= 2 { value << 2 } else { value })
            })
            .collect();
        let mut row = Row {
            cols,
            wrap: flags & 1 != 0,
            wrap_continuation: flags & 2 != 0,
            semantic_prompt: match (flags >> 2) & 3 {
                1 => SemanticPrompt::Prompt,
                2 => SemanticPrompt::PromptContinuation,
                _ => SemanticPrompt::None,
            },
            cells,
        };
        if width == 8 {
            for x in 0..row.cells.len() {
                if !row.valid_width(x) {
                    row.cells[x].wide = Wide::Narrow;
                }
            }
        }
        row.trim();
        Ok(row)
    }
}

fn read_graphemes(input: &mut &[u8], rows: &mut [Row], capacity: u32) -> Result<()> {
    // The bitmap allocator rounds storage to a whole 64-chunk word. Its
    // cell-to-grapheme map has an independent capacity.
    let mut storage = Packing::<16>::new(capacity);
    let mut slots = if capacity == 0 {
        0
    } else {
        capacity.div_ceil(16).next_power_of_two()
    };
    for _ in 0..u32le(input)? {
        let y = usize::from(u16le(input)?);
        let x = usize::from(u16le(input)?);
        let count = usize::from(u16le(input)?);
        let data = take(input, count * 4)?;
        let Some(cell) = rows.get_mut(y).and_then(|row| row.cells.get_mut(x)) else {
            continue;
        };
        if slots == 0
            || !cell.graphemes.is_empty()
            || !matches!(cell.content, Content::Codepoint(c) if c != '\0')
        {
            continue;
        }
        let suffix: Vec<_> = data
            .chunks_exact(4)
            .filter_map(|cp| char::from_u32(u32::from_le_bytes(cp.try_into().unwrap())))
            .filter(|&c| c != '\0')
            .take(page::GRAPHEME_MAX_LEN)
            .collect();
        if storage.reserve(suffix.len() * 4).is_some() {
            cell.graphemes = suffix;
            slots -= 1;
        }
    }
    Ok(())
}

fn hyperlink_cells(cap: page::Capacity) -> u16 {
    let item_size = HyperlinkSet::item_size();
    let items = usize::from(cap.hyperlink_bytes) / item_size;
    let cells = if items >= usize::from(u16::MAX) / item_size {
        usize::from(cap.cols) * usize::from(cap.rows)
    } else {
        items * page::HYPERLINK_CELL_MULTIPLIER
    };
    cells.min(usize::from(u16::MAX)) as u16
}

struct Header {
    cap: page::Capacity,
    styles: u16,
    links: u16,
}

impl Header {
    fn read(input: &mut &[u8]) -> Result<Self> {
        let cols = u16le(input)?;
        let rows = u16le(input)?;
        let styles = u16le(input)?;
        let links = u16le(input)?;
        let mut cap = page::Capacity::new(cols, rows);
        cap.styles = u16le(input)?;
        cap.hyperlink_bytes = u16le(input)?;
        cap.hyperlink_cells = hyperlink_cells(cap);
        cap.grapheme_bytes = u32le(input)?;
        cap.string_bytes = u32le(input)?;
        Ok(Self { cap, styles, links })
    }

    fn write(&self, out: &mut Vec<u8>) {
        let cap = self.cap;
        for field in [
            cap.cols,
            cap.rows,
            self.styles,
            self.links,
            cap.styles,
            cap.hyperlink_bytes,
        ] {
            out.extend(field.to_le_bytes());
        }
        out.extend(cap.grapheme_bytes.to_le_bytes());
        out.extend(cap.string_bytes.to_le_bytes());
    }
}

#[cfg(test)]
pub(super) fn decode(input: &[u8], _screen_cols: u16) -> Result<Vec<Row>> {
    let mut budget = super::MAX_BYTES;
    decode_page(input, &mut budget).map(|(_, rows)| rows)
}

pub(super) fn decode_page(
    mut input: &[u8],
    budget: &mut usize,
) -> Result<(page::Capacity, Vec<Row>)> {
    let Header { cap, styles, links } = Header::read(&mut input)?;
    let (cols, rows) = (cap.cols, cap.rows);
    if cols == 0 || rows == 0 {
        return Err(Error::Invalid("page dimensions"));
    }
    // Compute the native layout but never allocate it from untrusted hints.
    if page::layout_total_size(cap) > page::size::MAX_PAGE_SIZE {
        return Err(Error::Invalid("page size"));
    }
    super::charge(budget, input.len() + usize::from(rows) * size_of::<Row>())?;
    let mut tables = Tables::read(&mut input, cap, styles, links)?;
    let mut result = Vec::new();
    for _ in 0..rows {
        result.push(tables.row(&mut input, cols, budget)?);
    }
    read_graphemes(&mut input, &mut result, cap.grapheme_bytes)?;
    if !input.is_empty() {
        return Err(Error::Invalid("trailing page bytes"));
    }
    Ok((cap, result))
}

#[cfg(test)]
mod tests;
