//! SCREEN payloads, based on Ghostty vt-1.1.0's terminal/snapshot/screen.zig.
//! The cursor pen and hyperlink are values, independent of page-local table IDs.

use super::grid::{Row, decode_link, decode_style};
use super::grid::{encode_link, encode_style};
use super::{Error, Result};
use crate::charsets::{Charset, CharsetArray, CharsetState, Slots};
use crate::page::SemanticPrompt;
use crate::page::{SemanticContent, hyperlink::LinkKey, style::Style};
use crate::pagelist::Direction;
use crate::point::Point;
use crate::screen::cursor::CursorStyle;
use crate::screen::hyperlink::HyperlinkId;
use crate::screen::semantic::{Click, ClickEvents, SemanticClick};
use crate::screen::{ProtectedMode, Screen};
use crate::screen::{
    cursor,
    kitty_key::{FlagStack, Flags},
};

/// DECSC state. The origin bit belongs to the saved cursor, not the active pen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedCursor {
    pub x: u16,
    pub y: u16,
    pub pen: Style,
    pub protected: bool,
    pub pending_wrap: bool,
    pub origin: bool,
    pub charset: CharsetState,
}

/// The fixed screen state and the two optional cursor values following it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScreenHeader {
    pub key: u16,
    /// Number of PAGE records needed to cover the active area.
    pub page_count: u16,
    /// Logical history, including any overlap with the active area's first page.
    pub history_rows: u64,
    pub cursor_x: u16,
    pub cursor_y: u16,
    pub cursor_style: CursorStyle,
    pub pending_wrap: bool,
    pub protected: bool,
    pub semantic_content: SemanticContent,
    pub semantic_content_clear_eol: bool,
    pub cursor_pen: Style,
    pub hyperlink_implicit_id: u32,
    pub charset: CharsetState,
    pub protected_mode: ProtectedMode,
    pub kitty_keyboard_index: u8,
    pub kitty_keyboard_flags: [u8; 8],
    pub semantic_click: SemanticClick,
    pub saved_cursor: Option<SavedCursor>,
    pub cursor_hyperlink: Option<LinkKey>,
}

fn take<const N: usize>(bytes: &mut &[u8]) -> Result<[u8; N]> {
    let (head, tail) = bytes.split_first_chunk().ok_or(Error::Truncated)?;
    *bytes = tail;
    Ok(*head)
}

fn decode_charset(bits: u16) -> CharsetState {
    let sets = [
        Charset::Utf8,
        Charset::Ascii,
        Charset::British,
        Charset::DecSpecial,
    ];
    let slots = [Slots::G0, Slots::G1, Slots::G2, Slots::G3];
    let index = |shift: u32| usize::from((bits >> shift) & 3);
    CharsetState {
        charsets: CharsetArray {
            g0: sets[index(0)],
            g1: sets[index(2)],
            g2: sets[index(4)],
            g3: sets[index(6)],
        },
        gl: slots[index(8)],
        gr: slots[index(10)],
        // A one-based slot number. Zero and unknown shifts both mean no shift.
        single_shift: match (bits >> 12) & 7 {
            n @ 1..=4 => Some(slots[usize::from(n - 1)]),
            _ => None,
        },
    }
}

fn encode_charset(state: CharsetState) -> [u8; 2] {
    let sets = state.charsets;
    let shift = state.single_shift.map_or(0, |slot| slot as u16 + 1);
    (sets.g0 as u16
        | (sets.g1 as u16) << 2
        | (sets.g2 as u16) << 4
        | (sets.g3 as u16) << 6
        | (state.gl as u16) << 8
        | (state.gr as u16) << 10
        | shift << 12)
        .to_le_bytes()
}

fn decode_click(bytes: [u8; 2]) -> SemanticClick {
    match bytes {
        [1, 0] => SemanticClick::ClickEvents(ClickEvents::Absolute),
        [1, 1] => SemanticClick::ClickEvents(ClickEvents::Relative),
        [2, 0] => SemanticClick::Cl(Click::Line),
        [2, 1] => SemanticClick::Cl(Click::Multiple),
        [2, 2] => SemanticClick::Cl(Click::ConservativeVertical),
        [2, 3] => SemanticClick::Cl(Click::SmartVertical),
        _ => SemanticClick::None,
    }
}

