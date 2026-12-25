//! `Page`, `Row`, `Cell`, and the single-allocation layout. Port of the core of
//! `src/terminal/page.zig`.
//!
//! A page is one contiguous, page-aligned, zero-initialized allocation holding
//! a fixed-capacity grid plus all its side tables, addressed entirely by byte
//! offsets from the base so the block can be relocated without fixups. Layout,
//! in order (each section aligned forward, total aligned to the OS page size):
//!
//! ```text
//! [Rows] [Cells] [Styles] [GraphemeAlloc] [GraphemeMap]
//! [StringAlloc] [HyperlinkSet] [HyperlinkMap]
//! ```
//!
//! **Zero-initialized memory is a valid empty page** — a load-bearing invariant
//! (`Cell`/`Row` zero values are valid, map metadata zero = free, set table
//! zero = no item). `init_buf` only fixes up row->cell offsets and section
//! headers.
//!
//! Dedicated anonymous mappings let cold history return physical memory
//! without moving its base. Miri and unsupported targets use aligned allocations.
//! See `docs/analysis/page-memory.md` for the original layout.

use std::alloc::{Layout as AllocLayout, alloc_zeroed, dealloc};

use super::bitmap::BitmapAllocator;
use super::hyperlink::{self, EntryId, HyperlinkContext, HyperlinkSet, PageEntry};
use super::offset_map::OffsetHashMap;
use super::ref_set::{AddError, SetId};
use super::size::{
    CellCountInt, GraphemeBytesInt, HyperlinkCountInt, Offset, OffsetBuf, OffsetInt, OffsetSlice,
    StringBytesInt, StyleCountInt, get_offset,
};
use super::style::{self, Style, StyleContext, StyleSet};

/// Re-exported from the bitmap allocator for the public error surface.
pub use super::bitmap::OutOfMemory;

// ---- allocator tuning (page.zig:84-122) ----

/// Codepoints per grapheme chunk. Skin-tone emoji and combiners usually fit.
const GRAPHEME_CHUNK_LEN: usize = 4;
/// Maximum number of additional codepoints stored per cell.
pub const GRAPHEME_MAX_LEN: usize = 64;
/// Grapheme chunk size in bytes (`u21` is `u32` here, so 16 bytes).
const GRAPHEME_CHUNK: usize = GRAPHEME_CHUNK_LEN * size_of::<u32>();
type GraphemeAlloc = BitmapAllocator<GRAPHEME_CHUNK>;
/// The grapheme map: cell offset -> codepoint slice.
type GraphemeMap = OffsetHashMap<Offset<Cell>, OffsetSlice<u32>>;

/// Default grapheme bytes (`bitmap_bit_size` chunks).
pub const GRAPHEME_BYTES_DEFAULT: u32 = (64 * GRAPHEME_CHUNK) as u32;

/// Bytes per string chunk (OSC8 IDs/URIs).
const STRING_CHUNK: usize = 32;
type StringAlloc = BitmapAllocator<STRING_CHUNK>;
/// Default string bytes (`bitmap_bit_size` chunks).
pub const STRING_BYTES_DEFAULT: u32 = (64 * STRING_CHUNK) as u32;

/// Default number of hyperlinks supported.
const HYPERLINK_COUNT_DEFAULT: usize = 4;
/// Cells per hyperlink entry for map sizing (a link may span many cells).
pub const HYPERLINK_CELL_MULTIPLIER: usize = 16;

/// `size_of` a hyperlink set item, used to size `hyperlink_bytes`.
fn hyperlink_item_size() -> usize {
    HyperlinkSet::item_size()
}

const fn align_forward(v: usize, align: usize) -> usize {
    (v + align - 1) & !(align - 1)
}
const fn align_backward(v: usize, align: usize) -> usize {
    v & !(align - 1)
}

/// Match Zig's std.heap.page_size_min for native macOS and Linux.
const PAGE_SIZE_MIN: usize = if cfg!(all(target_vendor = "apple", target_arch = "aarch64")) {
    16 * 1024
} else {
    4096
};

/// Zig's std.atomic.cache_line on the supported CPU families.
const CELLS_ALIGN: usize = if cfg!(any(
    target_arch = "aarch64",
    target_arch = "x86_64",
    target_arch = "powerpc64"
)) {
    128
} else {
    64
};

// ---- Row (page.zig:1907) ----

/// A row: an offset to its cells plus per-row flags. Port of `page.zig` `Row`
/// (`packed struct(u64)`); `#[repr(transparent)]` over `u64`, LSB-first bit
/// layout, so zero = valid empty and byte copies survive.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct Row(u64);

/// Semantic prompt state for a row. Port of `Row.SemanticPrompt`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SemanticPrompt {
    None = 0,
    Prompt = 1,
    PromptContinuation = 2,
}

impl SemanticPrompt {
    /// Prefer a prompt start over a continuation when merging rows.
    pub fn combine(self, other: Self) -> Self {
        match (self, other) {
            (Self::Prompt, _) | (_, Self::Prompt) => Self::Prompt,
            (Self::PromptContinuation, _) | (_, Self::PromptContinuation) => {
                Self::PromptContinuation
            }
            _ => Self::None,
        }
    }
}

impl Row {
    // Bit layout (LSB first): cells:u32, wrap, wrap_continuation, grapheme,
    // styled, hyperlink, semantic_prompt:u2, kitty_virtual_placeholder, dirty,
    // blank, pad:u22.
    const CELLS_MASK: u64 = 0xFFFF_FFFF;
    const WRAP: u64 = 1 << 32;
    const WRAP_CONT: u64 = 1 << 33;
    const GRAPHEME: u64 = 1 << 34;
    const STYLED: u64 = 1 << 35;
    const HYPERLINK: u64 = 1 << 36;
    const SEM_PROMPT_SHIFT: u64 = 37; // 2 bits
    const KITTY_PLACEHOLDER: u64 = 1 << 39;
    const DIRTY: u64 = 1 << 40;
    const BLANK: u64 = 1 << 41;

    #[inline]
    fn new_with_cells(cells: Offset<Cell>) -> Self {
        Row(cells.get() as u64)
    }

    #[inline]
    pub fn cells(self) -> Offset<Cell> {
        Offset::new((self.0 & Self::CELLS_MASK) as OffsetInt)
    }
    #[inline]
    fn set_cells(&mut self, cells: Offset<Cell>) {
        self.0 = (self.0 & !Self::CELLS_MASK) | cells.get() as u64;
    }

    #[inline]
    fn flag(self, bit: u64) -> bool {
        self.0 & bit != 0
    }
    #[inline]
    fn set_flag(&mut self, bit: u64, v: bool) {
        if v {
            self.0 |= bit;
        } else {
            self.0 &= !bit;
        }
    }

    #[inline]
    pub fn wrap(self) -> bool {
        self.flag(Self::WRAP)
    }
    #[inline]
    pub fn set_wrap(&mut self, v: bool) {
        self.set_flag(Self::WRAP, v);
    }
    #[inline]
    pub fn wrap_continuation(self) -> bool {
        self.flag(Self::WRAP_CONT)
    }
    #[inline]
    pub fn set_wrap_continuation(&mut self, v: bool) {
        self.set_flag(Self::WRAP_CONT, v);
    }
    #[inline]
    pub fn grapheme(self) -> bool {
        self.flag(Self::GRAPHEME)
    }
    #[inline]
    pub fn set_grapheme(&mut self, v: bool) {
        self.set_flag(Self::GRAPHEME, v);
    }
    #[inline]
    pub fn styled(self) -> bool {
        self.flag(Self::STYLED)
    }
    #[inline]
    pub fn set_styled(&mut self, v: bool) {
        self.set_flag(Self::STYLED, v);
    }
    #[inline]
    pub fn hyperlink(self) -> bool {
        self.flag(Self::HYPERLINK)
    }
    #[inline]
    pub fn set_hyperlink(&mut self, v: bool) {
        self.set_flag(Self::HYPERLINK, v);
    }
    #[inline]
    pub fn kitty_virtual_placeholder(self) -> bool {
        self.flag(Self::KITTY_PLACEHOLDER)
    }
    #[inline]
    pub fn set_kitty_virtual_placeholder(&mut self, v: bool) {
        self.set_flag(Self::KITTY_PLACEHOLDER, v);
    }
    #[inline]
    pub fn dirty(self) -> bool {
        self.flag(Self::DIRTY)
    }
    /// Set only the dirty flag. Code that writes to the cells calls
    /// [`Row::mark_written`] instead, because the row is then no longer blank.
    #[inline]
    pub fn set_dirty(&mut self, v: bool) {
        self.set_flag(Self::DIRTY, v);
    }

    /// A conservative hint that all cells are zero and the row owns no resources.
    #[inline]
    pub fn blank(self) -> bool {
        self.flag(Self::BLANK)
    }

    #[inline]
    pub fn set_blank(&mut self, v: bool) {
        self.set_flag(Self::BLANK, v);
    }

    #[inline]
    pub fn mark_written(&mut self) {
        self.0 = (self.0 | Self::DIRTY) & !Self::BLANK;
    }

    /// Record that this row has already been zeroed.
    #[inline]
    pub fn mark_cleared(&mut self) {
        self.0 |= Self::DIRTY | Self::BLANK;
    }

    /// Reset metadata after releasing any managed cells.
    #[inline]
    pub fn reset(&mut self) {
        self.0 = (self.0 & Self::CELLS_MASK) | Self::DIRTY;
    }
    #[inline]
    pub fn semantic_prompt(self) -> SemanticPrompt {
        match (self.0 >> Self::SEM_PROMPT_SHIFT) & 0b11 {
            1 => SemanticPrompt::Prompt,
            2 => SemanticPrompt::PromptContinuation,
            _ => SemanticPrompt::None,
        }
    }
    #[inline]
    pub fn set_semantic_prompt(&mut self, v: SemanticPrompt) {
        self.0 =
            (self.0 & !(0b11 << Self::SEM_PROMPT_SHIFT)) | ((v as u64) << Self::SEM_PROMPT_SHIFT);
    }

    /// C ABI value.
    #[inline]
    pub fn cval(self) -> u64 {
        self.0
    }

    /// Reconstruct a row from its raw bits. The inverse of [`Row::cval`].
    #[inline]
    pub const fn from_cval(bits: u64) -> Self {
        Row(bits)
    }

    /// True if this row has managed memory (graphemes/styles/hyperlinks). Port
    /// of `Row.managedMemory`.
    #[inline]
    pub fn managed_memory(self) -> bool {
        self.styled() || self.hyperlink() || self.grapheme()
    }
}

// ---- Cell (page.zig:2011) ----

/// The content tag. Port of `Cell.ContentTag`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ContentTag {
    Codepoint = 0,
    CodepointGrapheme = 1,
    BgColorPalette = 2,
    BgColorRgb = 3,
}

/// The wide property. Port of `Cell.Wide`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Wide {
    Narrow = 0,
    Wide = 1,
    SpacerTail = 2,
    SpacerHead = 3,
}

/// The semantic content type. Port of `Cell.SemanticContent`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SemanticContent {
    Output = 0,
    Input = 1,
    Prompt = 2,
}

/// A single grid cell. Port of `page.zig` `Cell` (`packed struct(u64)`);
/// `#[repr(transparent)]` over `u64`, LSB-first, zero = valid empty cell.
///
/// Bit layout (LSB first): content_tag:u2, content:u24 (codepoint u21 |
/// palette u8 | rgb 24), style_id:u16, wide:u2, protected:1, hyperlink:1,
/// semantic_content:u2, pad:u16.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(transparent)]
pub struct Cell(u64);

impl Cell {
    const TAG_SHIFT: u64 = 0; // 2 bits
    const CONTENT_SHIFT: u64 = 2; // 24 bits
    const STYLE_SHIFT: u64 = 26; // 16 bits
    const WIDE_SHIFT: u64 = 42; // 2 bits
    const PROTECTED: u64 = 1 << 44;
    const HYPERLINK: u64 = 1 << 45;
    const SEM_SHIFT: u64 = 46; // 2 bits

    const CODEPOINT_BITS: u64 = 0x1F_FFFF << Self::CONTENT_SHIFT;
    const BG_TAG_BIT: u64 = 2 << Self::TAG_SHIFT;
    const NON_EMPTY_BITS: u64 = Self::CODEPOINT_BITS | Self::BG_TAG_BIT | (3 << Self::WIDE_SHIFT);
    const CONTENT_MASK: u64 = 0xFF_FFFF; // 24 bits
    const STYLE_MASK: u64 = 0xFFFF;

    /// A codepoint cell. Port of `Cell.init`.
    #[inline]
    pub fn init(cp: u32) -> Self {
        let mut c = Cell(0);
        c.set_content_tag(ContentTag::Codepoint);
        c.set_codepoint(cp);
        c
    }

    #[inline]
    pub fn is_zero(self) -> bool {
        self.0 == 0
    }

    #[inline]
    pub fn cval(self) -> u64 {
        self.0
    }

    /// Reconstruct a cell from its raw `u64` bit representation. The inverse
    /// of [`Cell::cval`]. Used by the batched print fast path
    /// (`Terminal::print_slice`), which builds cell bit patterns from a
    /// template + codepoint shift exactly like upstream `printSliceFill`.
    #[inline]
    pub const fn from_cval(bits: u64) -> Self {
        Cell(bits)
    }

    /// Bit offset of the 24-bit content field within a cell (`content_tag`
    /// occupies the low 2 bits, content the next 24). Mirrors upstream's
    /// `@bitOffsetOf(Cell, "content")` used to OR a codepoint into a template.
    pub(crate) const CONTENT_BIT_OFFSET: u64 = Self::CONTENT_SHIFT;

    /// The masked-field test for a "simple" cell in the batched print fast
    /// path: content_tag == codepoint, wide == narrow, hyperlink == 0, and the
    /// style_id matching the cursor's. Mirrors upstream's `simple_mask`
    /// (`fieldMask(Cell, {content_tag, style_id, wide, hyperlink})`).
    pub(crate) const SIMPLE_MASK: u64 = (0b11 << Self::TAG_SHIFT)          // content_tag
        | (Self::STYLE_MASK << Self::STYLE_SHIFT)                          // style_id
        | (0b11 << Self::WIDE_SHIFT)                                       // wide
        | Self::HYPERLINK; // hyperlink

    /// The expected masked bits of a simple cell already carrying `style_id`
    /// (so no ref-count churn is needed to overwrite it). Port of
    /// `printSliceCheckExpected`.
    #[inline]
    pub(crate) const fn simple_check_expected(style_id: StyleCountInt) -> u64 {
        (style_id as u64) << Self::STYLE_SHIFT
    }

    /// A mask and the bits it leaves for a cell with a single codepoint and no hyperlink, and this
    /// style if there is one.
    pub(crate) fn plain_text_bits(style_id: Option<u32>) -> (u64, u64) {
        let mask = (0b11 << Self::TAG_SHIFT) | Self::HYPERLINK;
        match style_id {
            None => (mask, 0),
            Some(id) => (
                mask | (Self::STYLE_MASK << Self::STYLE_SHIFT),
                u64::from(id) << Self::STYLE_SHIFT,
            ),
        }
    }

    /// Whether two cells have different style IDs.
    #[inline]
    pub(crate) fn style_differs(self, other: Cell) -> bool {
        (self.0 ^ other.0) & (Self::STYLE_MASK << Self::STYLE_SHIFT) != 0
    }

    /// Whether this cell only makes room for a wide character.
    #[inline]
    pub(crate) fn is_spacer(self) -> bool {
        self.0 & (0b10 << Self::WIDE_SHIFT) != 0
    }

    #[inline]
    pub fn content_tag(self) -> ContentTag {
        match (self.0 >> Self::TAG_SHIFT) & 0b11 {
            0 => ContentTag::Codepoint,
            1 => ContentTag::CodepointGrapheme,
            2 => ContentTag::BgColorPalette,
            _ => ContentTag::BgColorRgb,
        }
    }
    #[inline]
    pub fn set_content_tag(&mut self, tag: ContentTag) {
        self.0 = (self.0 & !(0b11 << Self::TAG_SHIFT)) | ((tag as u64) << Self::TAG_SHIFT);
    }

    /// The raw 24-bit content field.
    #[inline]
    fn content_raw(self) -> u32 {
        ((self.0 >> Self::CONTENT_SHIFT) & Self::CONTENT_MASK) as u32
    }
    #[inline]
    fn set_content_raw(&mut self, v: u32) {
        self.0 = (self.0 & !(Self::CONTENT_MASK << Self::CONTENT_SHIFT))
            | (((v as u64) & Self::CONTENT_MASK) << Self::CONTENT_SHIFT);
    }

    /// Set the codepoint (low 21 bits of the content union).
    #[inline]
    pub fn set_codepoint(&mut self, cp: u32) {
        self.set_content_raw(cp & 0x1F_FFFF);
    }

    /// The codepoint, or 0 for bg-color-only cells. Port of `Cell.codepoint`.
    #[inline]
    pub fn codepoint(self) -> u32 {
        match self.content_tag() {
            ContentTag::Codepoint | ContentTag::CodepointGrapheme => self.content_raw() & 0x1F_FFFF,
            ContentTag::BgColorPalette | ContentTag::BgColorRgb => 0,
        }
    }

