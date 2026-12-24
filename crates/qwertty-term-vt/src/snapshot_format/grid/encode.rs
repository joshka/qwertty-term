//! Canonical PAGE output. IDs are assigned in order of first use, without
//! carrying dead entries or host allocation details across the wire.

use super::*;
use std::collections::hash_map::Entry;

#[derive(Hash, PartialEq, Eq)]
pub(super) enum Link<'a> {
    Implicit(u32, &'a [u8]),
    Explicit(&'a [u8], &'a [u8]),
}

#[derive(Default)]
pub(super) struct Encoder<'a> {
    styles: HashMap<[u8; 16], u16>,
    links: HashMap<Link<'a>, u16>,
    style_data: Vec<u8>,
    link_data: Vec<u8>,
    linked_cells: usize,
    strings: Packing<32>,
    grid: Vec<u8>,
    suffixes: Vec<u8>,
    suffix_count: u32,
    graphemes: Packing<16>,
}

fn id(n: usize) -> Result<u16> {
    u16::try_from(n + 1).map_err(|_| Error::Invalid("page table size"))
}

impl<'a> Encoder<'a> {
    fn word(&mut self, cell: &'a Cell) -> Result<u64> {
        let mut bits = match cell.content {
            Content::Codepoint(c) => (u64::from(c) << 2) | u64::from(!cell.graphemes.is_empty()),
            Content::Palette(i) => (u64::from(i) << 2) | 2,
            Content::Rgb(rgb) => (u64::from(u32::from_le_bytes([rgb.r, rgb.g, rgb.b, 0])) << 2) | 3,
        };
        if !cell.style.is_default() {
            let bytes = tables::style_bytes(cell.style);
            let count = self.styles.len();
            let value = match self.styles.entry(bytes) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let value = id(count)?;
                    self.style_data.extend(value.to_le_bytes());
                    self.style_data.extend(bytes);
                    entry.insert(value);
                    value
                }
            };
            bits |= u64::from(value) << 26;
        }
        bits |= (cell.wide as u64) << 42;
        bits |= u64::from(cell.protected) << 44;
        bits |= (cell.semantic_content as u64) << 46;
        if let Some(link) = cell.link.as_deref() {
            self.linked_cells += 1;
            let key = match link {
                LinkKey::Explicit(id, uri) => Link::Explicit(id, uri),
                LinkKey::Implicit(id, uri) => Link::Implicit(*id, uri),
            };
            let count = self.links.len();
            let value = match self.links.entry(key) {
                Entry::Occupied(entry) => *entry.get(),
                Entry::Vacant(entry) => {
                    let value = id(count)?;
                    if !self.strings.link(link) {
                        return Err(Error::Invalid("hyperlink length"));
                    }
                    self.link_data.extend(value.to_le_bytes());
                    encode_link(&mut self.link_data, Some(link))?;
                    entry.insert(value);
                    value
                }
            };
            bits |= (1 << 45) | (u64::from(value) << 48);
        }
        Ok(bits)
    }

    pub(super) fn row(&mut self, row: &'a Row, y: u16) -> Result<()> {
        if row.cells.len() > usize::from(row.cols) {
            return Err(Error::Invalid("row cell count"));
        }
        let count = row
            .cells
            .iter()
            .rposition(|cell| cell != &Cell::default())
            .map_or(0, |i| i + 1);
        let mut words = Vec::with_capacity(count);
        let mut used = 0;
        for (x, cell) in row.cells[..count].iter().enumerate() {
            if !row.valid_width(x) {
                return Err(Error::Invalid("incomplete wide cell"));
            }
            if !cell.graphemes.is_empty() {
                if !matches!(cell.content, Content::Codepoint(c) if c != '\0')
                    || cell.graphemes.len() > page::GRAPHEME_MAX_LEN
                    || cell.graphemes.contains(&'\0')
                {
                    return Err(Error::Invalid("grapheme suffix"));
                }
                self.suffix_count += 1;
                self.graphemes
                    .reserve(cell.graphemes.len() * 4)
                    .ok_or(Error::Invalid("page graphemes"))?;
                self.suffixes.extend(y.to_le_bytes());
                self.suffixes.extend((x as u16).to_le_bytes());
                self.suffixes
                    .extend((cell.graphemes.len() as u16).to_le_bytes());
                for &c in &cell.graphemes {
                    self.suffixes.extend(u32::from(c).to_le_bytes());
                }
            }
            let word = self.word(cell)?;
            used |= word;
            words.push(word);
        }

        // One and two bytes carry a bare codepoint. Four and eight
        // bytes carry the low bytes of the packed cell itself.
        let (tag, width, shift) = if used & !(0xff << 2) == 0 {
            (0, 1, 2)
        } else if used & !(0xffff << 2) == 0 {
            (1, 2, 2)
        } else if used <= u64::from(u32::MAX) {
            (2, 4, 0)
        } else {
            (3, 8, 0)
        };
        self.grid.push(
            row.wrap as u8
                | (row.wrap_continuation as u8) << 1
                | (row.semantic_prompt as u8) << 2
                | tag << 4,
        );
        self.grid.extend((count as u16).to_le_bytes());
        for word in words {
            self.grid
                .extend_from_slice(&(word >> shift).to_le_bytes()[..width]);
        }
        Ok(())
    }

    pub(super) fn capacity(&self, cols: u16, rows: u16) -> Result<page::Capacity> {
        let mut cap = page::Capacity::new(cols, rows);
        cap.styles =
            u16::try_from(StyleSet::capacity_for_count(self.styles.len())).unwrap_or(u16::MAX);
        // The single hyperlink hint covers both the set and cell map.
        // A saturated value sizes the latter for the entire page.
        let items = HyperlinkSet::capacity_for_count(self.links.len())
            .max(self.linked_cells.div_ceil(page::HYPERLINK_CELL_MULTIPLIER));
        cap.hyperlink_bytes = u16::try_from(items * HyperlinkSet::item_size()).unwrap_or(u16::MAX);
        cap.hyperlink_cells = hyperlink_cells(cap);
        cap.string_bytes =
            u32::try_from(self.strings.bytes()).map_err(|_| Error::Invalid("page strings"))?;
        cap.grapheme_bytes =
            u32::try_from(self.graphemes.bytes()).map_err(|_| Error::Invalid("page graphemes"))?;
        if StyleSet::layout(cap.styles.into()).cap.saturating_sub(1) < self.styles.len()
            || HyperlinkSet::layout(usize::from(cap.hyperlink_bytes) / HyperlinkSet::item_size())
                .cap
                .saturating_sub(1)
                < self.links.len()
            || page::layout_total_size(cap) > page::size::MAX_PAGE_SIZE
        {
            return Err(Error::Invalid("page capacity"));
        }
        Ok(cap)
    }
    fn finish(self, cols: u16, rows: u16) -> Result<Vec<u8>> {
        let cap = self.capacity(cols, rows)?;
        let mut out = Vec::new();
        Header {
            cap,
            styles: self.styles.len() as u16,
            links: self.links.len() as u16,
        }
        .write(&mut out);
        out.extend(self.style_data);
        out.extend(self.link_data);
        out.extend(self.grid);
        out.extend(self.suffix_count.to_le_bytes());
        out.extend(self.suffixes);
        Ok(out)
    }
}

pub(in crate::snapshot_format) fn encode(rows: &[Row], cols: u16) -> Result<Vec<u8>> {
    if cols == 0
        || rows.is_empty()
        || rows.len() > usize::from(u16::MAX)
        || rows.iter().any(|row| row.cols != cols)
    {
        return Err(Error::Invalid("page dimensions"));
    }
    let mut encoder = Encoder::default();
    for (y, row) in rows.iter().enumerate() {
        encoder.row(row, y as u16)?;
    }
    encoder.finish(cols, rows.len() as u16)
}