impl ScreenHeader {
    pub(super) fn capture(s: &Screen, key: u16) -> Self {
        let mut pages = s
            .pages
            .page_iterator(Direction::RightDown, Point::active(0, 0), None);
        let mut page_count = 0;
        // SAFETY: s keeps the list alive and immutable. Each chunk covers at
        // least one active row, so the count cannot exceed the u16 row count.
        while unsafe { pages.next() }.is_some() {
            page_count += 1;
        }
        let c = &s.cursor;
        let (kitty_keyboard_index, kitty_keyboard_flags) = s.kitty_keyboard.snapshot();
        Self {
            key,
            page_count,
            history_rows: (s.pages.total_rows() - usize::from(s.pages.rows())) as u64,
            cursor_x: c.x,
            cursor_y: c.y,
            cursor_style: c.cursor_style,
            pending_wrap: c.pending_wrap,
            protected: c.protected,
            semantic_content: c.semantic_content,
            semantic_content_clear_eol: c.semantic_content_clear_eol,
            cursor_pen: c.style,
            hyperlink_implicit_id: c.hyperlink_implicit_id,
            charset: s.charset,
            protected_mode: s.protected_mode,
            kitty_keyboard_index,
            kitty_keyboard_flags,
            semantic_click: s.semantic_prompt.click,
            saved_cursor: s.saved_cursor.as_ref().map(|v| SavedCursor {
                x: v.x,
                y: v.y,
                pen: v.style,
                protected: v.protected,
                pending_wrap: v.pending_wrap,
                origin: v.origin,
                charset: v.charset,
            }),
            cursor_hyperlink: c.hyperlink.as_ref().map(|link| match &link.id {
                HyperlinkId::Explicit(id) => LinkKey::Explicit(id.clone(), link.uri.clone()),
                HyperlinkId::Implicit(id) => LinkKey::Implicit(*id, link.uri.clone()),
            }),
        }
    }

    pub(super) fn decode(mut payload: &[u8], cols: u16, rows: u16) -> Result<Self> {
        let key = u16::from_le_bytes(take(&mut payload)?);
        let page_count = u16::from_le_bytes(take(&mut payload)?);
        if key > 1 || page_count == 0 || cols == 0 || rows == 0 {
            return Err(Error::Invalid("screen key, page count or dimensions"));
        }
        let history_rows = u64::from_le_bytes(take(&mut payload)?);
        // The cursor row's physical width is only known after its PAGE
        // record has been read. The outer decoder clamps x then.
        let cursor_x = u16::from_le_bytes(take(&mut payload)?);
        let cursor_y = u16::from_le_bytes(take(&mut payload)?).min(rows - 1);
        let [shape, flags] = take(&mut payload)?;
        let cursor_style = match shape {
            0 => CursorStyle::Bar,
            2 => CursorStyle::Underline,
            3 => CursorStyle::BlockHollow,
            _ => CursorStyle::Block,
        };
        let semantic_content = match (flags >> 2) & 3 {
            1 => SemanticContent::Input,
            2 => SemanticContent::Prompt,
            _ => SemanticContent::Output,
        };
        let cursor_pen = decode_style(&mut payload)?.unwrap_or_default();
        let hyperlink_implicit_id = u32::from_le_bytes(take(&mut payload)?);
        let charset = decode_charset(u16::from_le_bytes(take(&mut payload)?));
        let [mode, index] = take(&mut payload)?;
        let protected_mode = match mode {
            1 => ProtectedMode::Iso,
            2 => ProtectedMode::Dec,
            _ => ProtectedMode::Off,
        };
        let kitty_keyboard_flags = take::<8>(&mut payload)?.map(|f| f & 0x1f);
        let semantic_click = decode_click(take(&mut payload)?);
        let saved_cursor = if take::<1>(&mut payload)? == [0] {
            None
        } else {
            let x = u16::from_le_bytes(take(&mut payload)?).min(cols - 1);
            let y = u16::from_le_bytes(take(&mut payload)?).min(rows - 1);
            let pen = decode_style(&mut payload)?.unwrap_or_default();
            let [saved] = take(&mut payload)?;
            Some(SavedCursor {
                x,
                y,
                pen,
                protected: saved & 1 != 0,
                pending_wrap: saved & 2 != 0,
                origin: saved & 4 != 0,
                charset: decode_charset(u16::from_le_bytes(take(&mut payload)?)),
            })
        };
        // The tag is mandatory. A malformed link after it can be discarded
        // safely because the enclosing record already bounds the last field.
        if payload.is_empty() {
            return Err(Error::Truncated);
        }
        let cursor_hyperlink = match decode_link(&mut payload) {
            Ok(link) if payload.is_empty() => link,
            Ok(_) => return Err(Error::Invalid("trailing screen payload")),
            Err(_) => None,
        };
        Ok(Self {
            key,
            page_count,
            history_rows,
            cursor_x,
            cursor_y,
            cursor_style,
            pending_wrap: flags & 1 != 0,
            protected: flags & 2 != 0,
            semantic_content,
            semantic_content_clear_eol: flags & 16 != 0,
            cursor_pen,
            hyperlink_implicit_id,
            charset,
            protected_mode,
            kitty_keyboard_index: if index < 8 { index } else { 0 },
            kitty_keyboard_flags,
            semantic_click,
            saved_cursor,
            cursor_hyperlink,
        })
    }