    /// The palette index for a bg-color-palette cell.
    #[inline]
    pub fn color_palette(self) -> u8 {
        self.content_raw() as u8
    }
    #[inline]
    pub fn set_color_palette(&mut self, idx: u8) {
        self.set_content_tag(ContentTag::BgColorPalette);
        self.set_content_raw(idx as u32);
    }

    /// The RGB triple stored in a `BgColorRgb` cell. Port of `Cell.content`'s
    /// `color_rgb` packed field (`RGB{ r, g, b }`, LSB-first: r=bits 0-7,
    /// g=8-15, b=16-23).
    #[inline]
    pub fn color_rgb(self) -> (u8, u8, u8) {
        let raw = self.content_raw();
        (raw as u8, (raw >> 8) as u8, (raw >> 16) as u8)
    }
    #[inline]
    pub fn set_color_rgb(&mut self, r: u8, g: u8, b: u8) {
        self.set_content_tag(ContentTag::BgColorRgb);
        self.set_content_raw((r as u32) | ((g as u32) << 8) | ((b as u32) << 16));
    }

    #[inline]
    pub fn style_id(self) -> StyleCountInt {
        ((self.0 >> Self::STYLE_SHIFT) & Self::STYLE_MASK) as StyleCountInt
    }
    #[inline]
    pub fn set_style_id(&mut self, id: StyleCountInt) {
        self.0 = (self.0 & !(Self::STYLE_MASK << Self::STYLE_SHIFT))
            | ((id as u64) << Self::STYLE_SHIFT);
    }

    #[inline]
    pub fn wide(self) -> Wide {
        match (self.0 >> Self::WIDE_SHIFT) & 0b11 {
            0 => Wide::Narrow,
            1 => Wide::Wide,
            2 => Wide::SpacerTail,
            _ => Wide::SpacerHead,
        }
    }
    #[inline]
    pub fn set_wide(&mut self, w: Wide) {
        self.0 = (self.0 & !(0b11 << Self::WIDE_SHIFT)) | ((w as u64) << Self::WIDE_SHIFT);
    }

    #[inline]
    pub fn protected(self) -> bool {
        self.0 & Self::PROTECTED != 0
    }
    #[inline]
    pub fn set_protected(&mut self, v: bool) {
        if v {
            self.0 |= Self::PROTECTED;
        } else {
            self.0 &= !Self::PROTECTED;
        }
    }

    #[inline]
    pub fn hyperlink(self) -> bool {
        self.0 & Self::HYPERLINK != 0
    }
    #[inline]
    pub fn set_hyperlink(&mut self, v: bool) {
        if v {
            self.0 |= Self::HYPERLINK;
        } else {
            self.0 &= !Self::HYPERLINK;
        }
    }

    #[inline]
    pub fn semantic_content(self) -> SemanticContent {
        match (self.0 >> Self::SEM_SHIFT) & 0b11 {
            1 => SemanticContent::Input,
            2 => SemanticContent::Prompt,
            _ => SemanticContent::Output,
        }
    }
    #[inline]
    pub fn set_semantic_content(&mut self, v: SemanticContent) {
        self.0 = (self.0 & !(0b11 << Self::SEM_SHIFT)) | ((v as u64) << Self::SEM_SHIFT);
    }

    /// True if there's text to render. Port of `Cell.hasText`.
    #[inline]
    pub fn has_text(self) -> bool {
        match self.content_tag() {
            ContentTag::Codepoint | ContentTag::CodepointGrapheme => self.codepoint() != 0,
            ContentTag::BgColorPalette | ContentTag::BgColorRgb => false,
        }
    }

    /// Grid width (1 or 2). Port of `Cell.gridWidth`.
    #[inline]
    pub fn grid_width(self) -> u8 {
        match self.wide() {
            Wide::Narrow | Wide::SpacerHead | Wide::SpacerTail => 1,
            Wide::Wide => 2,
        }
    }

    /// True if styled (non-default style). Port of `Cell.hasStyling`.
    #[inline]
    pub fn has_styling(self) -> bool {
        self.style_id() != style::DEFAULT_ID
    }

    /// True if no text and narrow. Port of `Cell.isEmpty`.
    #[inline]
    pub fn is_empty(self) -> bool {
        match self.content_tag() {
            ContentTag::Codepoint | ContentTag::CodepointGrapheme => {
                !self.has_text() && self.wide() == Wide::Narrow
            }
            ContentTag::BgColorPalette | ContentTag::BgColorRgb => false,
        }
    }

    /// A background color alone is blank, but a wide spacer is significant.
    #[inline]
    pub fn is_blank(self) -> bool {
        !self.has_text() && self.wide() == Wide::Narrow
    }

    #[inline]
    pub fn is_empty_all(cells: &[Cell]) -> bool {
        cells.chunks(8).all(|group| {
            let bits = group.iter().fold(0, |bits, cell| bits | cell.0);
            bits & Self::NON_EMPTY_BITS == 0
        })
    }

    /// True if the cell holds a multi-codepoint grapheme. Port of `hasGrapheme`.
    #[inline]
    pub fn has_grapheme(self) -> bool {
        self.content_tag() == ContentTag::CodepointGrapheme
    }

    /// True if any cell in the slice has text. Port of `Cell.hasTextAny`
    /// (`page.zig`). Used by PageList's trailing-blank-row trimming.
    #[inline]
    pub fn has_text_any(cells: &[Cell]) -> bool {
        cells.chunks(8).any(|group| {
            let bits = group.iter().fold(0, |bits, cell| bits | cell.0);
            // Only background cells can have nonzero data without text.
            bits & Self::CODEPOINT_BITS != 0
                && (bits & Self::BG_TAG_BIT == 0 || group.iter().any(|cell| cell.has_text()))
        })
    }
}

// ---- Size / Capacity (page.zig:1791-1905) ----

/// The current dimensions of a page. Port of `page.zig` `Size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Size {
    pub cols: CellCountInt,
    pub rows: CellCountInt,
}

/// The capacity of a page (fixed at creation). Port of `page.zig` `Capacity`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capacity {
    pub cols: CellCountInt,
    pub rows: CellCountInt,
    pub styles: StyleCountInt,
    pub hyperlink_bytes: HyperlinkCountInt,
    /// Linked cells, independent of the number of distinct hyperlinks.
    pub hyperlink_cells: HyperlinkCountInt,
    pub grapheme_bytes: GraphemeBytesInt,
    pub string_bytes: StringBytesInt,
}

/// The most cells that may share one style or hyperlink. Reference counts are 16
/// bits wide, and the cursor can hold one more.
pub(crate) const MAX_CELL_REFS: usize = u16::MAX as usize - 1;

impl Capacity {
    /// Keep every cell countable by one style or link, with at least one row.
    /// Only a page larger than the standard size can hold more. Upstream lets
    /// the count overflow.
    pub(crate) fn limit_rows(mut self) -> Self {
        let max = (MAX_CELL_REFS / usize::from(self.cols).max(1)).max(1);
        self.rows = usize::from(self.rows).min(max) as CellCountInt;
        self
    }

    /// A capacity with default side-table sizes. Port of `Capacity`'s field
    /// defaults (styles=16, hyperlink=4 items, grapheme/string bytes default).
    pub fn new(cols: CellCountInt, rows: CellCountInt) -> Self {
        Self {
            cols,
            rows,
            styles: 16,
            hyperlink_bytes: (HYPERLINK_COUNT_DEFAULT * hyperlink_item_size()) as HyperlinkCountInt,
            hyperlink_cells: (HYPERLINK_COUNT_DEFAULT * HYPERLINK_CELL_MULTIPLIER)
                as HyperlinkCountInt,
            grapheme_bytes: GRAPHEME_BYTES_DEFAULT,
            string_bytes: STRING_BYTES_DEFAULT,
        }
    }

    /// The standard capacity. Port of `page.zig` `std_capacity`.
    /// `grapheme_bytes` keeps upstream's test/non-test split.
    pub fn std() -> Self {
        Self {
            cols: 215,
            rows: 215,
            styles: 128,
            hyperlink_bytes: (HYPERLINK_COUNT_DEFAULT * hyperlink_item_size()) as HyperlinkCountInt,
            hyperlink_cells: (HYPERLINK_COUNT_DEFAULT * HYPERLINK_CELL_MULTIPLIER)
                as HyperlinkCountInt,
            grapheme_bytes: if cfg!(test) { 512 } else { 8192 },
            string_bytes: STRING_BYTES_DEFAULT,
        }
    }

    /// Max columns that still fit at least one row without growing memory. Port
    /// of `Capacity.maxCols`.
    pub fn max_cols(self) -> Option<CellCountInt> {
        let l = Layout::compute(self);
        let available = align_backward(l.total_size - l.meta_size, Layout::meta_align());
        let row_region = align_forward(size_of::<Row>(), CELLS_ALIGN);
        let cols = available.checked_sub(row_region)? / size_of::<Cell>();
        (cols > 0).then_some(cols.min(CellCountInt::MAX as usize) as CellCountInt)
    }

    /// Trade rows for columns without increasing the allocation size.
    pub fn adjust_cols(self, cols: CellCountInt) -> Result<Capacity, OutOfMemory> {
        Self { cols, ..self }
            .fit_rows(Layout::compute(self).total_size)
            .ok_or(OutOfMemory)
    }

    /// Fit the largest whole row count in a fixed allocation. Padding before
    /// the cells depends on the row count, so verify the initial estimate.
    pub fn fit_rows(mut self, total_size: usize) -> Option<Self> {
        let available = total_size.checked_sub(Layout::compute(self).meta_size)?;
        let bytes_per_row = size_of::<Row>() + size_of::<Cell>() * self.cols as usize;
        self.rows = (available / bytes_per_row).min(CellCountInt::MAX as usize) as CellCountInt;
        while self.rows > 0 {
            if Layout::compute(self).total_size <= total_size {
                return Some(self);
            }
            self.rows -= 1;
        }
        None
    }
}

/// Storage in use and available in one page dimension.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Amount {
    pub used: usize,
    pub capacity: usize,
}

/// Side table utilization without walking the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Usage {
    pub styles: Amount,
    pub grapheme_bytes: Amount,
    pub string_bytes: Amount,
    pub hyperlink_set: Amount,
    pub hyperlink_map: Amount,
}

// ---- Layout (page.zig:1681-1776) ----

/// The single-allocation layout for a page at a given capacity. Port of
/// `page.zig` `Layout`.
#[derive(Clone, Copy)]
pub struct Layout {
    pub total_size: usize,
    meta_size: usize,
    rows_start: usize,
    cells_start: usize,
    styles_start: usize,
    styles_layout: super::ref_set::SetLayout,
    grapheme_alloc_start: usize,
    grapheme_alloc_layout: super::bitmap::BitmapLayout,
    grapheme_map_start: usize,
    grapheme_map_layout: super::offset_map::MapLayout,
    string_alloc_start: usize,
    string_alloc_layout: super::bitmap::BitmapLayout,
    hyperlink_set_start: usize,
    hyperlink_set_layout: super::ref_set::SetLayout,
    hyperlink_map_start: usize,
    hyperlink_map_layout: super::offset_map::MapLayout,
    capacity: Capacity,
}

impl Layout {
    fn meta_align() -> usize {
        align_of::<u128>()
            .max(GraphemeAlloc::BASE_ALIGN)
            .max(GraphemeMap::base_align())
            .max(StringAlloc::BASE_ALIGN)
            .max(HyperlinkSet::base_align())
            .max(hyperlink::Map::base_align())
    }

    /// Compute the layout for a capacity. Port of `Page.layout`.
    pub fn compute(cap: Capacity) -> Layout {
        let rows_count = cap.rows as usize;
        let rows_start = 0;
        let rows_end = rows_start + rows_count * size_of::<Row>();

        let cells_count = cap.cols as usize * cap.rows as usize;
        let cells_start = align_forward(rows_end, CELLS_ALIGN);
        let cells_end = cells_start + cells_count * size_of::<Cell>();

        // Ghostty's packed u128 style makes each set item 32 bytes. The
        // field-based Rust item is smaller. Preserve the upstream budget so
        // fitting a page and pruning whole pages retain exactly the same rows.
        let styles_layout = StyleSet::layout_for::<u128>(cap.styles as usize);
        let styles_start = align_forward(cells_end, Self::meta_align());
        let styles_end = styles_start + styles_layout.total_size;

        let grapheme_alloc_layout = GraphemeAlloc::layout(cap.grapheme_bytes as usize);
        let grapheme_alloc_start = align_forward(styles_end, GraphemeAlloc::BASE_ALIGN);
        let grapheme_alloc_end = grapheme_alloc_start + grapheme_alloc_layout.total_size;

        let grapheme_count: usize = if cap.grapheme_bytes == 0 {
            0
        } else {
            let base = (cap.grapheme_bytes as usize).div_ceil(GRAPHEME_CHUNK);
            base.next_power_of_two()
        };
        let grapheme_map_layout = GraphemeMap::layout(grapheme_count as u32);
        let grapheme_map_start = align_forward(grapheme_alloc_end, GraphemeMap::base_align());
        let grapheme_map_end = grapheme_map_start + grapheme_map_layout.total_size;

        let string_alloc_layout = StringAlloc::layout(cap.string_bytes as usize);
        let string_alloc_start = align_forward(grapheme_map_end, StringAlloc::BASE_ALIGN);
        let string_alloc_end = string_alloc_start + string_alloc_layout.total_size;

        let hyperlink_count = cap.hyperlink_bytes as usize / hyperlink_item_size();
        let hyperlink_set_layout = HyperlinkSet::layout(hyperlink_count);
        let hyperlink_set_start = align_forward(string_alloc_end, HyperlinkSet::base_align());
        let hyperlink_set_end = hyperlink_set_start + hyperlink_set_layout.total_size;

        // Map layout adds load-factor headroom and rounds up exactly once.
        let hyperlink_map_layout = hyperlink::Map::layout_for_size(cap.hyperlink_cells.into());
        let hyperlink_map_start = align_forward(hyperlink_set_end, hyperlink::Map::base_align());
        let hyperlink_map_end = hyperlink_map_start + hyperlink_map_layout.total_size;

        let total_size = align_forward(hyperlink_map_end, PAGE_SIZE_MIN);

        Layout {
            total_size,
            meta_size: hyperlink_map_end - styles_start,
            rows_start,
            cells_start,
            styles_start,
            styles_layout,
            grapheme_alloc_start,
            grapheme_alloc_layout,
            grapheme_map_start,
            grapheme_map_layout,
            string_alloc_start,
            string_alloc_layout,
            hyperlink_set_start,
            hyperlink_set_layout,
            hyperlink_map_start,
            hyperlink_map_layout,
            capacity: cap,
        }
    }
}

// ---- Errors (page.zig) ----

/// Errors from grapheme operations. Port of `page.zig` `GraphemeError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphemeError {
    GraphemeAllocOutOfMemory,
    GraphemeMapOutOfMemory,
}

/// Errors from `insert_hyperlink`. Port of `page.zig` `InsertHyperlinkError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InsertHyperlinkError {
    StringsOutOfMemory,
    SetOutOfMemory,
    SetNeedsRehash,
}

/// Errors from the `clone_from` family. Port of `page.zig` `CloneFromError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CloneFromError {
    StyleSetOutOfMemory,
    StyleSetNeedsRehash,
    HyperlinkMapOutOfMemory,
    HyperlinkSetOutOfMemory,
    HyperlinkSetNeedsRehash,
    StringAllocOutOfMemory,
    GraphemeAllocOutOfMemory,
    GraphemeMapOutOfMemory,
}

impl From<GraphemeError> for CloneFromError {
    fn from(e: GraphemeError) -> Self {
        match e {
            GraphemeError::GraphemeAllocOutOfMemory => CloneFromError::GraphemeAllocOutOfMemory,
            GraphemeError::GraphemeMapOutOfMemory => CloneFromError::GraphemeMapOutOfMemory,
        }
    }
}

/// The capacity dimension exhausted during a reflow cell copy, so the caller
/// (`ReflowCursor`) knows which capacity to grow before retrying. Mirrors the
/// `IncreaseCapacity` cases used in `writeCell` plus `Rehash` (grow with no
/// dimension change).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReflowManagedError {
    Styles,
    GraphemeBytes,
    HyperlinkBytes,
    HyperlinkCells,
    StringBytes,
    Rehash,
}

/// Page integrity violations. Port of `page.zig` `IntegrityError`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntegrityError {
    BlankRowHasContent,
    ZeroRowCount,
    ZeroColCount,
    MissingGraphemeData,
    UnmarkedGraphemeCell,
    UnmarkedStyleRow,
    MissingHyperlinkData,
    UnmarkedHyperlinkRow,
    UnmarkedHyperlinkCell,
    InvalidSpacerTailLocation,
    InvalidSpacerHeadLocation,
    UnwrappedSpacerHead,
    UnmarkedGraphemeRow,
    InvalidGraphemeCount,
    MismatchedStyleRef,
    MismatchedHyperlinkRef,
}

// ---- Page ----

/// A page: one contiguous, offset-addressed block holding a grid and its side
/// tables. Port of `page.zig` `Page`.
pub struct Page {
    /// Backing memory pointer (page-aligned) and length. `owned` records
    /// whether we allocated it (and must free on drop).
    backing: storage::Backing,
    mem_len: usize,
    owned: bool,
    mapped: bool,

    rows: Offset<Row>,
    /// Offset to the base of the cells array. Rows carry their own cell offset,
    /// so this is retained for model parity (and future `get_cells` bounds
    /// asserts / PageList use) rather than read on the hot path.
    #[allow(dead_code)]
    cells: Offset<Cell>,

    pub dirty: bool,

    pub(crate) string_alloc: StringAlloc,
    grapheme_alloc: GraphemeAlloc,
    grapheme_map: GraphemeMap,
    styles: StyleSet,
    hyperlink_map: hyperlink::Map,
    hyperlink_set: HyperlinkSet,

    pub size: Size,
    pub capacity: Capacity,

    /// Suspend counter for [`Page::assert_integrity`], used only with the
    /// `slow_runtime_safety` feature. Incremented while an operation
    /// temporarily leaves the page inconsistent (e.g. reflow clone). Always
    /// zero otherwise (the field costs a word but keeps the layout uniform).
    /// Port of `page.zig` `pause_integrity_checks`.
    #[cfg_attr(not(feature = "slow_runtime_safety"), allow(dead_code))]
    pause_integrity: usize,
}

mod storage;

impl Drop for Page {
    fn drop(&mut self) {
        if self.owned {
            let base = self.backing.discard(self.mem_len);
            if self.mapped {
                // SAFETY: page owns the entire allocation until drop.
                unsafe {
                    crate::compress::mem::unmap(base, self.mem_len);
                }
                return;
            }
            // SAFETY: allocated by `alloc_zeroed` with this exact layout.
            unsafe {
                dealloc(
                    base,
                    AllocLayout::from_size_align(self.mem_len, PAGE_SIZE_MIN).unwrap(),
                );
            }
        }
    }
}

/// The number of leading cells with the style `id`, checked in blocks so that the
/// check vectorizes.
#[inline]
fn style_run_len(cells: &[Cell], id: style::Id) -> usize {
    let mut n = 0;
    for block in cells.chunks_exact(8) {
        if !block.iter().fold(true, |all, c| all & (c.style_id() == id)) {
            break;
        }
        n += block.len();
    }
    n + cells[n..].iter().take_while(|c| c.style_id() == id).count()
}

/// A fresh standard mapping held by the page pool. Leave even the row
/// headers untouched until we know which width the page will have.
pub(crate) struct ReservedPage(*mut u8);

impl ReservedPage {
    pub(crate) fn new() -> Option<Self> {
        crate::compress::mem::map(super::size_of_std_page()).map(Self)
    }

    pub(crate) fn into_page(self, cap: Capacity) -> Page {
        let layout = Layout::compute(cap);
        let len = super::size_of_std_page();
        assert!(layout.total_size <= len);
        // SAFETY: new owns a zeroed, page-aligned mapping of exactly len.
        // Transfer ownership to the page, which will unmap it on drop.
        let mut page = unsafe { Page::init_buf(self.0, len, layout, true) };
        page.mapped = true;
        std::mem::forget(self);
        page
    }
}

impl Drop for ReservedPage {
    fn drop(&mut self) {
        // SAFETY: only unused mappings reach this destructor.
        unsafe { crate::compress::mem::unmap(self.0, super::size_of_std_page()) }
    }
}

impl Page {
    /// The page's base memory pointer (immutable view). Used by hyperlink
    /// hashing/eql which chase offsets.
    #[inline]
    pub fn memory(&self) -> *const u8 {
        self.mem()
    }
    /// The page's base memory pointer (mutable view).
    #[inline]
    pub fn memory_mut(&mut self) -> *mut u8 {
        self.mem()
    }
    /// The page's base memory pointer for offset resolution. Unlike
    /// [`Self::memory_mut`] this takes `&self`, which is required by the
    /// scroll/edit paths that already hold a `*mut Page` and only read `mem`.
    #[inline]
    pub(crate) fn mem(&self) -> *mut u8 {
        self.backing.ptr()
    }

    /// Bytes retained by this page, including any unused pool tail.
    #[inline]
    pub fn byte_len(&self) -> usize {
        self.mem_len
    }

    /// Allocate a new page with page-aligned zeroed backing memory. Port of
    /// `Page.init`.
    pub fn init(cap: Capacity) -> Page {
        Self::init_at_least(cap, 0)
    }

    /// PageList pool items retain a full standard allocation even when
    /// the requested layout uses only a prefix of it.
    pub(crate) fn init_at_least(cap: Capacity, minimum: usize) -> Page {
        let l = Layout::compute(cap);
        let len = l.total_size.max(minimum);
        assert!(len <= super::size::MAX_PAGE_SIZE && len > 0 && len.is_multiple_of(PAGE_SIZE_MIN));
        if let Some(ptr) = crate::compress::mem::map(len) {
            // SAFETY: a new anonymous mapping is aligned and zeroed.
            let mut page = unsafe { Self::init_buf(ptr, len, l, true) };
            page.mapped = true;
            return page;
        }
        // SAFETY: total_size is a nonzero multiple of PAGE_SIZE_MIN.
        let backing =
            unsafe { alloc_zeroed(AllocLayout::from_size_align(len, PAGE_SIZE_MIN).unwrap()) };
        assert!(
            !backing.is_null(),
            "out of memory: cannot allocate {len} bytes for terminal text"
        );
        // SAFETY: backing is `total_size` zeroed, page-aligned bytes we own.
        unsafe { Page::init_buf(backing, len, l, true) }
    }

    /// Initialize a page into caller-provided backing memory. Port of
    /// `Page.initBuf`. `owned` controls whether Drop frees the memory.
    ///
    /// # Safety
    ///
    /// `backing` must point at `total_size` zeroed bytes aligned to
    /// `PAGE_SIZE_MIN`, valid for the page's lifetime.
    pub unsafe fn init_buf(backing: *mut u8, total_size: usize, l: Layout, owned: bool) -> Page {
        let cap = l.capacity;
        let buf = OffsetBuf::new(backing);
        let rows: Offset<Row> = buf.member(l.rows_start);
        let cells: Offset<Cell> = buf.member(l.cells_start);

        // Fix up each row's cells offset (zeroed rows point at offset 0, which
        // is only valid for row 0). Everything else is valid zeroed.
        // SAFETY: rows/cells regions in bounds per caller contract.
        unsafe {
            let rows_ptr = rows.ptr(backing);
            for y in 0..cap.rows as usize {
                let start = y * cap.cols as usize;
                let cell_ptr = cells.ptr(backing).add(start);
                let cell_off = get_offset(backing, cell_ptr);
                rows_ptr.add(y).write(Row::new_with_cells(cell_off));
            }
        }

        // SAFETY: each sub-region is disjoint and sized per the layout.
        let styles = unsafe {
            StyleSet::init_assume_zeroed(buf.add(l.styles_start), l.styles_layout, StyleContext)
        };
        let string_alloc = unsafe {
            StringAlloc::init_assume_zeroed(buf.add(l.string_alloc_start), &l.string_alloc_layout)
        };
        let grapheme_alloc = unsafe {
            GraphemeAlloc::init_assume_zeroed(
                buf.add(l.grapheme_alloc_start),
                &l.grapheme_alloc_layout,
            )
        };
        let grapheme_map = unsafe {
            GraphemeMap::init_assume_zeroed(buf.add(l.grapheme_map_start), &l.grapheme_map_layout)
        };
        let hyperlink_map = unsafe {
            hyperlink::Map::init_assume_zeroed(
                buf.add(l.hyperlink_map_start),
                &l.hyperlink_map_layout,
            )
        };
        // Hyperlink set context is (re)bound per-operation; init null.
        let hyperlink_set = unsafe {
            HyperlinkSet::init_assume_zeroed(
                buf.add(l.hyperlink_set_start),
                l.hyperlink_set_layout,
                HyperlinkContext::null(),
            )
        };

        Page {
            backing: storage::Backing::new(backing, l.total_size),
            mem_len: total_size,
            owned,
            mapped: false,
            rows,
            cells,
            dirty: false,
            string_alloc,
            grapheme_alloc,
            grapheme_map,
            styles,
            hyperlink_map,
            hyperlink_set,
            size: Size {
                cols: cap.cols,
                rows: cap.rows,
            },
            capacity: cap,
            pause_integrity: 0,
        }
    }

    /// Reinitialize the page with the same capacity (zero + init_buf). Port of
    /// `Page.reinit`.
    pub fn reinit(&mut self) {
        self.reinit_with_capacity(self.capacity);
    }

    /// Reuse this allocation for a new layout that fits.
    pub fn reinit_with_capacity(&mut self, cap: Capacity) {
        let l = Layout::compute(cap);
        assert!(l.total_size <= self.mem_len);
        // SAFETY: we own mem_len zeroable bytes. We overwrite `*self` with
        // `ptr::write` (no Drop) because Drop would free the very memory the
        // rebuilt page reuses — a use-after-free. This mirrors Zig's
        // `self.* = initBuf(...)`, which runs no destructor.
        unsafe {
            // Zero-mode release already cleared idle mappings. Writing
            // again would fault in unused rows on Linux and FreeBSD.
            // Windows leaves the contents after DiscardVirtualMemory
            // unspecified, so keep the explicit clear there.
            let cleared = self.backing.is_idle() && !cfg!(windows);
            let mem = self.backing.discard(self.mem_len);
            if !cleared {
                std::ptr::write_bytes(mem, 0, self.mem_len);
            }
            // Check the entire mapping before writing row offsets. Future
            // layouts can expose bytes beyond the previous page's prefix.
            #[cfg(feature = "slow_runtime_safety")]
            assert!(
                std::slice::from_raw_parts(mem, self.mem_len)
                    .iter()
                    .all(|&byte| byte == 0),
                "reused page contains stale bytes"
            );
            let owned = self.owned;
            let len = self.mem_len;
            let mut rebuilt = Page::init_buf(mem, len, l, owned);
            rebuilt.mapped = self.mapped;
            std::ptr::write(self as *mut Page, rebuilt);
        }
    }

    /// Opt-in integrity assertion. Port of `assertIntegrity`. Runs
    /// [`Page::verify_integrity`] under the `slow_runtime_safety` feature
    /// (upstream's build option of the same name) and panics on violation;
    /// a no-op otherwise. The full scan is far too slow to run after every
    /// mutation in ordinary debug/test builds — use
    /// [`Page::verify_integrity`] directly for explicit checks.
    #[inline]
    pub(crate) fn assert_integrity(&self) {
        #[cfg(feature = "slow_runtime_safety")]
        {
            if self.pause_integrity > 0 {
                return;
            }
            if let Err(e) = self.verify_integrity() {
                panic!("page integrity check failed: {e:?}");
            }
        }
    }

    /// Suspend/resume integrity checks across a multi-step mutation. Port of
    /// `pauseIntegrityChecks`.
    #[inline]
    pub(crate) fn pause_integrity_checks(&mut self, pause: bool) {
        #[cfg(feature = "slow_runtime_safety")]
        {
            if pause {
                self.pause_integrity += 1;
            } else {
                self.pause_integrity -= 1;
            }
        }
        #[cfg(not(feature = "slow_runtime_safety"))]
        {
            let _ = pause;
        }
    }

    /// Full page integrity verification. Port of `page.zig` `verifyIntegrity`.
    ///
    /// Checks grapheme flag ⇔ map presence, style presence + row.styled flag +
    /// ref-count floor, hyperlink flag ⇔ map + row flag + live set entry,
    /// spacer_tail/spacer_head placement, and per-row grapheme flag. The zombie
    /// style check is disabled upstream (fast paths can leave them) so we omit
    /// it. Debug/test only.
    pub fn verify_integrity(&self) -> Result<(), IntegrityError> {
        use std::collections::HashMap;

        if self.size.rows == 0 {
            return Err(IntegrityError::ZeroRowCount);
        }
        if self.size.cols == 0 {
            return Err(IntegrityError::ZeroColCount);
        }

        let mut graphemes_seen: usize = 0;
        let mut styles_seen: HashMap<style::Id, usize> = HashMap::new();
        let mut hyperlinks_seen: HashMap<hyperlink::Id, usize> = HashMap::new();
        let grapheme_count = self.grapheme_count();

        // SAFETY: rows/cells regions valid; we read within size bounds.
        unsafe {
            let rows = self.rows.ptr(self.mem());
            for y in 0..self.size.rows as usize {
                let row = rows.add(y);
                if (*row).blank()
                    && ((*row).managed_memory()
                        || (&*self.get_cells(row)).iter().any(|cell| !cell.is_zero()))
                {
                    return Err(IntegrityError::BlankRowHasContent);
                }
                let graphemes_start = graphemes_seen;
                let cells = (*row).cells().ptr(self.mem());
                for x in 0..self.size.cols as usize {
                    let cell = cells.add(x);

                    if (*cell).has_grapheme() {
                        if self.lookup_grapheme(cell).is_none() {
                            return Err(IntegrityError::MissingGraphemeData);
                        }
                        graphemes_seen += 1;
                    } else if grapheme_count > 0 && self.lookup_grapheme(cell).is_some() {
                        return Err(IntegrityError::UnmarkedGraphemeCell);
                    }

                    if (*cell).style_id() != style::DEFAULT_ID {
                        // `get` asserts the id is live.
                        let _ = self.styles.get(self.mem(), (*cell).style_id());
                        if !(*row).styled() {
                            return Err(IntegrityError::UnmarkedStyleRow);
                        }
                        *styles_seen.entry((*cell).style_id()).or_insert(0) += 1;
                    }

                    if (*cell).hyperlink() {
                        let id = self
                            .lookup_hyperlink(cell)
                            .ok_or(IntegrityError::MissingHyperlinkData)?;
                        if !(*row).hyperlink() {
                            return Err(IntegrityError::UnmarkedHyperlinkRow);
                        }
                        *hyperlinks_seen.entry(id).or_insert(0) += 1;
                        let _ = self.hyperlink_set.get(self.mem(), id);
                    } else if self.lookup_hyperlink(cell).is_some() {
                        return Err(IntegrityError::UnmarkedHyperlinkCell);
                    }

                    match (*cell).wide() {
                        Wide::Narrow | Wide::Wide => {}
                        Wide::SpacerTail => {
                            if x == 0 {
                                return Err(IntegrityError::InvalidSpacerTailLocation);
                            }
                            if (*cells.add(x - 1)).wide() != Wide::Wide {
                                return Err(IntegrityError::InvalidSpacerTailLocation);
                            }
                        }
                        Wide::SpacerHead => {
                            if x != self.size.cols as usize - 1 {
                                return Err(IntegrityError::InvalidSpacerHeadLocation);
                            }
                            if !(*row).wrap() {
                                return Err(IntegrityError::UnwrappedSpacerHead);
                            }
                        }
                    }
                }

                if graphemes_seen > graphemes_start && !(*row).grapheme() {
                    return Err(IntegrityError::UnmarkedGraphemeRow);
                }
            }

            if graphemes_seen > self.grapheme_count() {
                return Err(IntegrityError::InvalidGraphemeCount);
            }

            for (&id, &seen) in &styles_seen {
                if (self.styles.ref_count(self.mem(), id) as usize) < seen {
                    return Err(IntegrityError::MismatchedStyleRef);
                }
            }
            for (&id, &seen) in &hyperlinks_seen {
                if (self.hyperlink_set.ref_count(self.mem(), id) as usize) < seen {
                    return Err(IntegrityError::MismatchedHyperlinkRef);
                }
            }
        }

        Ok(())
    }

    // ---- accessors (page.zig:1030-1061) ----

    /// Get a mutable pointer to row `y`. Port of `getRow`.
    #[inline]
    pub fn get_row(&self, y: usize) -> *mut Row {
        debug_assert!(y < self.size.rows as usize);
        // SAFETY: y in bounds; rows region valid.
        unsafe { self.rows.ptr(self.mem()).add(y) }
    }

    /// Rotate the rows `[y_start, y_end)` right by one: `[0 1 2 3]` becomes
    /// `[3 0 1 2]`. Port of `fastmem.rotateOnceR(Row, rows)`. Rotates the `Row`
    /// structs (which hold cell/managed-memory offsets), physically leaving cell
    /// data in place but re-homing it to a different row index — exactly what the
    /// Zig scroll paths rely on. Integrity checks must be paused by the caller.
    ///
    /// # Safety
    ///
    /// `y_start < y_end <= size.rows`.
    pub(crate) unsafe fn rotate_rows_once_right(&mut self, y_start: usize, y_end: usize) {
        debug_assert!(y_start < y_end && y_end <= self.size.rows as usize);
        // SAFETY: range in bounds per caller contract; rows region valid.
        unsafe {
            let base = self.rows.ptr(self.mem());
            let last = std::ptr::read(base.add(y_end - 1));
            let mut i = y_end - 1;
            while i > y_start {
                std::ptr::write(base.add(i), std::ptr::read(base.add(i - 1)));
                i -= 1;
            }
            std::ptr::write(base.add(y_start), last);
        }
    }

    /// Rotate the rows `[y_start, y_end)` left by one: `[0 1 2 3]` becomes
    /// `[1 2 3 0]`. Port of `fastmem.rotateOnce(Row, rows)`. Rotates the `Row`
    /// structs (which hold cell/managed-memory offsets), physically leaving cell
    /// data in place but re-homing it to a different row index — the mirror of
    /// [`rotate_rows_once_right`](Self::rotate_rows_once_right), used by the
    /// scroll-up paths. Integrity checks must be paused by the caller if the
    /// intermediate state would be inspected.
    ///
    /// # Safety
    ///
    /// `y_start < y_end <= size.rows`.
    pub(crate) unsafe fn rotate_rows_once_left(&mut self, y_start: usize, y_end: usize) {
        debug_assert!(y_start < y_end && y_end <= self.size.rows as usize);
        // SAFETY: range in bounds per caller contract; rows region valid.
        unsafe {
            let base = self.rows.ptr(self.mem());
            let first = std::ptr::read(base.add(y_start));
            let mut i = y_start;
            while i < y_end - 1 {
                std::ptr::write(base.add(i), std::ptr::read(base.add(i + 1)));
                i += 1;
            }
            std::ptr::write(base.add(y_end - 1), first);
        }
    }