    fn validate(&self) -> Result<()> {
        if self.key > 1 || self.page_count == 0 {
            return Err(Error::Invalid("screen key or page count"));
        }
        // Public state can be edited between decode and restore. The page
        // allocator requires non-empty hyperlink strings.
        let invalid_link = match &self.cursor_hyperlink {
            Some(LinkKey::Explicit(id, uri)) => id.is_empty() || uri.is_empty(),
            Some(LinkKey::Implicit(_, uri)) => uri.is_empty(),
            None => false,
        };
        if invalid_link {
            return Err(Error::Invalid("empty cursor hyperlink"));
        }
        if self.kitty_keyboard_index >= 8 || self.kitty_keyboard_flags.iter().any(|&f| f > 31) {
            return Err(Error::Invalid("Kitty keyboard stack"));
        }
        Ok(())
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut out = Vec::with_capacity(54 + 23 * usize::from(self.saved_cursor.is_some()));
        out.extend(self.key.to_le_bytes());
        out.extend(self.page_count.to_le_bytes());
        out.extend(self.history_rows.to_le_bytes());
        out.extend(self.cursor_x.to_le_bytes());
        out.extend(self.cursor_y.to_le_bytes());
        out.push(self.cursor_style as u8);
        out.push(
            self.pending_wrap as u8
                | (self.protected as u8) << 1
                | (self.semantic_content as u8) << 2
                | (self.semantic_content_clear_eol as u8) << 4,
        );
        encode_style(&mut out, self.cursor_pen);
        out.extend(self.hyperlink_implicit_id.to_le_bytes());
        out.extend(encode_charset(self.charset));
        out.push(self.protected_mode as u8);
        out.push(self.kitty_keyboard_index);
        out.extend(self.kitty_keyboard_flags);
        out.extend(match self.semantic_click {
            SemanticClick::None => [0, 0],
            SemanticClick::ClickEvents(v) => [1, v as u8],
            SemanticClick::Cl(v) => [2, v as u8],
        });
        out.push(self.saved_cursor.is_some() as u8);
        if let Some(saved) = &self.saved_cursor {
            out.extend(saved.x.to_le_bytes());
            out.extend(saved.y.to_le_bytes());
            encode_style(&mut out, saved.pen);
            out.push(
                saved.protected as u8 | (saved.pending_wrap as u8) << 1 | (saved.origin as u8) << 2,
            );
            out.extend(encode_charset(saved.charset));
        }
        encode_link(&mut out, self.cursor_hyperlink.as_ref())?;
        Ok(out)
    }
}
impl ScreenHeader {
    pub(super) fn restore(&self, s: &mut Screen, rows: &[Row]) -> Result<()> {
        self.validate()?;
        let max_x = s.pages.cols() - 1;
        let max_y = s.pages.rows() - 1;
        // Current coordinates refer to the physical page, which may be
        // narrower after a lazy reflow. DECSC uses terminal dimensions.
        let y = self.cursor_y.min(max_y);
        let active = rows.len().saturating_sub(usize::from(s.pages.rows()));
        let page_max_x = rows
            .get(active + usize::from(y))
            .map_or(max_x, |row| row.cols.saturating_sub(1).min(max_x));
        s.end_hyperlink();
        s.cursor_absolute(self.cursor_x.min(page_max_x), y);
        s.cursor.cursor_style = self.cursor_style;
        // Pending wrap can occur at any column after a margin change.
        s.cursor.pending_wrap = self.pending_wrap;
        s.cursor.protected = self.protected;
        s.cursor.semantic_content = self.semantic_content;
        s.cursor.semantic_content_clear_eol = self.semantic_content_clear_eol;
        s.cursor.style = self.cursor_pen;
        s.manual_style_update()
            .map_err(|_| Error::Invalid("cursor pen"))?;
        if let Some(link) = &self.cursor_hyperlink {
            match link {
                LinkKey::Explicit(id, uri) => s.start_hyperlink(uri, Some(id)),
                LinkKey::Implicit(id, uri) => {
                    s.cursor.hyperlink_implicit_id = *id;
                    s.start_hyperlink(uri, None)
                }
            }
            .map_err(|_| Error::Invalid("cursor hyperlink"))?;
        }
        s.cursor.hyperlink_implicit_id = self.hyperlink_implicit_id;
        s.charset = self.charset;
        s.protected_mode = self.protected_mode;
        s.saved_cursor = self.saved_cursor.as_ref().map(|v| cursor::SavedCursor {
            x: v.x.min(max_x),
            y: v.y.min(max_y),
            style: v.pen,
            protected: v.protected,
            pending_wrap: v.pending_wrap,
            origin: v.origin,
            charset: v.charset,
        });
        // Populate all eight slots, including ones below the current index.
        // The fixed-size stack wraps, so finish at exactly the encoded index.
        let mut stack = FlagStack::default();
        let flags = self.kitty_keyboard_flags.map(Flags::from_int);
        for &entry in &flags[1..] {
            stack.push(entry);
        }
        for &entry in &flags[..=usize::from(self.kitty_keyboard_index)] {
            stack.push(entry);
        }
        s.kitty_keyboard = stack;
        s.semantic_prompt.click = self.semantic_click;
        let retained = rows.len().saturating_sub(s.pages.total_rows());
        s.semantic_prompt.seen = self.semantic_content != SemanticContent::Output
            || rows[retained..].iter().any(|row| {
                row.semantic_prompt != SemanticPrompt::None
                    || row
                        .cells
                        .iter()
                        .any(|cell| cell.semantic_content == SemanticContent::Prompt)
            });
        Ok(())
    }
}
#[cfg(test)]
mod tests;