    /// Get the cells slice for a row. Port of `getCells`.
    ///
    /// # Safety
    ///
    /// `row` must point at a valid row of this page.
    pub unsafe fn get_cells(&self, row: *const Row) -> *mut [Cell] {
        // SAFETY: row valid per caller; its cells offset addresses `cols` cells.
        unsafe {
            let cells = (*row).cells().ptr(self.mem());
            std::ptr::slice_from_raw_parts_mut(cells, self.size.cols as usize)
        }
    }

    /// Get pointers to the row and a cell at (x, y). Port of `getRowAndCell`.
    #[inline]
    pub fn get_row_and_cell(&self, x: usize, y: usize) -> (*mut Row, *mut Cell) {
        debug_assert!(y < self.size.rows as usize && x < self.size.cols as usize);
        // SAFETY: x/y in bounds.
        unsafe {
            let base = self.mem();
            let row = self.rows.ptr(base).add(y);
            let cell = (*row).cells().ptr(base).add(x);
            (row, cell)
        }
    }

    /// Direct access to the style set (dedup + refcount). Exposed for the
    /// terminal layer and clone paths.
    pub fn styles(&mut self) -> &mut StyleSet {
        &mut self.styles
    }

    /// Direct access to the hyperlink set (dedup + refcount). Exposed for the
    /// Screen layer's cursor-hyperlink caching (release across page moves).
    ///
    /// Callers must rebind the set context (`bind_hyperlink_ctx`) before ops
    /// that hash/compare page-resident values; `release` on an id does not
    /// require it (release only touches the item meta), matching how Screen
    /// uses it.
    pub fn hyperlink_set_mut(&mut self) -> &mut hyperlink::HyperlinkSet {
        &mut self.hyperlink_set
    }

    // ---- clearCells (page.zig:1195) ----

    /// Clear cells `[left, end)` of a row, reclaiming grapheme/hyperlink/style
    /// memory. Port of `clearCells`.
    ///
    /// # Safety
    ///
    /// `row` must be a valid row of this page and `left <= end <= cols`.
    pub unsafe fn clear_cells(&mut self, row: *mut Row, left: usize, end: usize) {
        // SAFETY: row and range are valid, and zero has no managed state.
        unsafe { self.clear_cells_with_blank(row, left, end, Cell::default()) }
    }

    /// Recycle the row, keeping its cells offset and clearing all flags
    /// except dirty and blank.
    ///
    /// # Safety
    ///
    /// The row must belong to this page.
    pub unsafe fn reset_row(&mut self, row: *mut Row) {
        // SAFETY: the full row lies within the page.
        unsafe {
            self.clear_cells(row, 0, self.size.cols as usize);
            (*row).reset();
            (*row).mark_cleared();
        }
    }

    /// Clear a range using the cursor's blank cell.
    ///
    /// # Safety
    ///
    /// The row and range must be valid for this page. The blank must carry
    /// no managed memory.
    pub unsafe fn clear_cells_with_blank(
        &mut self,
        row: *mut Row,
        left: usize,
        end: usize,
        blank: Cell,
    ) {
        // SAFETY: the caller supplies a live row. A known blank owns no
        // managed data and only a zero fill leaves its cells unchanged.
        if left == end || (blank.is_zero() && unsafe { (*row).blank() }) {
            return;
        }
        // While releasing managed cells the row may contain only one half
        // of a wide character. Verify the complete replacement as a unit.
        self.pause_integrity_checks(true);
        // SAFETY: row valid per caller contract.
        unsafe {
            let mem = self.mem();
            let cells_base = (*row).cells().ptr(mem);
            let len = end - left;
            let full_row = len == self.size.cols as usize;

            if (*row).grapheme() {
                for i in left..end {
                    let cell = cells_base.add(i);
                    if (*cell).has_grapheme() {
                        self.clear_grapheme(cell);
                    }
                }
                if full_row {
                    (*row).set_grapheme(false);
                } else {
                    self.update_row_grapheme_flag(row);
                }
            }

            if (*row).hyperlink() {
                for i in left..end {
                    let cell = cells_base.add(i);
                    if (*cell).hyperlink() {
                        self.clear_hyperlink(cell);
                    }
                }
                if full_row {
                    (*row).set_hyperlink(false);
                } else {
                    self.update_row_hyperlink_flag(row);
                }
            }

            if (*row).styled() {
                // Styled cells overwhelmingly come in runs sharing the same
                // style (a colored status bar, a highlighted region, a full
                // row painted in one color), so group consecutive cells with
                // the same style id and release each run with a single
                // ref-count update instead of per cell. The release_multiple
                // ref_count >= n contract holds by construction: every cell
                // in the run held a reference. Port of upstream Screen.zig
                // clearCells (8d663a76e).
                let mut released = false;
                let mut i = left;
                while i < end {
                    let cells = std::slice::from_raw_parts(cells_base.add(i), end - i);
                    let id = cells[0].style_id();
                    let len = style_run_len(cells, id);
                    if id != style::DEFAULT_ID {
                        self.styles
                            .release_multiple(mem, id, SetId::from_usize(len));
                        released = true;
                    }
                    i += len;
                }
                if full_row {
                    (*row).set_styled(false);
                } else if !released {
                    // A scan before the fill would still see any IDs just released.
                    self.update_row_styled_flag(row);
                }
            }

            if full_row {
                (*row).set_kitty_virtual_placeholder(false);
                (*row).set_blank(blank.is_zero());
            } else if !blank.is_zero() {
                (*row).set_blank(false);
            }

            std::slice::from_raw_parts_mut(cells_base.add(left), len).fill(blank);
        }
        self.pause_integrity_checks(false);
        self.assert_integrity();
    }

    /// Like [`clear_cells`](Self::clear_cells) but fills the range with `blank`
    /// instead of the zero cell. Used by `Screen::clear_cells` to preserve the
    /// cursor background color. Port of the `@memset(cells, self.blankCell())`
    /// tail of Screen's `clearCells`.
    ///
    /// # Safety
    ///
    /// `row` valid for this page; `[left, end)` in bounds; `blank` must carry no
    /// managed memory (grapheme/style/hyperlink) — it is written raw.
    pub unsafe fn fill_cells(&mut self, row: *mut Row, left: usize, end: usize, blank: Cell) {
        // SAFETY: the row, range and blank meet the same contract.
        unsafe { self.clear_cells_with_blank(row, left, end, blank) }
    }

    // ---- grapheme ops (page.zig:1486-1660) ----

    /// Set the grapheme codepoints for a cell (asserts no existing graphemes).
    /// Port of `setGraphemes`.
    ///
    /// # Safety
    ///
    /// `row`/`cell` must be valid for this page; the cell must be a single
    /// codepoint > 0.
    pub unsafe fn set_graphemes(
        &mut self,
        row: *mut Row,
        cell: *mut Cell,
        cps: &[u32],
    ) -> Result<(), GraphemeError> {
        // SAFETY: row/cell valid per caller contract.
        unsafe {
            debug_assert!((*cell).codepoint() > 0);
            debug_assert_eq!((*cell).content_tag(), ContentTag::Codepoint);

            let mem = self.mem();
            let cell_offset = get_offset(mem, cell);
            let mut map = self.grapheme_map.map(mem);

            let cps = &cps[..cps.len().min(GRAPHEME_MAX_LEN)];
            let slice = self
                .grapheme_alloc
                .alloc::<u32>(mem, cps.len())
                .map_err(|_| GraphemeError::GraphemeAllocOutOfMemory)?;
            slice.slice_mut(mem).copy_from_slice(cps);

            let val = OffsetSlice {
                offset: get_offset(mem, slice.offset.ptr(mem)),
                len: slice.len,
            };
            if map.ensure_unused_capacity(1).is_err() {
                self.grapheme_alloc.free(mem, slice);
                return Err(GraphemeError::GraphemeMapOutOfMemory);
            }
            map.put_assume_capacity_no_clobber(cell_offset, val);

            (*cell).set_content_tag(ContentTag::CodepointGrapheme);
            (*row).set_blank(false);
            (*row).set_grapheme(true);
        }
        self.assert_integrity();
        Ok(())
    }

    /// Append a codepoint to a cell as a grapheme. Port of `appendGrapheme`.
    ///
    /// # Safety
    ///
    /// `row`/`cell` valid for this page; cell codepoint != 0.
    pub unsafe fn append_grapheme(
        &mut self,
        row: *mut Row,
        cell: *mut Cell,
        cp: u32,
    ) -> Result<(), GraphemeError> {
        // SAFETY: row/cell valid per caller contract.
        unsafe {
            let mem = self.mem();
            let cell_offset = get_offset(mem, cell);
            let mut map = self.grapheme_map.map(mem);

            if (*cell).content_tag() != ContentTag::CodepointGrapheme {
                let cps = self
                    .grapheme_alloc
                    .alloc::<u32>(mem, 1)
                    .map_err(|_| GraphemeError::GraphemeAllocOutOfMemory)?;
                cps.slice_mut(mem)[0] = cp;
                if map.ensure_unused_capacity(1).is_err() {
                    self.grapheme_alloc.free(mem, cps);
                    return Err(GraphemeError::GraphemeMapOutOfMemory);
                }
                map.put_assume_capacity_no_clobber(
                    cell_offset,
                    OffsetSlice {
                        offset: get_offset(mem, cps.offset.ptr(mem)),
                        len: 1,
                    },
                );
                (*cell).set_content_tag(ContentTag::CodepointGrapheme);
                (*row).set_blank(false);
                (*row).set_grapheme(true);
                self.assert_integrity();
                return Ok(());
            }

            debug_assert!((*row).grapheme());
            let slice_ptr = map.get_ptr(&cell_offset).unwrap();

            if (*slice_ptr).len >= GRAPHEME_MAX_LEN {
                return Ok(());
            }
            // Fast path: spare space in the last chunk.
            if !(*slice_ptr).len.is_multiple_of(GRAPHEME_CHUNK_LEN) {
                let cps = (*slice_ptr).offset.ptr(mem);
                cps.add((*slice_ptr).len).write(cp);
                (*slice_ptr).len += 1;
                self.assert_integrity();
                return Ok(());
            }

            // Slow path: grow the chunk.
            let old_len = (*slice_ptr).len;
            let cps = self
                .grapheme_alloc
                .alloc::<u32>(mem, old_len + 1)
                .map_err(|_| GraphemeError::GraphemeAllocOutOfMemory)?;
            let old = *slice_ptr;
            let new_slice = cps.slice_mut(mem);
            new_slice[..old_len].copy_from_slice(old.slice(mem));
            new_slice[old_len] = cp;
            *slice_ptr = OffsetSlice {
                offset: get_offset(mem, cps.offset.ptr(mem)),
                len: old_len + 1,
            };
            self.grapheme_alloc.free(mem, old);
        }
        self.assert_integrity();
        Ok(())
    }

    /// Look up the extra grapheme codepoints for a cell. Port of `lookupGrapheme`.
    ///
    /// # Safety
    ///
    /// `cell` must be a valid cell of this page.
    pub unsafe fn lookup_grapheme(&self, cell: *const Cell) -> Option<*const [u32]> {
        // SAFETY: cell valid per caller.
        unsafe {
            let mem = self.mem();
            let cell_offset = get_offset(self.mem(), cell);
            let map = self.grapheme_map.map(mem);
            let slice = map.get(&cell_offset)?;
            Some(slice.slice(self.mem()) as *const [u32])
        }
    }

    /// Move graphemes between cells (map keyed by offset). Port of `moveGrapheme`.
    pub(crate) unsafe fn move_grapheme(&mut self, src: *mut Cell, dst: *mut Cell) {
        // SAFETY: cells valid per caller of the calling method.
        unsafe {
            let mem = self.mem();
            let src_offset = get_offset(mem, src);
            let dst_offset = get_offset(mem, dst);
            let mut map = self.grapheme_map.map(mem);
            let value = map.fetch_remove(&src_offset).unwrap();
            map.put_assume_capacity_no_clobber(dst_offset, value);
        }
    }

    /// Clear a cell's graphemes. Port of `clearGrapheme`.
    pub(crate) unsafe fn clear_grapheme(&mut self, cell: *mut Cell) {
        // SAFETY: cell valid per caller of the calling method.
        unsafe {
            let mem = self.mem();
            let cell_offset = get_offset(mem, cell);
            let mut map = self.grapheme_map.map(mem);
            let slice = map.fetch_remove(&cell_offset).unwrap();
            self.grapheme_alloc.free(mem, slice);
            (*cell).set_content_tag(ContentTag::Codepoint);
        }
        self.assert_integrity();
    }

    /// Recompute a row's grapheme flag. Port of `updateRowGraphemeFlag`.
    pub(crate) unsafe fn update_row_grapheme_flag(&self, row: *mut Row) {
        // SAFETY: row valid per caller.
        unsafe {
            let base = (*row).cells().ptr(self.mem());
            for i in 0..self.size.cols as usize {
                if (*base.add(i)).has_grapheme() {
                    return;
                }
            }
            (*row).set_grapheme(false);
        }
    }

    /// Number of unique cells with grapheme data. Port of `graphemeCount`.
    pub fn grapheme_count(&self) -> usize {
        // SAFETY: map region valid.
        unsafe { self.grapheme_map.map(self.mem()).count() as usize }
    }

    /// Grapheme map capacity. Port of `graphemeCapacity`.
    pub fn grapheme_capacity(&self) -> usize {
        // SAFETY: map region valid.
        unsafe { self.grapheme_map.map(self.mem()).capacity() as usize }
    }

    /// Recompute a row's styled flag. Port of `updateRowStyledFlag`.
    unsafe fn update_row_styled_flag(&self, row: *mut Row) {
        // SAFETY: row valid per caller.
        unsafe {
            let base = (*row).cells().ptr(self.mem());
            for i in 0..self.size.cols as usize {
                if (*base.add(i)).has_styling() {
                    return;
                }
            }
            (*row).set_styled(false);
        }
    }

    // ---- hyperlink ops (page.zig:1273-1482) ----

    /// Look up the hyperlink ID for a cell. Port of `lookupHyperlink`.
    ///
    /// # Safety
    ///
    /// `cell` valid for this page.
    pub unsafe fn lookup_hyperlink(&self, cell: *const Cell) -> Option<hyperlink::Id> {
        // SAFETY: cell valid per caller.
        unsafe {
            let mem = self.mem();
            let cell_offset = get_offset(self.mem(), cell);
            self.hyperlink_map.map(mem).get(&cell_offset)
        }
    }

    /// The owned, page-independent [`hyperlink::LinkKey`] for a cell, if it
    /// carries a hyperlink. Resolves the cell's page-local id through the
    /// hyperlink set and copies the id/URI bytes out, so the result can be
    /// compared across pages by value (mirroring `PageEntry::eql`). Used to
    /// carry hyperlink identity through the snapshot boundary (R7 links).
    ///
    /// # Safety
    ///
    /// `cell` valid for this page.
    pub unsafe fn hyperlink_key(&self, cell: *const Cell) -> Option<hyperlink::LinkKey> {
        // SAFETY: cell valid per caller; the resolved entry's string offsets are
        // valid against this page's base (`self.mem()`), same as `writeAtlas`'s
        // capacity pass reads them.
        unsafe {
            let id = self.lookup_hyperlink(cell)?;
            let entry = &*self.hyperlink_set_get(id);
            let uri = entry.uri.slice(self.mem()).to_vec();
            Some(match entry.id {
                hyperlink::EntryId::Implicit(counter) => hyperlink::LinkKey::Implicit(counter, uri),
                hyperlink::EntryId::Explicit(slice) => {
                    hyperlink::LinkKey::Explicit(slice.slice(self.mem()).to_vec(), uri)
                }
            })
        }
    }

    /// Clear a cell's hyperlink. Port of `clearHyperlink`.
    ///
    /// # Safety
    ///
    /// `cell` valid for this page.
    pub unsafe fn clear_hyperlink(&mut self, cell: *mut Cell) {
        // SAFETY: cell valid per caller.
        unsafe {
            let mem = self.mem();
            let cell_offset = get_offset(mem, cell);
            let mut map = self.hyperlink_map.map(mem);
            let Some(id) = map.fetch_remove(&cell_offset) else {
                return;
            };
            self.bind_hyperlink_ctx();
            self.hyperlink_set.release(mem, id);
            (*cell).set_hyperlink(false);
        }
        self.assert_integrity();
    }

    /// Recompute a row's hyperlink flag. Port of `updateRowHyperlinkFlag`.
    pub(crate) unsafe fn update_row_hyperlink_flag(&self, row: *mut Row) {
        // SAFETY: row valid per caller.
        unsafe {
            let base = (*row).cells().ptr(self.mem());
            for i in 0..self.size.cols as usize {
                if (*base.add(i)).hyperlink() {
                    return;
                }
            }
            (*row).set_hyperlink(false);
        }
    }

    /// Set a cell's hyperlink to `id`, releasing the old one. Port of
    /// `setHyperlink`. Does NOT increment the new hyperlink's ref count.
    ///
    /// # Safety
    ///
    /// `row`/`cell` valid for this page.
    pub unsafe fn set_hyperlink(
        &mut self,
        row: *mut Row,
        cell: *mut Cell,
        id: hyperlink::Id,
    ) -> Result<(), OutOfMemory> {
        // SAFETY: row/cell valid per caller.
        unsafe {
            let mem = self.mem();
            let cell_offset = get_offset(mem, cell);
            let mut map = self.hyperlink_map.map(mem);
            let gop = match map.get_or_put(cell_offset) {
                Ok(g) => g,
                Err(_) => return Err(OutOfMemory),
            };

            if gop.found_existing {
                self.bind_hyperlink_ctx();
                self.hyperlink_set.release(mem, *gop.value_ptr);
                if *gop.value_ptr == id {
                    debug_assert!((*row).hyperlink());
                    (*cell).set_hyperlink(true);
                    self.assert_integrity();
                    return Ok(());
                }
            }

            *gop.value_ptr = id;
            (*cell).set_hyperlink(true);
            (*row).set_hyperlink(true);
            (*row).set_blank(false);
        }
        self.assert_integrity();
        Ok(())
    }

    /// Move a hyperlink between cells (map keyed by offset). Does NOT touch cell
    /// flags. Port of `moveHyperlink`.
    unsafe fn move_hyperlink(&mut self, src: *mut Cell, dst: *mut Cell) {
        // SAFETY: cells valid per caller of the calling method.
        unsafe {
            let mem = self.mem();
            let src_offset = get_offset(mem, src);
            let dst_offset = get_offset(mem, dst);
            let mut map = self.hyperlink_map.map(mem);
            let value = map.fetch_remove(&src_offset).unwrap();
            map.put_assume_capacity_no_clobber(dst_offset, value);
        }
    }

    /// Number of unique cells with hyperlink data. Port of `hyperlinkCount`.
    pub fn hyperlink_count(&self) -> usize {
        // SAFETY: map region valid.
        unsafe { self.hyperlink_map.map(self.mem()).count() as usize }
    }

    /// Hyperlink map capacity — the number of unique cells that can hold
    /// hyperlink data. This is the load-factor-bounded `max_load`, not the raw
    /// slot count. Port of `hyperlinkCapacity`.
    pub fn hyperlink_capacity(&self) -> usize {
        // SAFETY: map region valid.
        unsafe { self.hyperlink_map.map(self.mem()).max_load() as usize }
    }

    pub fn hyperlink_cells_free(&self) -> usize {
        self.hyperlink_capacity() - self.hyperlink_count()
    }

    /// Record a run of fresh linked cells with a single refcount update.
    ///
    /// # Safety
    ///
    /// The cells must be in this row, newly flagged with no previous map
    /// entries. The map must have room for the run and the ID must be live.
    pub unsafe fn set_hyperlink_run(&mut self, row: *mut Row, cells: &[Cell], id: hyperlink::Id) {
        debug_assert!(cells.len() <= self.hyperlink_cells_free());
        // SAFETY: cells, row and ID meet the caller contract.
        unsafe {
            let mut map = self.hyperlink_map.map(self.mem());
            for cell in cells {
                map.put_assume_capacity_no_clobber(get_offset(self.mem(), cell), id);
            }
            (*row).set_hyperlink(true);
            (*row).set_blank(false);
            self.hyperlink_set
                .use_multiple(self.mem(), id, cells.len() as hyperlink::Id);
        }
        self.assert_integrity();
    }

    /// Insert a hyperlink (URI + optional explicit id) into the page, returning
    /// its set ID. Port of `insertHyperlink`. Strings are NOT de-duped.
    ///
    /// The `uri` and (for explicit) `id` are borrowed byte slices.
    pub fn insert_hyperlink(
        &mut self,
        uri: &[u8],
        id: HyperlinkInsertId,
    ) -> Result<hyperlink::Id, InsertHyperlinkError> {
        // SAFETY: string_alloc/set regions valid.
        unsafe {
            let mem = self.mem();

            let uri_slice = self
                .string_alloc
                .alloc::<u8>(mem, uri.len())
                .map_err(|_| InsertHyperlinkError::StringsOutOfMemory)?;
            uri_slice.slice_mut(mem).copy_from_slice(uri);
            let page_uri = uri_slice;

            let page_id = match id {
                HyperlinkInsertId::Implicit(v) => EntryId::Implicit(v),
                HyperlinkInsertId::Explicit(idbytes) => {
                    let idslice = match self.string_alloc.alloc::<u8>(mem, idbytes.len()) {
                        Ok(s) => s,
                        Err(_) => {
                            self.string_alloc.free(mem, uri_slice);
                            return Err(InsertHyperlinkError::StringsOutOfMemory);
                        }
                    };
                    idslice.slice_mut(mem).copy_from_slice(idbytes);
                    EntryId::Explicit(idslice)
                }
            };

            let entry = PageEntry {
                id: page_id,
                uri: page_uri,
            };

            self.bind_hyperlink_ctx();
            let alloc: *mut StringAlloc = &raw mut self.string_alloc;
            match self.hyperlink_set.add(mem, entry) {
                Ok(id) => Ok(id),
                Err(AddError::OutOfMemory) => {
                    // Free the strings we allocated.
                    entry.free(mem, alloc);
                    Err(InsertHyperlinkError::SetOutOfMemory)
                }
                Err(AddError::NeedsRehash) => {
                    entry.free(mem, alloc);
                    Err(InsertHyperlinkError::SetNeedsRehash)
                }
            }
        }
    }

    /// Rebind the hyperlink set's context to this page (same source and dest).
    ///
    /// The context holds the page's memory base and a pointer to its
    /// `string_alloc` *field* — both disjoint from `hyperlink_set` — so the set
    /// can be `&mut`-borrowed for the operation without invalidating them under
    /// Stacked Borrows (a self-aliasing `*mut Page` would be invalidated).
    fn bind_hyperlink_ctx(&mut self) {
        let base = self.mem();
        let alloc: *mut StringAlloc = &raw mut self.string_alloc;
        let ctx = self.hyperlink_set.context_mut();
        ctx.dst_base = base;
        ctx.dst_alloc = alloc;
        ctx.src_base = base;
    }

    /// Rebind the hyperlink context for a cross-page clone: destination is this
    /// page; probe values live against `src_base`.
    fn bind_hyperlink_ctx_src(&mut self, src_base: *const u8) {
        let base = self.mem();
        let alloc: *mut StringAlloc = &raw mut self.string_alloc;
        let ctx = self.hyperlink_set.context_mut();
        ctx.dst_base = base;
        ctx.dst_alloc = alloc;
        ctx.src_base = src_base;
    }

    // ---- moveCells / swapCells (page.zig:1066-1188) ----

    /// Move `len` cells from `src_row[src_left..]` to `dst_row[dst_left..]`,
    /// blanking the source. Port of `moveCells`.
    ///
    /// # Safety
    ///
    /// Rows valid for this page; ranges in bounds.
    pub unsafe fn move_cells(
        &mut self,
        src_row: *mut Row,
        src_left: usize,
        dst_row: *mut Row,
        dst_left: usize,
        len: usize,
    ) {
        // SAFETY: rows valid per caller.
        unsafe {
            let mem = self.mem();
            self.clear_cells(dst_row, dst_left, dst_left + len);

            let src_base = (*src_row).cells().ptr(mem);
            let dst_base = (*dst_row).cells().ptr(mem);

            (*dst_row).set_blank(false);
            let prompt = if len == self.size.cols as usize {
                (*src_row).semantic_prompt()
            } else {
                (*dst_row)
                    .semantic_prompt()
                    .combine((*src_row).semantic_prompt())
            };
            (*dst_row).set_semantic_prompt(prompt);

            // Styles travel with the cell. Only offset-keyed data and
            // placeholders need per-cell work.
            if !(*src_row).grapheme()
                && !(*src_row).hyperlink()
                && !(*src_row).kitty_virtual_placeholder()
            {
                std::ptr::copy(src_base.add(src_left), dst_base.add(dst_left), len);
            } else {
                for i in 0..len {
                    let src = src_base.add(src_left + i);
                    let dst = dst_base.add(dst_left + i);
                    *dst = *src;
                    if (*src).has_grapheme() {
                        (*dst).set_content_tag(ContentTag::Codepoint);
                        self.move_grapheme(src, dst);
                        (*src).set_content_tag(ContentTag::Codepoint);
                        (*dst).set_content_tag(ContentTag::CodepointGrapheme);
                        (*dst_row).set_grapheme(true);
                    }
                    if (*src).hyperlink() {
                        (*dst).set_hyperlink(false);
                        self.move_hyperlink(src, dst);
                        (*dst).set_hyperlink(true);
                        (*dst_row).set_hyperlink(true);
                    }
                    if (*src).codepoint() == KITTY_PLACEHOLDER {
                        (*dst_row).set_kitty_virtual_placeholder(true);
                    }
                }
            }

            // dst styled if any moved cell is styled.
            if !(*dst_row).styled() {
                let mut styled = false;
                for i in 0..len {
                    if (*dst_base.add(dst_left + i)).style_id() != style::DEFAULT_ID {
                        styled = true;
                        break;
                    }
                }
                (*dst_row).set_styled(styled);
            }

            // Zero source cells directly (do NOT clearCells: refs were moved).
            std::ptr::write_bytes(src_base.add(src_left), 0, len);
            if len == self.size.cols as usize {
                (*src_row).set_grapheme(false);
                (*src_row).set_hyperlink(false);
                (*src_row).set_styled(false);
                (*src_row).set_kitty_virtual_placeholder(false);
            }
        }
        self.assert_integrity();
    }

    /// Swap two cells within the same row as quickly as possible. Port of
    /// `swapCells`.
    ///
    /// # Safety
    ///
    /// `src`/`dst` must be valid cell pointers within this page.
    pub unsafe fn swap_cells(&mut self, src: *mut Cell, dst: *mut Cell) {
        // SAFETY: cells valid per caller.
        unsafe {
            let mem = self.mem();

            // Graphemes are keyed by cell offset so we do have to move them.
            // We do this first so that all our grapheme state is correct.
            if (*src).has_grapheme() || (*dst).has_grapheme() {
                if (*src).has_grapheme() && !(*dst).has_grapheme() {
                    self.move_grapheme(src, dst);
                } else if !(*src).has_grapheme() && (*dst).has_grapheme() {
                    self.move_grapheme(dst, src);
                } else {
                    // Both had graphemes, so we have to manually swap.
                    let src_offset = get_offset(mem, src);
                    let dst_offset = get_offset(mem, dst);
                    let map = self.grapheme_map.map(mem);
                    let src_value = map.get_ptr(&src_offset).unwrap();
                    let dst_value = map.get_ptr(&dst_offset).unwrap();
                    std::ptr::swap(src_value, dst_value);
                }
            }

            // Hyperlinks are keyed by cell offset.
            if (*src).hyperlink() || (*dst).hyperlink() {
                if (*src).hyperlink() && !(*dst).hyperlink() {
                    self.move_hyperlink(src, dst);
                } else if !(*src).hyperlink() && (*dst).hyperlink() {
                    self.move_hyperlink(dst, src);
                } else {
                    // Both had hyperlinks, so we have to manually swap.
                    let src_offset = get_offset(mem, src);
                    let dst_offset = get_offset(mem, dst);
                    let map = self.hyperlink_map.map(mem);
                    let src_value = map.get_ptr(&src_offset).unwrap();
                    let dst_value = map.get_ptr(&dst_offset).unwrap();
                    std::ptr::swap(src_value, dst_value);
                }
            }

            // Copy the metadata. Styles are keyed by ID and we're preserving the
            // exact ref count and row state here, so no style accounting needed.
            std::ptr::swap(src, dst);
        }
        self.assert_integrity();
    }

    /// Compute the minimal capacity that can hold rows `[y_start, y_end)`. Port
    /// of `exactRowCapacity`. Used by PageList compaction.
    ///
    /// # Safety
    ///
    /// `y_start < y_end <= size.rows`.
    pub unsafe fn exact_row_capacity(&self, y_start: usize, y_end: usize) -> Capacity {
        debug_assert!(y_start < y_end && y_end <= self.size.rows as usize);
        // SAFETY: row range in bounds per caller contract.
        unsafe {
            // Style and hyperlink IDs are both u16; reuse one bitset for both.
            let mut id_seen = [0u64; (u16::MAX as usize + 1) / 64];
            let mut grapheme_bytes = 0usize;

            // Pass 1: unique styles + grapheme bytes.
            for y in y_start..y_end {
                let row = self.rows.ptr(self.mem()).add(y);
                let base = (*row).cells().ptr(self.mem());
                for x in 0..self.size.cols as usize {
                    let cell = base.add(x);
                    if (*cell).style_id() != style::DEFAULT_ID {
                        let id = (*cell).style_id() as usize;
                        id_seen[id / 64] |= 1 << (id % 64);
                    }
                    if (*cell).has_grapheme()
                        && let Some(cps) = self.lookup_grapheme(cell)
                    {
                        let cps: &[u32] = &*cps;
                        grapheme_bytes += GraphemeAlloc::bytes_required::<u32>(cps.len());
                    }
                }
            }
            let unique_styles = id_seen.iter().map(|word| word.count_ones() as usize).sum();
            let styles_cap = StyleSet::capacity_for_count(unique_styles);

            // Pass 2: unique hyperlinks + string bytes + hyperlink cells.
            id_seen.fill(0);
            let mut hyperlink_cells = 0usize;
            let mut string_bytes = 0usize;
            for y in y_start..y_end {
                let row = self.rows.ptr(self.mem()).add(y);
                let base = (*row).cells().ptr(self.mem());
                for x in 0..self.size.cols as usize {
                    let cell = base.add(x);
                    if (*cell).hyperlink() {
                        hyperlink_cells += 1;
                        if let Some(id) = self.lookup_hyperlink(cell)
                            && id_seen[id as usize / 64] & (1 << (id % 64)) == 0
                        {
                            id_seen[id as usize / 64] |= 1 << (id % 64);
                            let entry = &*self.hyperlink_set_get(id);
                            string_bytes += StringAlloc::bytes_required::<u8>(entry.uri.len);
                            if let EntryId::Explicit(slice) = entry.id {
                                string_bytes += StringAlloc::bytes_required::<u8>(slice.len);
                            }
                        }
                    }
                }
            }
            let unique_links = id_seen.iter().map(|word| word.count_ones() as usize).sum();
            Capacity {
                cols: self.size.cols,
                rows: (y_end - y_start) as CellCountInt,
                styles: styles_cap as StyleCountInt,
                grapheme_bytes: grapheme_bytes as GraphemeBytesInt,
                hyperlink_bytes: Self::hyperlink_bytes_for_count(unique_links) as HyperlinkCountInt,
                hyperlink_cells: hyperlink_cells.min(HyperlinkCountInt::MAX as usize)
                    as HyperlinkCountInt,
                string_bytes: string_bytes as StringBytesInt,
            }
        }
    }

    pub fn hyperlink_bytes_for_count(unique: usize) -> usize {
        HyperlinkSet::capacity_for_count(unique) * hyperlink_item_size()
    }

    pub fn usage(&self) -> Usage {
        // SAFETY: both allocators read only their own bitmap in this page.
        unsafe {
            Usage {
                styles: Amount {
                    used: self.styles.count(),
                    capacity: self.styles.capacity(),
                },
                grapheme_bytes: Amount {
                    used: self.grapheme_alloc.used_bytes(self.mem()),
                    capacity: self.grapheme_alloc.capacity_bytes(),
                },
                string_bytes: Amount {
                    used: self.string_alloc.used_bytes(self.mem()),
                    capacity: self.string_alloc.capacity_bytes(),
                },
                hyperlink_set: Amount {
                    used: self.hyperlink_set.count(),
                    capacity: self.hyperlink_set.capacity(),
                },
                hyperlink_map: Amount {
                    used: self.hyperlink_count(),
                    capacity: self.hyperlink_capacity(),
                },
            }
        }
    }

    // ---- cloneFrom family (page.zig:797-1027) ----

    /// Clone rows `[y_start, y_end)` of `other` into this page. Port of
    /// `cloneFrom`.
    ///
    /// # Safety
    ///
    /// `other` valid; row ranges fit this page.
    pub unsafe fn clone_from(
        &mut self,
        other: *const Page,
        y_start: usize,
        y_end: usize,
    ) -> Result<(), CloneFromError> {
        // SAFETY: other valid per caller.
        unsafe {
            debug_assert!(y_start <= y_end && y_end <= (*other).size.rows as usize);
            debug_assert!(y_end - y_start <= self.size.rows as usize);
            for (i, y) in (y_start..y_end).enumerate() {
                let src_row = (*other).rows.ptr((*other).mem()).add(y);
                let dst_row = self.rows.ptr(self.mem()).add(i);
                self.clone_partial_row_from(other, dst_row, src_row, 0, self.size.cols as usize)?;
            }
        }
        self.assert_integrity();
        Ok(())
    }

    /// Clone a full row from another page. Port of `cloneRowFrom`.
    ///
    /// # Safety
    ///
    /// Rows valid for their respective pages.
    pub unsafe fn clone_row_from(
        &mut self,
        other: *const Page,
        dst_row: *mut Row,
        src_row: *const Row,
    ) -> Result<(), CloneFromError> {
        // SAFETY: per caller.
        unsafe { self.clone_partial_row_from(other, dst_row, src_row, 0, self.size.cols as usize) }
    }

    /// Clone a (partial) row from `other`, re-homing managed memory. Port of
    /// `clonePartialRowFrom`.
    ///
    /// # Safety
    ///
    /// Rows valid for their respective pages; `x_start <= x_end_req`.
    pub unsafe fn clone_partial_row_from(
        &mut self,
        other: *const Page,
        dst_row: *mut Row,
        src_row: *const Row,
        x_start: usize,
        x_end_req: usize,
    ) -> Result<(), CloneFromError> {
        // SAFETY: the rows and column range are valid per caller.
        unsafe {
            self.clone_partial_row_from_mode::<false>(other, dst_row, src_row, x_start, x_end_req)
        }
    }

    /// Copy the row even when some managed data will not fit. The base
    /// codepoint and every item that does fit are preserved independently.
    ///
    /// # Safety
    ///
    /// The source must be a different page. Rows and range must satisfy
    /// [Self::clone_partial_row_from].
    pub unsafe fn clone_partial_row_from_lossy(
        &mut self,
        other: *const Page,
        dst_row: *mut Row,
        src_row: *const Row,
        x_start: usize,
        x_end_req: usize,
    ) {
        debug_assert!(!std::ptr::eq(other, self));
        // SAFETY: the rows and column range are valid per caller.
        unsafe {
            self.clone_partial_row_from_mode::<true>(other, dst_row, src_row, x_start, x_end_req)
        }
        .expect("lossy clone discards items that do not fit");
    }

    unsafe fn clone_partial_row_from_mode<const LOSSY: bool>(
        &mut self,
        other: *const Page,
        dst_row: *mut Row,
        src_row: *const Row,
        x_start: usize,
        x_end_req: usize,
    ) -> Result<(), CloneFromError> {
        // SAFETY: rows valid per caller.
        unsafe {
            let same_page = std::ptr::eq(other, self as *const Page);
            let mem = self.mem();
            let other_mem = (*other).mem();

            let cell_len = (self.size.cols as usize).min((*other).size.cols as usize);
            let x_end = x_end_req.min(cell_len);
            debug_assert!(x_start <= x_end);

            let other_base = (*src_row).cells().ptr(other_mem);
            let dst_base = (*dst_row).cells().ptr(mem);

            if (*dst_row).managed_memory() {
                self.clear_cells(dst_row, x_start, x_end);
            }

            // Copy row metadata but preserve the dst cells offset (and, for
            // partial copies, dst's wrap/managed/dirty state).
            let dst_cells_off = (*dst_row).cells();
            let mut copy = *src_row;
            if (x_end - x_start) < self.size.cols as usize {
                copy.set_wrap((*dst_row).wrap());
                copy.set_wrap_continuation((*dst_row).wrap_continuation());
                copy.set_grapheme((*dst_row).grapheme());
                copy.set_hyperlink((*dst_row).hyperlink());
                copy.set_styled((*dst_row).styled());
                copy.set_dirty(copy.dirty() || (*dst_row).dirty());
                copy.set_blank((*src_row).blank() && (*dst_row).blank());
                copy.set_kitty_virtual_placeholder(
                    (*src_row).kitty_virtual_placeholder()
                        || (*dst_row).kitty_virtual_placeholder(),
                );
                copy.set_semantic_prompt(
                    (*src_row)
                        .semantic_prompt()
                        .combine((*dst_row).semantic_prompt()),
                );
            }
            copy.set_cells(dst_cells_off);
            *dst_row = copy;

            if !(*src_row).managed_memory() {
                std::ptr::copy(
                    other_base.add(x_start),
                    dst_base.add(x_start),
                    x_end - x_start,
                );
            } else {
                for i in x_start..x_end {
                    let src_cell = other_base.add(i);
                    let dst_cell = dst_base.add(i);
                    *dst_cell = *src_cell;
                    // Reset managed markers so an early error can't trip checks.
                    (*dst_cell).set_hyperlink(false);
                    (*dst_cell).set_style_id(style::DEFAULT_ID);
                    if (*dst_cell).content_tag() == ContentTag::CodepointGrapheme {
                        (*dst_cell).set_content_tag(ContentTag::Codepoint);
                    }

                    if (*src_cell).has_grapheme() {
                        let cps = (*other).lookup_grapheme(src_cell).unwrap();
                        let result = self.set_graphemes(dst_row, dst_cell, &*cps);
                        if !LOSSY {
                            result?;
                        }
                    }

                    if (*src_cell).hyperlink() {
                        let result = self.clone_hyperlink_from(other, src_cell, dst_row, dst_cell);
                        if !LOSSY {
                            result?;
                        }
                    }

                    if (*src_cell).style_id() != style::DEFAULT_ID {
                        (*dst_row).set_styled(true);
                        if same_page {
                            (*dst_cell).set_style_id((*src_cell).style_id());
                            self.styles.use_id(mem, (*dst_cell).style_id());
                        } else {
                            let other_style = *(*other).styles_get((*src_cell).style_id());
                            let sid = match self.styles.add_with_id(
                                mem,
                                other_style,
                                (*src_cell).style_id(),
                            ) {
                                Ok(Some(i)) => i,
                                Ok(None) => (*src_cell).style_id(),
                                Err(_) if LOSSY => style::DEFAULT_ID,
                                Err(AddError::OutOfMemory) => {
                                    return Err(CloneFromError::StyleSetOutOfMemory);
                                }
                                Err(AddError::NeedsRehash) => {
                                    return Err(CloneFromError::StyleSetNeedsRehash);
                                }
                            };
                            (*dst_cell).set_style_id(sid);
                        }
                    }

                    if (*src_cell).codepoint() == KITTY_PLACEHOLDER {
                        (*dst_row).set_kitty_virtual_placeholder(true);
                    }
                }
            }

            // Growing columns: clear a stale spacer_head on the old last col.
            if self.size.cols > (*other).size.cols {
                let last = dst_base.add((*other).size.cols as usize - 1);
                if (*last).wide() == Wide::SpacerHead {
                    (*last).set_wide(Wide::Narrow);
                }
            }
        }
        Ok(())
    }

    /// Copy one hyperlink, reclaiming any strings the destination set rejects.
    unsafe fn clone_hyperlink_from(
        &mut self,
        other: *const Page,
        src_cell: *const Cell,
        dst_row: *mut Row,
        dst_cell: *mut Cell,
    ) -> Result<(), CloneFromError> {
        // SAFETY: the caller has cleared the destination and the source link is live.
        unsafe {
            if self.hyperlink_cells_free() == 0 {
                return Err(CloneFromError::HyperlinkMapOutOfMemory);
            }
            let id = (*other).lookup_hyperlink(src_cell).unwrap();
            let mem = self.mem();
            let dst_id = if std::ptr::eq(other, self) {
                self.hyperlink_set.use_id(mem, id);
                id
            } else {
                let other_link = *(*other).hyperlink_set_get(id);
                self.bind_hyperlink_ctx_src((*other).mem());
                if let Some(i) = self.hyperlink_set.lookup(mem, &other_link) {
                    self.hyperlink_set.use_id(mem, i);
                    i
                } else {
                    let link = other_link
                        .dupe((*other).mem(), mem, &raw mut self.string_alloc)
                        .map_err(|_| CloneFromError::StringAllocOutOfMemory)?;
                    self.bind_hyperlink_ctx();
                    match self.hyperlink_set.add_with_id(mem, link, id) {
                        Ok(i) => i.unwrap_or(id),
                        Err(e) => {
                            link.free(mem, &raw mut self.string_alloc);
                            return Err(match e {
                                AddError::OutOfMemory => CloneFromError::HyperlinkSetOutOfMemory,
                                AddError::NeedsRehash => CloneFromError::HyperlinkSetNeedsRehash,
                            });
                        }
                    }
                }
            };
            if self.set_hyperlink(dst_row, dst_cell, dst_id).is_err() {
                self.bind_hyperlink_ctx();
                self.hyperlink_set.release(mem, dst_id);
                return Err(CloneFromError::HyperlinkMapOutOfMemory);
            }
            Ok(())
        }
    }

    /// Read-only access to a hyperlink set value by ID (for clone paths).
    ///
    /// # Safety
    ///
    /// `id` must be a live entry in this page's hyperlink set.
    pub(crate) unsafe fn hyperlink_set_get(&self, id: hyperlink::Id) -> *const PageEntry {
        // SAFETY: id valid per caller.
        unsafe { self.hyperlink_set.get(self.mem(), id) as *const PageEntry }
    }

    /// Read-only access to a style set value by ID (for clone paths).
    ///
    /// # Safety
    ///
    /// `id` must be a live entry in this page's style set.
    unsafe fn styles_get(&self, id: style::Id) -> *const Style {
        // SAFETY: id valid per caller.
        unsafe { self.styles.get(self.mem(), id) as *const Style }
    }

    /// Resolve an interned style id to a pointer to its [`Style`] value, without
    /// changing the ref count. Read-only accessor for the snapshot/read-back
    /// path (`crate::snapshot`).
    ///
    /// # Safety
    /// `id` must be a live, non-default style id in this page (ref count > 0),
    /// i.e. exactly the `style_id()` of one of this page's cells.
    pub(crate) unsafe fn style_by_id(&self, id: style::Id) -> *const Style {
        // SAFETY: per caller contract.
        unsafe { self.styles_get(id) }
    }

    /// Copy the managed memory (grapheme / hyperlink / style) of a source cell
    /// into an already-basic-initialized destination cell, for reflow. Port of
    /// the managed-memory section of `PageList.zig` `ReflowCursor.writeCell`
    /// (`:1552-1802`).
    ///
    /// The destination cell must already have its unmanaged bits set and its
    /// managed markers cleared (content_tag=codepoint, hyperlink=false,
    /// style_id=default) — the caller does this. This copies only the managed
    /// side tables. On capacity exhaustion it returns the exhausted dimension so
    /// the caller can grow the page and retry the whole cell; it does NOT modify
    /// capacity itself. Partial managed writes on error are left in a valid state
    /// (the caller's page-grow reinit discards uncommitted managed memory).
    ///
    /// # Safety
    ///
    /// `src_page` valid; `src_cell` a cell of `src_page`; `dst_row`/`dst_cell`
    /// valid cells of `self`.
    pub unsafe fn reflow_copy_managed(
        &mut self,
        src_page: *const Page,
        src_cell: *const Cell,
        dst_row: *mut Row,
        dst_cell: *mut Cell,
    ) -> Result<(), ReflowManagedError> {
        // SAFETY: pointers valid per caller contract.
        unsafe {
            let mem = self.mem();
            let src_mem = (*src_page).mem();

            // Grapheme data.
            if (*src_cell).content_tag() == ContentTag::CodepointGrapheme {
                let cps = &*(*src_page).lookup_grapheme(src_cell).unwrap();

                if self.grapheme_count() >= self.grapheme_capacity() {
                    return Err(ReflowManagedError::GraphemeBytes);
                }
                // Probe that we can allocate the grapheme bytes.
                match self.grapheme_alloc.alloc::<u32>(mem, cps.len()) {
                    Ok(slice) => self.grapheme_alloc.free(mem, slice),
                    Err(_) => return Err(ReflowManagedError::GraphemeBytes),
                }
                // This must succeed now; on failure degrade to replacement char.
                if self.set_graphemes(dst_row, dst_cell, cps).is_err() {
                    (*dst_cell).set_content_tag(ContentTag::Codepoint);
                    (*dst_cell).set_codepoint(0xFFFD);
                }
            }

            // Hyperlink data.
            if (*src_cell).hyperlink() {
                let src_id = (*src_page).lookup_hyperlink(src_cell).unwrap();
                let src_link = *(*src_page).hyperlink_set_get(src_id);

                if self.hyperlink_count() >= self.hyperlink_capacity() {
                    return Err(ReflowManagedError::HyperlinkCells);
                }

                // URI and ID are separately chunk-rounded by dupe. A probe
                // of the combined length cannot predict either allocation.
                let dst_alloc: *mut StringAlloc = &raw mut self.string_alloc;
                let dst_link = match src_link.dupe(src_mem, mem, dst_alloc) {
                    Ok(l) => l,
                    Err(_) => return Err(ReflowManagedError::StringBytes),
                };

                self.bind_hyperlink_ctx();
                let dst_id = match self.hyperlink_set.add_with_id(mem, dst_link, src_id) {
                    Ok(Some(i)) => i,
                    Ok(None) => src_id,
                    Err(AddError::OutOfMemory) => {
                        dst_link.free(mem, dst_alloc);
                        return Err(ReflowManagedError::HyperlinkBytes);
                    }
                    Err(AddError::NeedsRehash) => {
                        dst_link.free(mem, dst_alloc);
                        return Err(ReflowManagedError::Rehash);
                    }
                };

                if self.set_hyperlink(dst_row, dst_cell, dst_id).is_err() {
                    self.bind_hyperlink_ctx();
                    self.hyperlink_set.release(mem, dst_id);
                    (*dst_cell).set_hyperlink(false);
                }
            }

            // Style data.
            if (*src_cell).has_styling() {
                let style = *(*src_page).styles_get((*src_cell).style_id());
                let id = match self.styles.add_with_id(mem, style, (*src_cell).style_id()) {
                    Ok(Some(i)) => i,
                    Ok(None) => (*src_cell).style_id(),
                    Err(AddError::OutOfMemory) => return Err(ReflowManagedError::Styles),
                    Err(AddError::NeedsRehash) => return Err(ReflowManagedError::Rehash),
                };
                (*dst_row).set_styled(true);
                (*dst_cell).set_style_id(id);
            }
        }
        Ok(())
    }
}

/// The kitty unicode placeholder codepoint (U+10EEEE). Always tracked even when
/// the kitty feature is off, matching upstream (the row flag bit exists either
/// way).
const KITTY_PLACEHOLDER: u32 = 0x10EEEE;

/// The ID form for [`Page::insert_hyperlink`].
pub enum HyperlinkInsertId<'a> {
    Explicit(&'a [u8]),
    Implicit(OffsetInt),
}

#[cfg(test)]
mod tests {
    use super::*;

    // Port of page.zig "Page.layout can take a maxed capacity".
    #[test]
    fn style_run_len_stops_at_the_first_other_style() {
        for len in 0..=20usize {
            let mut cells = vec![Cell::init(u32::from('a')); len];
            cells.iter_mut().for_each(|c| c.set_style_id(3));
            assert_eq!(style_run_len(&cells, 3), len);
            for at in 0..len {
                cells[at].set_style_id(0);
                assert_eq!(style_run_len(&cells, 3), at);
                cells[at].set_style_id(3);
            }
        }
    }

    #[test]
    fn layout_maxed_capacity() {
        let cap = Capacity {
            cols: CellCountInt::MAX,
            rows: CellCountInt::MAX,
            styles: u16::MAX,
            grapheme_bytes: GraphemeBytesInt::MAX,
            hyperlink_bytes: HyperlinkCountInt::MAX,
            hyperlink_cells: HyperlinkCountInt::MAX,
            string_bytes: StringBytesInt::MAX,
        };
        let l = Layout::compute(cap);
        assert!(l.total_size > 0);
        assert_eq!(l.total_size % PAGE_SIZE_MIN, 0);
    }

    // Port of page.zig "Cell is zero by default".
    #[test]
    fn cell_zero_default() {
        let c = Cell::default();
        assert!(c.is_zero());
        assert_eq!(c.cval(), 0);
    }

    #[test]
    fn row_cell_sizes() {
        assert_eq!(size_of::<Row>(), 8);
        assert_eq!(size_of::<Cell>(), 8);
        assert_eq!(size_of::<Row>() % align_of::<Cell>(), 0);
    }

    // Cell bitfield round-trips.
    #[test]
    fn cell_bitfields() {
        let mut c = Cell::init(0x41);
        assert_eq!(c.codepoint(), 0x41);
        assert_eq!(c.content_tag(), ContentTag::Codepoint);
        c.set_style_id(1234);
        assert_eq!(c.style_id(), 1234);
        c.set_wide(Wide::Wide);
        assert_eq!(c.wide(), Wide::Wide);
        assert_eq!(c.grid_width(), 2);
        c.set_hyperlink(true);
        assert!(c.hyperlink());
        c.set_protected(true);
        assert!(c.protected());
        // Codepoint and style survive the other sets.
        assert_eq!(c.codepoint(), 0x41);
        assert_eq!(c.style_id(), 1234);
    }

    // Row bitfield round-trips.
    #[test]
    fn row_bitfields() {
        let mut r = Row::new_with_cells(Offset::new(0x1234));
        assert_eq!(r.cells().get(), 0x1234);
        r.set_wrap(true);
        r.set_grapheme(true);
        r.set_dirty(true);
        r.set_semantic_prompt(SemanticPrompt::PromptContinuation);
        assert!(r.wrap());
        assert!(r.grapheme());
        assert!(r.dirty());
        assert_eq!(r.semantic_prompt(), SemanticPrompt::PromptContinuation);
        assert_eq!(r.cells().get(), 0x1234);
        assert!(r.managed_memory());
    }

    // Port of page.zig "Page init".
    #[test]
    fn page_init() {
        let page = Page::init(Capacity::new(120, 80));
        assert_eq!(page.size.cols, 120);
        assert_eq!(page.size.rows, 80);
    }

    // Port of page.zig "Page read and write cells".
    #[test]
    fn read_write_cells() {
        let page = Page::init(Capacity::new(10, 10));
        // SAFETY: coords in bounds.
        unsafe {
            for y in 0..page.size.rows as usize {
                let (_row, cell) = page.get_row_and_cell(0, y);
                *cell = Cell::init(b'A' as u32 + y as u32);
            }
            for y in 0..page.size.rows as usize {
                let (_row, cell) = page.get_row_and_cell(0, y);
                assert_eq!((*cell).codepoint(), b'A' as u32 + y as u32);
            }
        }
    }

    // Port of page.zig "Page appendGrapheme small".
    #[test]
    fn append_grapheme_small() {
        let mut page = Page::init(Capacity::new(10, 10));
        // SAFETY: coords in bounds.
        unsafe {
            let (row, cell) = page.get_row_and_cell(0, 0);
            *cell = Cell::init(0x09);
            page.append_grapheme(row, cell, 0x0A).unwrap();
            page.append_grapheme(row, cell, 0x0B).unwrap();
            let cps = &*page.lookup_grapheme(cell).unwrap();
            assert_eq!(cps, &[0x0A, 0x0B]);
            assert_eq!((*cell).codepoint(), 0x09);
            assert!((*row).grapheme());
        }
    }

    // Port of page.zig "Page appendGrapheme larger than chunk".
    #[test]
    fn append_grapheme_larger_than_chunk() {
        let mut page = Page::init(Capacity::new(10, 10));
        // SAFETY: coords in bounds.
        unsafe {
            let (row, cell) = page.get_row_and_cell(0, 0);
            *cell = Cell::init(0x09);
            for i in 0..30u32 {
                page.append_grapheme(row, cell, 0x0A + i).unwrap();
            }
            let cps = &*page.lookup_grapheme(cell).unwrap();
            assert_eq!(cps.len(), 30);
            for (i, &cp) in cps.iter().enumerate() {
                assert_eq!(cp, 0x0A + i as u32);
            }
        }
    }

    // Port of page.zig "Page clearGrapheme not all cells".
    #[test]
    fn clear_grapheme_not_all_cells() {
        let mut page = Page::init(Capacity::new(10, 10));
        // SAFETY: coords in bounds.
        unsafe {
            let (row, cell0) = page.get_row_and_cell(0, 0);
            *cell0 = Cell::init(0x09);
            page.append_grapheme(row, cell0, 0x0A).unwrap();
            let (_row, cell1) = page.get_row_and_cell(1, 0);
            *cell1 = Cell::init(0x09);
            page.append_grapheme(row, cell1, 0x0A).unwrap();

            page.clear_grapheme(cell0);
            assert!(!(*cell0).has_grapheme());
            assert!((*cell1).has_grapheme());
            assert!((*row).grapheme());
        }
    }

    // Port of page.zig capacity adjust tests (consolidated).
    #[test]
    fn capacity_adjust_cols() {
        let cap = Capacity::std();
        // Down.
        let down = cap.adjust_cols(cap.cols / 2).unwrap();
        assert!(down.rows > cap.rows);
        assert_eq!(down.cols, cap.cols / 2);
        assert_eq!(
            Layout::compute(cap).total_size,
            Layout::compute(down).total_size
        );
        // Down to 1.
        let one = cap.adjust_cols(1).unwrap();
        assert_eq!(one.cols, 1);
        assert!(one.rows > cap.rows);
        // Up.
        let up = cap.adjust_cols(cap.cols * 2).unwrap();
        assert!(up.rows < cap.rows);
        assert_eq!(up.cols, cap.cols * 2);
        assert_eq!(
            Layout::compute(cap).total_size,
            Layout::compute(up).total_size
        );
        // Too high.
        assert_eq!(cap.adjust_cols(u16::MAX), Err(OutOfMemory));
    }

    // Port of page.zig "Capacity maxCols" tests.
    #[test]
    fn capacity_max_cols() {
        let cap = Capacity::std();
        let max = cap.max_cols().unwrap();
        assert!(max > 0);
        // maxCols preserves total size.
        let adjusted = cap.adjust_cols(max).unwrap();
        assert_eq!(
            Layout::compute(cap).total_size,
            Layout::compute(adjusted).total_size
        );
        // At least one row fits.
        assert!(adjusted.rows >= 1);
    }

    // Style set integration through a live page.
    #[test]
    fn page_styles_dedup() {
        let mut page = Page::init(Capacity::new(10, 10));
        let mem = page.memory_mut();
        let s1 = Style {
            flags: style::Flags {
                bold: true,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: page base valid.
        unsafe {
            let id_a = page.styles().add(mem, s1).unwrap();
            let id_b = page.styles().add(mem, s1).unwrap();
            assert_eq!(id_a, id_b);
            assert_eq!(page.styles().ref_count(mem, id_a), 2);
        }
    }

    // Hyperlink insert + set + lookup round-trip.
    #[test]
    fn page_hyperlink_roundtrip() {
        let mut page = Page::init(Capacity::new(10, 10));
        let id = page
            .insert_hyperlink(b"https://example.com", HyperlinkInsertId::Implicit(1))
            .unwrap();
        // SAFETY: coords in bounds; id fresh.
        unsafe {
            let (row, cell) = page.get_row_and_cell(0, 0);
            *cell = Cell::init(b'x' as u32);
            page.set_hyperlink(row, cell, id).unwrap();
            assert!((*cell).hyperlink());
            assert!((*row).hyperlink());
            assert_eq!(page.lookup_hyperlink(cell), Some(id));
            assert_eq!(page.hyperlink_count(), 1);
            page.clear_hyperlink(cell);
            assert!(!(*cell).hyperlink());
            assert_eq!(page.lookup_hyperlink(cell), None);
        }
    }

    // Port of page.zig "Page cloneFrom" (basic text clone).
    #[test]
    fn clone_from_basic() {
        let src = Page::init(Capacity::new(10, 10));
        // SAFETY: coords in bounds.
        unsafe {
            for y in 0..src.size.rows as usize {
                let (_row, cell) = src.get_row_and_cell(0, y);
                *cell = Cell::init(b'A' as u32 + y as u32);
            }
        }
        let mut dst = Page::init(Capacity::new(10, 10));
        // SAFETY: src valid, ranges fit.
        unsafe {
            dst.clone_from(&src, 0, src.size.rows as usize).unwrap();
            for y in 0..dst.size.rows as usize {
                let (_row, cell) = dst.get_row_and_cell(0, y);
                assert_eq!((*cell).codepoint(), b'A' as u32 + y as u32);
            }
        }
    }

    // Port of page.zig "Page cloneFrom graphemes".
    #[test]
    fn clone_from_graphemes() {
        let mut src = Page::init(Capacity::new(10, 10));
        // SAFETY: coords in bounds.
        unsafe {
            for y in 0..src.size.rows as usize {
                let (row, cell) = src.get_row_and_cell(0, y);
                *cell = Cell::init(0x09);
                src.append_grapheme(row, cell, 0x0A + y as u32).unwrap();
            }
        }
        let mut dst = Page::init(Capacity::new(10, 10));
        // SAFETY: src valid, ranges fit.
        unsafe {
            dst.clone_from(&src, 0, src.size.rows as usize).unwrap();
            for y in 0..dst.size.rows as usize {
                let (_row, cell) = dst.get_row_and_cell(0, y);
                assert_eq!((*cell).codepoint(), 0x09);
                let cps = &*dst.lookup_grapheme(cell).unwrap();
                assert_eq!(cps, &[0x0A + y as u32]);
            }
        }
    }

    // Port of page.zig "Page cloneFrom styles".
    #[test]
    fn clone_from_styles() {
        let mut src = Page::init(Capacity::new(10, 10));
        let src_mem = src.memory_mut();
        // SAFETY: base valid, coords in bounds.
        unsafe {
            let style = Style {
                flags: style::Flags {
                    bold: true,
                    ..Default::default()
                },
                ..Default::default()
            };
            let sid = src.styles().add(src_mem, style).unwrap();
            for y in 0..src.size.rows as usize {
                let (row, cell) = src.get_row_and_cell(0, y);
                *cell = Cell::init(b'A' as u32);
                (*cell).set_style_id(sid);
                (*row).set_styled(true);
                if y > 0 {
                    src.styles().use_id(src_mem, sid);
                }
            }
        }
        let mut dst = Page::init(Capacity::new(10, 10));
        // SAFETY: src valid, ranges fit.
        unsafe {
            dst.clone_from(&src, 0, src.size.rows as usize).unwrap();
            let dst_mem = dst.memory_mut();
            for y in 0..dst.size.rows as usize {
                let (_row, cell) = dst.get_row_and_cell(0, y);
                assert!((*cell).has_styling());
                let resolved = &*dst.styles().get(dst_mem, (*cell).style_id());
                assert!(resolved.flags.bold);
            }
        }
    }

    // Port of page.zig "Page moveCells text-only".
    #[test]
    fn move_cells_text_only() {
        let mut page = Page::init(Capacity::new(10, 10));
        // SAFETY: coords in bounds.
        unsafe {
            let row = page.get_row(0);
            let (_r, c0) = page.get_row_and_cell(0, 0);
            *c0 = Cell::init(b'A' as u32);
            page.move_cells(row, 0, row, 1, 1);
            let (_r, c0b) = page.get_row_and_cell(0, 0);
            let (_r, c1) = page.get_row_and_cell(1, 0);
            assert_eq!((*c0b).codepoint(), 0);
            assert_eq!((*c1).codepoint(), b'A' as u32);
        }
    }

    // Port of page.zig "Page moveCells graphemes".
    #[test]
    fn move_cells_graphemes() {
        let mut page = Page::init(Capacity::new(10, 10));
        // SAFETY: coords in bounds.
        unsafe {
            let row = page.get_row(0);
            let (r, c0) = page.get_row_and_cell(0, 0);
            *c0 = Cell::init(0x09);
            page.append_grapheme(r, c0, 0x0A).unwrap();
            page.move_cells(row, 0, row, 1, 1);
            let (_r, c0b) = page.get_row_and_cell(0, 0);
            let (_r, c1) = page.get_row_and_cell(1, 0);
            assert!(!(*c0b).has_grapheme());
            assert!((*c1).has_grapheme());
            let cps = &*page.lookup_grapheme(c1).unwrap();
            assert_eq!(cps, &[0x0A]);
        }
    }

    // reinit zeroes and rebuilds.
    #[test]
    fn reinit_clears() {
        let mut page = Page::init(Capacity::new(5, 5));
        // SAFETY: coords in bounds.
        unsafe {
            let (_r, c) = page.get_row_and_cell(0, 0);
            *c = Cell::init(b'Z' as u32);
        }
        page.reinit();
        // SAFETY: coords in bounds.
        unsafe {
            let (_r, c) = page.get_row_and_cell(0, 0);
            assert_eq!((*c).codepoint(), 0);
        }
    }

    // Port of page.zig "Page exactRowCapacity empty rows".
    #[test]
    fn exact_row_capacity_empty() {
        let page = Page::init(Capacity::new(10, 10));
        // SAFETY: range in bounds.
        let cap = unsafe { page.exact_row_capacity(0, page.size.rows as usize) };
        assert_eq!(cap.cols, 10);
        assert_eq!(cap.rows, 10);
        assert_eq!(cap.styles, 0);
        assert_eq!(cap.grapheme_bytes, 0);
    }

    // Port of page.zig "Page exactRowCapacity styles" (a used style is counted).
    #[test]
    fn exact_row_capacity_styles() {
        let mut page = Page::init(Capacity::new(10, 10));
        let mem = page.memory_mut();
        // SAFETY: base/coords valid.
        unsafe {
            let style = Style {
                flags: style::Flags {
                    bold: true,
                    ..Default::default()
                },
                ..Default::default()
            };
            let sid = page.styles().add(mem, style).unwrap();
            let (row, cell) = page.get_row_and_cell(0, 0);
            *cell = Cell::init(b'A' as u32);
            (*cell).set_style_id(sid);
            (*row).set_styled(true);
            let cap = page.exact_row_capacity(0, 1);
            // At least one style must be reserved.
            assert!(cap.styles >= 1);
            assert_eq!(cap.rows, 1);
        }
    }

    // Port of page.zig "Page exactRowCapacity grapheme_bytes".
    #[test]
    fn exact_row_capacity_grapheme_bytes() {
        let mut page = Page::init(Capacity::new(10, 10));
        // SAFETY: coords in bounds.
        unsafe {
            let (row, cell) = page.get_row_and_cell(0, 0);
            *cell = Cell::init(0x09);
            page.append_grapheme(row, cell, 0x0A).unwrap();
            let cap = page.exact_row_capacity(0, 1);
            assert!(cap.grapheme_bytes >= GRAPHEME_CHUNK as u32);
        }
    }

    // Port of page.zig "Page cloneFrom shrink columns".
    #[test]
    fn clone_from_shrink_columns() {
        let src = Page::init(Capacity::new(10, 5));
        // SAFETY: coords in bounds.
        unsafe {
            for x in 0..src.size.cols as usize {
                let (_r, cell) = src.get_row_and_cell(x, 0);
                *cell = Cell::init(b'A' as u32 + x as u32);
            }
        }
        // Destination has fewer columns; extra source columns are truncated.
        let mut dst = Page::init(Capacity::new(5, 5));
        // SAFETY: src valid, ranges fit.
        unsafe {
            dst.clone_from(&src, 0, 5).unwrap();
            for x in 0..dst.size.cols as usize {
                let (_r, cell) = dst.get_row_and_cell(x, 0);
                assert_eq!((*cell).codepoint(), b'A' as u32 + x as u32);
            }
        }
    }

    // Port of page.zig "Page cloneRowFrom partial".
    #[test]
    fn clone_partial_row() {
        let src = Page::init(Capacity::new(10, 5));
        // SAFETY: coords in bounds.
        unsafe {
            for x in 0..src.size.cols as usize {
                let (_r, cell) = src.get_row_and_cell(x, 0);
                *cell = Cell::init(b'A' as u32 + x as u32);
            }
        }
        let mut dst = Page::init(Capacity::new(10, 5));
        // SAFETY: src valid, ranges fit.
        unsafe {
            let src_row = src.get_row(0);
            let dst_row = dst.get_row(0);
            // Copy only columns [2, 5).
            dst.clone_partial_row_from(&src, dst_row, src_row, 2, 5)
                .unwrap();
            for x in 2..5usize {
                let (_r, cell) = dst.get_row_and_cell(x, 0);
                assert_eq!((*cell).codepoint(), b'A' as u32 + x as u32);
            }
            // Columns outside the range stay blank.
            let (_r, c0) = dst.get_row_and_cell(0, 0);
            assert_eq!((*c0).codepoint(), 0);
            let (_r, c5) = dst.get_row_and_cell(5, 0);
            assert_eq!((*c5).codepoint(), 0);
        }
    }

    // Cross-page hyperlink clone (dedup path).
    #[test]
    fn clone_from_hyperlinks() {
        let mut src = Page::init(Capacity::new(10, 5));
        let id = src
            .insert_hyperlink(b"https://a.example", HyperlinkInsertId::Implicit(1))
            .unwrap();
        // SAFETY: coords in bounds; id fresh.
        unsafe {
            let (row, cell) = src.get_row_and_cell(0, 0);
            *cell = Cell::init(b'x' as u32);
            src.set_hyperlink(row, cell, id).unwrap();
        }
        let mut dst = Page::init(Capacity::new(10, 5));
        // SAFETY: src valid, ranges fit.
        unsafe {
            dst.clone_from(&src, 0, 5).unwrap();
            let (_r, cell) = dst.get_row_and_cell(0, 0);
            assert!((*cell).hyperlink());
            let dst_id = dst.lookup_hyperlink(cell).unwrap();
            let entry = &*dst.hyperlink_set_get(dst_id);
            let uri = entry.uri.slice(dst.memory());
            assert_eq!(uri, b"https://a.example");
        }
    }
    #[test]
    fn masked_cell_runs() {
        let mut cells = [Cell::init(65); 15];
        for cell in &mut cells {
            cell.set_style_id(5);
        }
        let expected = Cell::simple_check_expected(5);
        for stop in 0..=cells.len() {
            let mut run = cells;
            if stop < run.len() {
                run[stop].set_style_id(6);
            }
            for start in 0..=run.len() {
                let end = run[start..]
                    .iter()
                    .position(|c| c.cval() & Cell::SIMPLE_MASK != expected)
                    .map_or(run.len(), |offset| start + offset);
                assert_eq!(end, if stop >= start { stop } else { run.len() });
            }
        }
    }

    #[test]
    fn codepoint_mask_excludes_padding_and_style() {
        let a = Cell::init(65);
        let mut b = Cell::init(65);
        b.set_style_id(5);
        b.set_wide(Wide::Wide);
        b.set_content_raw(65 | (7 << 21));
        let c = Cell::init(67);
        let matches = |cell: &Cell| cell.cval() & Cell::CODEPOINT_BITS == a.cval();
        assert!([a, b, a, b].iter().all(matches));
        assert!([c, c, b, c].iter().any(matches));
        assert!(![c; 4].iter().any(matches));
    }

    #[test]
    fn cell_group_checks_match_scalar() {
        let mut cells = [Cell::default(); 25];
        let mut bg = Cell::default();
        bg.set_color_rgb(1, 2, 3);
        let mut spacer = Cell::default();
        spacer.set_wide(Wide::SpacerHead);
        let mut styled = Cell::default();
        styled.set_style_id(123);
        for test in [Cell::default(), styled, bg, spacer, Cell::init(65)] {
            for i in 0..cells.len() {
                cells.fill(Cell::default());
                cells[0] = bg;
                cells[i] = test;
                for start in 0..=i {
                    let slice = &cells[start..];
                    assert_eq!(
                        Cell::has_text_any(slice),
                        slice.iter().any(|c| c.has_text())
                    );
                    assert_eq!(
                        Cell::is_empty_all(slice),
                        slice.iter().all(|c| c.is_empty())
                    );
                }
            }
        }
        assert!(Cell::is_empty_all(&[]));
        assert!(!Cell::has_text_any(&[]));
    }

    #[test]
    fn capacity_adjust_clamps_rows() {
        let cap = Capacity::new(u16::MAX, 10);
        let thin = cap.adjust_cols(1).unwrap();
        assert_eq!(thin.rows, u16::MAX);
        assert!(Layout::compute(thin).total_size < Layout::compute(cap).total_size);
    }

    #[test]
    fn production_page_row_counts_match_reference() {
        // Native arm64 macOS libghostty-vt 1.1, including its non-test
        // grapheme budget and a 400 KiB page. Include a width (121) where both
        // layouts fit the same rows as well as widths where they differ.
        for (cols, rows) in [(25, 1845), (41, 1142), (58, 813), (121, 393)] {
            let cap = Capacity {
                cols,
                grapheme_bytes: 8192,
                ..Capacity::std()
            };
            assert_eq!(cap.fit_rows(409600).unwrap().rows, rows, "{cols} columns");
        }
    }

    #[test]
    fn capacity_fit_rows() {
        let original = Capacity::std();
        let size = Layout::compute(original).total_size;
        assert!(original.fit_rows(0).is_none());
        assert!(original.fit_rows(size / 1000).is_none());
        for cols in [1, 2, 8, 75, 132, 255, original.max_cols().unwrap()] {
            let cap = Capacity { cols, ..original };
            let fitted = cap.fit_rows(size).unwrap();
            assert_eq!(fitted, original.adjust_cols(cols).unwrap());
            let layout = Layout::compute(fitted);
            assert!(layout.total_size <= size);
            assert!(layout.cells_start.is_multiple_of(CELLS_ALIGN));
            if fitted.rows < u16::MAX {
                assert!(
                    Layout::compute(Capacity {
                        rows: fitted.rows + 1,
                        ..fitted
                    })
                    .total_size
                        > size
                );
            }
        }
    }

    #[test]
    fn usage_and_hyperlink_run() {
        let mut page = Page::init(Capacity::new(100, 1));
        let empty = page.usage();
        assert_eq!(empty.styles.used, 0);
        assert_eq!(empty.grapheme_bytes.used, 0);
        assert_eq!(empty.string_bytes.used, 0);
        assert_eq!(empty.hyperlink_map.used, 0);
        assert_eq!(empty.hyperlink_set.used, 0);
        let id = page
            .insert_hyperlink(b"example", HyperlinkInsertId::Implicit(0))
            .unwrap();
        let row = page.get_row(0);
        let half = page.hyperlink_capacity() / 2;
        // SAFETY: the run fits in the first row and all its links are new.
        unsafe {
            let cells = &mut (&mut *page.get_cells(row))[..half];
            for c in cells.iter_mut() {
                *c = Cell::init(65);
                c.set_hyperlink(true);
            }
            page.set_hyperlink_run(row, cells, id);
            let mem = page.memory_mut();
            page.styles().add(mem, Style::default()).unwrap();
            page.append_grapheme(row, cells.as_mut_ptr(), 0x301)
                .unwrap();
        }
        let usage = page.usage();
        assert_eq!(usage.styles.used, 1);
        assert_eq!(usage.string_bytes.used, STRING_CHUNK);
        assert_eq!(usage.grapheme_bytes.used, GRAPHEME_CHUNK);
        assert_eq!(usage.hyperlink_set.used, 1);
        assert_eq!(usage.hyperlink_map.used, half);
        assert_eq!(usage.hyperlink_map.capacity, page.hyperlink_capacity());
        assert_eq!(
            page.hyperlink_cells_free(),
            usage.hyperlink_map.capacity - half
        );
    }

    #[test]
    fn grapheme_length_limits() {
        let mut page = Page::init(Capacity::new(2, 1));
        let cps: Vec<u32> = (1..=100).collect();
        // SAFETY: both cells are in this page and have base codepoints.
        unsafe {
            let (row, first) = page.get_row_and_cell(0, 0);
            let (_, second) = page.get_row_and_cell(1, 0);
            *first = Cell::init(65);
            *second = Cell::init(66);
            for &cp in &cps {
                page.append_grapheme(row, first, cp).unwrap();
            }
            page.set_graphemes(row, second, &cps).unwrap();
            for cell in [first, second] {
                assert_eq!(&*page.lookup_grapheme(cell).unwrap(), &cps[..64]);
            }
        }
        assert_eq!(page.usage().grapheme_bytes.used, 2 * 64 * size_of::<u32>());
    }

    #[test]
    fn blank_row_integrity_and_reset() {
        let mut page = Page::init(Capacity::new(4, 1));
        // SAFETY: row and cell belong to the page. Deliberately violate
        // only the logical blank invariant before checking it.
        unsafe {
            let (row, cell) = page.get_row_and_cell(0, 0);
            let offset = (*row).cells();
            *cell = Cell::init(KITTY_PLACEHOLDER);
            (*row).set_kitty_virtual_placeholder(true);
            (*row).set_blank(true);
            assert_eq!(
                page.verify_integrity(),
                Err(IntegrityError::BlankRowHasContent)
            );
            (*row).mark_written();
            (*row).set_wrap(true);
            (*row).set_semantic_prompt(SemanticPrompt::Prompt);
            page.clear_cells(row, 0, 4);
            assert!(!(*row).kitty_virtual_placeholder());
            assert!((*row).blank());
            page.reset_row(row);
            assert!((*row).dirty() && (*row).blank());
            assert!(!(*row).wrap());
            assert_eq!((*row).cells(), offset);
            assert_eq!((*row).semantic_prompt(), SemanticPrompt::None);
            let mut bg = Cell::default();
            bg.set_color_palette(9);
            page.clear_cells_with_blank(row, 2, 3, bg);
            assert!(!(*row).blank());
            assert_eq!((*cell.add(2)).color_palette(), 9);
        }
        page.verify_integrity().unwrap();
    }

    #[test]
    fn move_cells_preserves_metadata() {
        let mut page = Page::init(Capacity::new(4, 2));
        // SAFETY: both row ranges fit and are disjoint.
        unsafe {
            let (src, cell) = page.get_row_and_cell(0, 0);
            let (dst, target) = page.get_row_and_cell(0, 1);
            page.reset_row(dst);
            (*dst).set_semantic_prompt(SemanticPrompt::Prompt);
            (*src).set_semantic_prompt(SemanticPrompt::PromptContinuation);
            let mem = page.memory_mut();
            let style = page.styles().add(mem, Style::default()).unwrap();
            *cell = Cell::init(65);
            (*cell).set_style_id(style);
            (*src).set_styled(true);
            page.move_cells(src, 0, dst, 0, 1);
            assert!(!(*dst).blank());
            assert!((*dst).styled());
            assert_eq!((*target).style_id(), style);
            assert_eq!(page.styles().ref_count(mem, style), 1);
            assert_eq!((*dst).semantic_prompt(), SemanticPrompt::Prompt);
            *cell = Cell::init(KITTY_PLACEHOLDER);
            (*src).set_kitty_virtual_placeholder(true);
            page.move_cells(src, 0, dst, 0, 4);
            assert!((*dst).kitty_virtual_placeholder());
            assert!(!(*src).kitty_virtual_placeholder());
            assert_eq!((*dst).semantic_prompt(), SemanticPrompt::PromptContinuation);
            assert_eq!((*target).codepoint(), KITTY_PLACEHOLDER);
        }
        page.verify_integrity().unwrap();
    }

    #[test]
    fn partial_clone_combines_metadata() {
        let mut src = Page::init(Capacity::new(4, 1));
        let mut dst = Page::init(Capacity::new(4, 1));
        // SAFETY: source and destination rows belong to separate live pages.
        unsafe {
            let (a, ac) = src.get_row_and_cell(0, 0);
            let (b, bc) = dst.get_row_and_cell(3, 0);
            src.reset_row(a);
            dst.reset_row(b);
            dst.clone_partial_row_from(&src, b, a, 0, 2).unwrap();
            assert!((*b).blank());
            (*b).mark_written();
            *bc = Cell::init(KITTY_PLACEHOLDER);
            (*b).set_kitty_virtual_placeholder(true);
            (*b).set_semantic_prompt(SemanticPrompt::Prompt);
            (*a).set_semantic_prompt(SemanticPrompt::PromptContinuation);
            dst.clone_partial_row_from(&src, b, a, 0, 2).unwrap();
            assert!(!(*b).blank());
            assert!((*b).kitty_virtual_placeholder());
            assert_eq!((*b).semantic_prompt(), SemanticPrompt::Prompt);
            dst.reset_row(b);
            (*a).mark_written();
            *ac = Cell::init(KITTY_PLACEHOLDER);
            (*a).set_kitty_virtual_placeholder(true);
            dst.clone_partial_row_from(&src, b, a, 0, 2).unwrap();
            assert!(!(*b).blank());
            assert!((*b).kitty_virtual_placeholder());
            assert_eq!((*b).semantic_prompt(), SemanticPrompt::PromptContinuation);
        }
        dst.verify_integrity().unwrap();
    }

    #[test]
    fn hyperlink_layout_independent_dimensions() {
        let mut cap = Capacity::new(1, 1);
        assert_eq!(Page::init(cap).hyperlink_capacity(), 128 * 80 / 100);
        cap.hyperlink_cells = 48;
        assert_eq!(Page::init(cap).hyperlink_capacity(), 64 * 80 / 100);
        cap.hyperlink_bytes = 0;
        cap.hyperlink_cells = 4000;
        let usage = Page::init(cap).usage();
        assert!(usage.hyperlink_map.capacity >= 4000);
        assert_eq!(usage.hyperlink_set.capacity, 0);
        cap.hyperlink_bytes = (512 * hyperlink_item_size()) as u16;
        cap.hyperlink_cells = 0;
        let usage = Page::init(cap).usage();
        assert_eq!(usage.hyperlink_map.capacity, 0);
        assert!(usage.hyperlink_set.capacity >= 400);
    }

    #[test]
    fn exact_row_capacity_many_linked_cells() {
        let mut page = Page::init(Capacity::new(50, 1));
        let id = page
            .insert_hyperlink(b"link", HyperlinkInsertId::Implicit(1))
            .unwrap();
        // SAFETY: the map has room for all 50 cells of the one row.
        unsafe {
            let row = page.get_row(0);
            let cells = &mut *page.get_cells(row);
            for cell in cells.iter_mut() {
                cell.set_hyperlink(true);
            }
            page.set_hyperlink_run(row, cells, id);
            let cap = page.exact_row_capacity(0, 1);
            assert_eq!(cap.hyperlink_cells, 50);
            assert_eq!(
                cap.hyperlink_bytes as usize,
                Page::hyperlink_bytes_for_count(1)
            );
            let mut dst = Page::init(cap);
            dst.clone_row_from(&page, dst.get_row(0), row).unwrap();
            assert_eq!(dst.hyperlink_count(), 50);
            dst.verify_integrity().unwrap();
        }
    }

    #[test]
    fn exact_row_capacity_max_width_styles() {
        let mut cap = Capacity::new(u16::MAX, 1);
        cap.styles = u16::MAX;
        let mut page = Page::init(cap);
        // SAFETY: first 1000 columns are in bounds and each style is live.
        unsafe {
            let mem = page.memory_mut();
            let row = page.get_row(0);
            (*row).set_styled(true);
            for (i, cell) in (&mut *page.get_cells(row))
                .iter_mut()
                .take(1000)
                .enumerate()
            {
                let style = Style {
                    fg_color: style::Color::Rgb(crate::color::Rgb::new(i as u8, (i >> 8) as u8, 0)),
                    ..Style::default()
                };
                cell.set_style_id(page.styles().add(mem, style).unwrap());
            }
            let exact = page.exact_row_capacity(0, 1);
            assert_eq!(exact.styles as usize, StyleSet::capacity_for_count(1000));
        }
    }

    #[test]
    fn insert_hyperlink_reclaims_dead_ids() {
        let mut cap = Capacity::new(20, 1);
        cap.hyperlink_bytes = (16 * hyperlink_item_size()) as u16;
        let mut page = Page::init(cap);
        let n = page.usage().hyperlink_set.capacity - 1;
        let mut ids = Vec::new();
        // SAFETY: each insertion supplies one reference for a distinct cell.
        unsafe {
            for i in 0..n {
                let id = page
                    .insert_hyperlink(&[b'a', i as u8], HyperlinkInsertId::Explicit(&[i as u8]))
                    .unwrap();
                let (row, cell) = page.get_row_and_cell(i, 0);
                page.set_hyperlink(row, cell, id).unwrap();
                ids.push(id);
            }
            for i in (0..n).step_by(2) {
                page.clear_hyperlink(page.get_row_and_cell(i, 0).1);
            }
            let used = page.usage().string_bytes.used;
            for i in (0..8).step_by(2) {
                let id = page
                    .insert_hyperlink(&[b'b', i as u8], HyperlinkInsertId::Explicit(&[i as u8]))
                    .unwrap();
                let (row, cell) = page.get_row_and_cell(i, 0);
                page.set_hyperlink(row, cell, id).unwrap();
                assert!(page.usage().string_bytes.used <= used);
            }
            for i in (1..n).step_by(2) {
                assert_eq!(
                    page.lookup_hyperlink(page.get_row_and_cell(i, 0).1),
                    Some(ids[i])
                );
                assert_eq!(
                    (*page.hyperlink_set_get(ids[i])).uri.slice(page.memory()),
                    &[b'a', i as u8]
                );
            }
        }
        page.verify_integrity().unwrap();
    }

    #[test]
    fn lossy_clone_preserves_every_item_that_fits() {
        let mut cap = Capacity::new(20, 1);
        cap.styles = 64;
        cap.hyperlink_bytes = (64 * hyperlink_item_size()) as u16;
        cap.string_bytes = 8192;
        let mut src = Page::init(cap);
        // SAFETY: each cell receives a fresh reference to every item.
        unsafe {
            let mem = src.memory_mut();
            for x in 0..20 {
                let (row, cell) = src.get_row_and_cell(x, 0);
                *cell = Cell::init(65 + x as u32);
                let style = Style {
                    fg_color: style::Color::Palette(x as u8),
                    ..Style::default()
                };
                (*cell).set_style_id(src.styles().add(mem, style).unwrap());
                (*row).set_styled(true);
                let id = src
                    .insert_hyperlink(&[x as u8; 200], HyperlinkInsertId::Implicit(x as u32))
                    .unwrap();
                src.set_hyperlink(row, cell, id).unwrap();
                src.append_grapheme(row, cell, 0x301).unwrap();
            }
        }
        src.verify_integrity().unwrap();

        use CloneFromError::*;
        for (small, expected) in [
            (Capacity { styles: 8, ..cap }, StyleSetOutOfMemory),
            (
                Capacity {
                    hyperlink_bytes: (16 * hyperlink_item_size()) as u16,
                    ..cap
                },
                HyperlinkSetOutOfMemory,
            ),
            (
                Capacity {
                    hyperlink_cells: 8,
                    ..cap
                },
                HyperlinkMapOutOfMemory,
            ),
            (
                Capacity {
                    string_bytes: 1024,
                    ..cap
                },
                StringAllocOutOfMemory,
            ),
            (
                Capacity {
                    grapheme_bytes: 128,
                    ..cap
                },
                GraphemeMapOutOfMemory,
            ),
        ] {
            let mut strict = Page::init(small);
            let mut dst = Page::init(small);
            // SAFETY: pages have matching widths, distinct backing and one row.
            unsafe {
                assert_eq!(
                    strict.clone_row_from(&src, strict.get_row(0), src.get_row(0)),
                    Err(expected)
                );
                let usage = strict.usage();
                assert_eq!(
                    usage.string_bytes.used,
                    usage.hyperlink_set.used * StringAlloc::bytes_required::<u8>(200)
                );
                dst.clone_partial_row_from_lossy(&src, dst.get_row(0), src.get_row(0), 0, 20);
                let mut missing = 0;
                for x in 0..20 {
                    let cell = *dst.get_row_and_cell(x, 0).1;
                    assert_eq!(cell.codepoint(), 65 + x as u32);
                    if !cell.has_styling() {
                        assert_eq!(expected, StyleSetOutOfMemory);
                        missing += 1;
                    }
                    if !cell.has_grapheme() {
                        assert_eq!(expected, GraphemeMapOutOfMemory);
                        missing += 1;
                    }
                    if !cell.hyperlink() {
                        assert!(matches!(
                            expected,
                            HyperlinkMapOutOfMemory
                                | HyperlinkSetOutOfMemory
                                | StringAllocOutOfMemory
                        ));
                        missing += 1;
                    }
                }
                assert!((1..20).contains(&missing));
            }
            dst.verify_integrity().unwrap();
        }
    }
}
