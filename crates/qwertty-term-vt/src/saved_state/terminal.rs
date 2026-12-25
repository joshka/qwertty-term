//! TERMINAL payload, version 1. See upstream `snapshot/terminal.zig` at 58deb5fb9.
//! The fixed header is followed by packed tab stops, the original palette,
//! sparse overrides and two length-prefixed byte strings.

use crate::color::{DynamicPalette, DynamicRgb, Rgb};
use crate::modes::{Mode, mode_from_int};
use crate::osc::Redraw;
use crate::screen::cursor::CursorStyle;
use crate::terminal::{Colors, Options};
use crate::terminal::{
    MouseEvent, MouseFormat, MouseShape, MouseShiftCapture, ScreenKey, ScrollingRegion,
    StatusDisplay, Terminal,
};

use super::{Error, Result};

const HEADER_LEN: usize = 103;

// Version 1 fixes these bit positions independently of the engine's enum
// order. The first four mode numbers are ANSI, the rest DEC private.
const MODE_NUMBERS: [u16; 44] = [
    2, 4, 12, 20, 1, 3, 4, 5, 6, 7, 8, 9, 12, 25, 40, 45, 47, 66, 67, 69, 1000, 1002, 1003, 1004,
    1005, 1006, 1007, 1015, 1016, 1035, 1036, 1039, 1045, 1047, 1048, 1049, 2004, 2026, 2027, 2031,
    2033, 2048, 5522, 9001,
];
const MODE_MASK: u64 = (1 << MODE_NUMBERS.len()) - 1;

fn modes() -> impl Iterator<Item = (u64, Mode)> {
    MODE_NUMBERS
        .into_iter()
        .enumerate()
        .filter_map(|(i, number)| mode_from_int(number, i < 4).map(|mode| (1 << i, mode)))
}

/// Owned terminal-wide state. Mode words use the fixed v1 bit positions.
/// Screen indices are 0 for primary and 1 for alternate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Header {
    pub cols: u16,
    pub rows: u16,
    pub width_px: u32,
    pub height_px: u32,
    pub scrolling_region: ScrollingRegion,
    pub status_display: StatusDisplay,
    pub active: u16,
    pub screen_count: u16,
    pub previous_codepoint: Option<u32>,
    pub cursor_is_default: bool,
    pub cursor_default_style: CursorStyle,
    pub cursor_default_blink: Option<bool>,
    pub shell_redraw: Redraw,
    pub modify_other_keys_2: bool,
    pub mouse_event: MouseEvent,
    pub mouse_format: MouseFormat,
    pub mouse_shift_capture: MouseShiftCapture,
    pub mouse_shape: MouseShape,
    pub password_input: bool,
    pub current_modes: u64,
    pub saved_modes: u64,
    pub default_modes: u64,
    pub background: DynamicRgb,
    pub foreground: DynamicRgb,
    pub cursor_color: DynamicRgb,
    pub max_scrollback_bytes: Option<u64>,
    pub max_scrollback_rows: Option<u64>,
    pub tabstops: Vec<bool>,
    pub palette: DynamicPalette,
    pub pwd: Vec<u8>,
    pub title: Vec<u8>,
}

impl Header {
    pub(super) fn capture(t: &Terminal) -> Self {
        let primary = t.screens.get(ScreenKey::Primary).unwrap();
        // Some engine versions represent disabled scrollback with an
        // unbounded page list and a separate screen-level switch.
        let limit = if primary.no_scrollback {
            0
        } else {
            primary.pages.explicit_max_size()
        };
        let lines = primary.pages.explicit_max_lines();
        // Restore on a copy to read saved modes without touching the terminal.
        let mut saved = t.modes;
        let mut current_modes = 0;
        let mut saved_modes = 0;
        let mut default_modes = 0;
        for (bit, mode) in modes() {
            if t.modes.get(mode) {
                current_modes |= bit;
            }
            if saved.restore(mode) {
                saved_modes |= bit;
            }
            if t.modes.default_value(mode) {
                default_modes |= bit;
            }
        }
        Self {
            cols: t.cols,
            rows: t.rows,
            width_px: t.width_px,
            height_px: t.height_px,
            scrolling_region: t.scrolling_region,
            status_display: t.status_display,
            active: u16::from(t.screens.active_key() == ScreenKey::Alternate),
            screen_count: 1 + u16::from(t.screens.get(ScreenKey::Alternate).is_some()),
            previous_codepoint: t.previous_char,
            cursor_is_default: t.cursor.is_default,
            cursor_default_style: t.cursor.default_style,
            cursor_default_blink: t.cursor.default_blink,
            shell_redraw: t.flags.shell_redraws_prompt,
            modify_other_keys_2: t.flags.modify_other_keys_2,
            mouse_event: t.flags.mouse_event,
            mouse_format: t.flags.mouse_format,
            mouse_shift_capture: t.flags.mouse_shift_capture,
            mouse_shape: t.mouse_shape,
            password_input: t.flags.password_input,
            current_modes,
            saved_modes,
            default_modes,
            background: t.colors.background,
            foreground: t.colors.foreground,
            cursor_color: t.colors.cursor,
            max_scrollback_bytes: (limit != usize::MAX).then_some(limit as u64),
            max_scrollback_rows: (lines != usize::MAX).then_some(lines as u64),
            tabstops: (0..usize::from(t.cols))
                .map(|i| t.tabstops.get(i))
                .collect(),
            palette: t.colors.palette.clone(),
            pwd: t.pwd.clone(),
            title: t.title.clone(),
        }
    }

    pub(super) fn decode(payload: &[u8]) -> Result<Self> {
        let mut input = Input(payload);
        let cols = input.u16()?;
        let rows = input.u16()?;
        if cols == 0 || rows == 0 {
            return Err(Error::Invalid("terminal dimensions"));
        }
        let width_px = input.u32()?;
        let height_px = input.u32()?;
        let (top, bottom) = input.region(rows)?;
        let (left, right) = input.region(cols)?;
        let status_display = input.enum_value(
            &[StatusDisplay::Main, StatusDisplay::StatusLine],
            StatusDisplay::Main,
        )?;
        let active = input.u16()?;
        let screen_count = input.u16()?;
        if !(1..=2).contains(&screen_count) {
            return Err(Error::Invalid("screen count"));
        }
        let active = if active < screen_count { active } else { 0 };
        let previous_codepoint = char::from_u32(input.u32()?).map(u32::from);
        let cursor_is_default = input.byte()? != 0;
        let cursor_default_style = input.enum_value(
            &[
                CursorStyle::Bar,
                CursorStyle::Block,
                CursorStyle::Underline,
                CursorStyle::BlockHollow,
            ],
            CursorStyle::Block,
        )?;
        let cursor_default_blink = input.enum_value(&[None, Some(false), Some(true)], None)?;
        let shell_redraw =
            input.enum_value(&[Redraw::True, Redraw::False, Redraw::Last], Redraw::True)?;
        let modify_other_keys_2 = input.byte()? == 1;
        let mouse_event = input.enum_value(
            &[
                MouseEvent::None,
                MouseEvent::X10,
                MouseEvent::Normal,
                MouseEvent::Button,
                MouseEvent::Any,
            ],
            MouseEvent::None,
        )?;
        let mouse_format = input.enum_value(
            &[
                MouseFormat::X10,
                MouseFormat::Utf8,
                MouseFormat::Sgr,
                MouseFormat::Urxvt,
                MouseFormat::SgrPixels,
            ],
            MouseFormat::X10,
        )?;
        let mouse_shift_capture = input.enum_value(
            &[
                MouseShiftCapture::Null,
                MouseShiftCapture::False,
                MouseShiftCapture::True,
            ],
            MouseShiftCapture::Null,
        )?;
        use MouseShape as S;
        let mouse_shape = input.enum_value(
            &[
                S::Default,
                S::ContextMenu,
                S::Help,
                S::Pointer,
                S::Progress,
                S::Wait,
                S::Cell,
                S::Crosshair,
                S::Text,
                S::VerticalText,
                S::Alias,
                S::Copy,
                S::Move,
                S::NoDrop,
                S::NotAllowed,
                S::Grab,
                S::Grabbing,
                S::AllScroll,
                S::ColResize,
                S::RowResize,
                S::NResize,
                S::EResize,
                S::SResize,
                S::WResize,
                S::NeResize,
                S::NwResize,
                S::SeResize,
                S::SwResize,
                S::EwResize,
                S::NsResize,
                S::NeswResize,
                S::NwseResize,
                S::ZoomIn,
                S::ZoomOut,
            ],
            S::Text,
        )?;
        let password_input = input.byte()? == 1;
        let current_modes = input.u64()? & MODE_MASK;
        let saved_modes = input.u64()? & MODE_MASK;
        let default_modes = input.u64()? & MODE_MASK;
        let background = input.dynamic()?;
        let foreground = input.dynamic()?;
        let cursor_color = input.dynamic()?;
        let max_scrollback_bytes = input.limit()?;
        let max_scrollback_rows = input.limit()?;
        debug_assert_eq!(payload.len() - input.0.len(), HEADER_LEN);

        let packed = input.take(usize::from(cols).div_ceil(8))?;
        let tabstops = (0..usize::from(cols)).map(|i| is_set(packed, i)).collect();
        let mut original = [Rgb::new(0, 0, 0); 256];
        for rgb in &mut original {
            *rgb = input.rgb()?;
        }
        let mask = input.take(32)?;
        let mut palette = DynamicPalette::new(original);
        for i in 0..=u8::MAX {
            if is_set(mask, usize::from(i)) {
                palette.set(i, input.rgb()?);
            }
        }
        let pwd = input.string()?;
        let title = input.string()?;
        if !input.0.is_empty() {
            return Err(Error::Invalid("trailing terminal data"));
        }
        Ok(Self {
            cols,
            rows,
            width_px,
            height_px,
            scrolling_region: ScrollingRegion {
                top,
                bottom,
                left,
                right,
            },
            status_display,
            active,
            screen_count,
            previous_codepoint,
            cursor_is_default,
            cursor_default_style,
            cursor_default_blink,
            shell_redraw,
            modify_other_keys_2,
            mouse_event,
            mouse_format,
            mouse_shift_capture,
            mouse_shape,
            password_input,
            current_modes,
            saved_modes,
            default_modes,
            background,
            foreground,
            cursor_color,
            max_scrollback_bytes,
            max_scrollback_rows,
            tabstops,
            palette,
            pwd,
            title,
        })
    }

    fn validate(&self) -> Result<()> {
        let r = self.scrolling_region;
        if r.top > r.bottom || r.bottom >= self.rows || r.left > r.right || r.right >= self.cols {
            return Err(Error::Invalid("terminal dimensions or margins"));
        }
        if !(1..=2).contains(&self.screen_count) || self.active >= self.screen_count {
            return Err(Error::Invalid("terminal screen routing"));
        }
        if self
            .previous_codepoint
            .is_some_and(|cp| char::from_u32(cp).is_none())
        {
            return Err(Error::Invalid("previous codepoint"));
        }
        if (self.current_modes | self.saved_modes | self.default_modes) & !MODE_MASK != 0 {
            return Err(Error::Invalid("reserved mode bits"));
        }
        if self.max_scrollback_bytes == Some(u64::MAX) || self.max_scrollback_rows == Some(u64::MAX)
        {
            return Err(Error::Invalid("scrollback limit"));
        }
        if self.tabstops.len() != usize::from(self.cols) {
            return Err(Error::Invalid("tab stops"));
        }
        for i in 0..256 {
            if !self.palette.mask.is_set(i) && self.palette.current[i] != self.palette.original[i] {
                return Err(Error::Invalid("palette override mask"));
            }
        }
        Ok(())
    }

    pub(super) fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut out = Vec::new();
        out.extend(self.cols.to_le_bytes());
        out.extend(self.rows.to_le_bytes());
        out.extend(self.width_px.to_le_bytes());
        out.extend(self.height_px.to_le_bytes());
        let r = self.scrolling_region;
        for v in [r.top, r.bottom, r.left, r.right] {
            out.extend(v.to_le_bytes());
        }
        out.push(self.status_display as u8);
        out.extend(self.active.to_le_bytes());
        out.extend(self.screen_count.to_le_bytes());
        out.extend(self.previous_codepoint.unwrap_or(u32::MAX).to_le_bytes());
        out.extend([
            self.cursor_is_default as u8,
            self.cursor_default_style as u8,
            self.cursor_default_blink.map_or(0, |b| 1 + u8::from(b)),
            self.shell_redraw as u8,
            self.modify_other_keys_2 as u8,
            self.mouse_event as u8,
            self.mouse_format as u8,
            self.mouse_shift_capture as u8,
            self.mouse_shape as u8,
            self.password_input as u8,
        ]);
        for modes in [self.current_modes, self.saved_modes, self.default_modes] {
            out.extend(modes.to_le_bytes());
        }
        for color in [self.background, self.foreground, self.cursor_color] {
            for slot in [color.default, color.override_] {
                out.push(u8::from(slot.is_some()));
                put_rgb(&mut out, slot.unwrap_or(Rgb::new(0, 0, 0)));
            }
        }
        for limit in [self.max_scrollback_bytes, self.max_scrollback_rows] {
            out.extend(limit.unwrap_or(u64::MAX).to_le_bytes());
        }
        debug_assert_eq!(out.len(), HEADER_LEN);
        put_bits(&mut out, self.tabstops.len(), |i| self.tabstops[i]);
        for &rgb in self.palette.original.iter() {
            put_rgb(&mut out, rgb);
        }
        put_bits(&mut out, 256, |i| self.palette.mask.is_set(i));
        for i in self.palette.mask.iter_set() {
            put_rgb(&mut out, self.palette.current[i]);
        }
        for bytes in [&self.pwd, &self.title] {
            let len =
                u32::try_from(bytes.len()).map_err(|_| Error::Invalid("terminal string length"))?;
            out.extend(len.to_le_bytes());
            out.extend_from_slice(bytes);
        }
        Ok(out)
    }
}

fn put_rgb(out: &mut Vec<u8>, rgb: Rgb) {
    out.extend([rgb.r, rgb.g, rgb.b]);
}

fn put_bits(out: &mut Vec<u8>, count: usize, bit: impl Fn(usize) -> bool) {
    for start in (0..count).step_by(8) {
        let mut byte = 0;
        for i in start..(start + 8).min(count) {
            byte |= u8::from(bit(i)) << (i - start);
        }
        out.push(byte);
    }
}

fn is_set(bytes: &[u8], i: usize) -> bool {
    bytes[i / 8] & (1 << (i % 8)) != 0
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, len: usize) -> Result<&'a [u8]> {
        let (bytes, rest) = self.0.split_at_checked(len).ok_or(Error::Truncated)?;
        self.0 = rest;
        Ok(bytes)
    }

    fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into().unwrap()))
    }
    fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn region(&mut self, size: u16) -> Result<(u16, u16)> {
        let start = self.u16()?;
        let end = self.u16()?;
        Ok(if start <= end && end < size {
            (start, end)
        } else {
            (0, size - 1)
        })
    }

    fn enum_value<T: Copy>(&mut self, values: &[T], fallback: T) -> Result<T> {
        Ok(values
            .get(self.byte()? as usize)
            .copied()
            .unwrap_or(fallback))
    }

    fn rgb(&mut self) -> Result<Rgb> {
        let [r, g, b] = self.take(3)?.try_into().unwrap();
        Ok(Rgb::new(r, g, b))
    }

    fn dynamic(&mut self) -> Result<DynamicRgb> {
        let default = (self.byte()? == 1).then_some(self.rgb()?);
        let override_ = (self.byte()? == 1).then_some(self.rgb()?);
        Ok(DynamicRgb { default, override_ })
    }

    fn limit(&mut self) -> Result<Option<u64>> {
        let limit = self.u64()?;
        Ok((limit != u64::MAX).then_some(limit))
    }

    fn string(&mut self) -> Result<Vec<u8>> {
        let len = self.u32()? as usize;
        Ok(self.take(len)?.to_vec())
    }
}

impl Header {
    pub(super) fn restore(&self) -> Result<Terminal> {
        self.validate()?;
        let limit = |n: u64| n.min((usize::MAX - 1) as u64) as usize;
        let mut t = Terminal::new(Options {
            cols: self.cols,
            rows: self.rows,
            max_scrollback_bytes: self.max_scrollback_bytes.map(limit),
            max_scrollback_lines: self.max_scrollback_rows.map(limit),
            default_cursor_blink: self.cursor_default_blink,
            default_cursor_style: self.cursor_default_style,
            default_xt_checksum: 0,
            colors: Colors {
                background: self.background,
                foreground: self.foreground,
                cursor: self.cursor_color,
                palette: self.palette.clone(),
            },
        })
        .map_err(|_| Error::Invalid("screen dimensions"))?;
        if self.screen_count == 2 {
            t.screens.get_init(
                ScreenKey::Alternate,
                crate::screen::Options {
                    cols: self.cols,
                    rows: self.rows,
                    max_scrollback_bytes: Some(0),
                    max_scrollback_lines: None,
                },
            );
            if self.active == 1 {
                t.screens.switch_to(ScreenKey::Alternate);
            }
        }
        t.cursor.is_default = self.cursor_is_default;
        t.width_px = self.width_px;
        t.height_px = self.height_px;
        t.scrolling_region = self.scrolling_region;
        t.status_display = self.status_display;
        t.previous_char = self.previous_codepoint;
        for (bit, mode) in modes() {
            t.modes.set_default(mode, self.default_modes & bit != 0);
            t.modes.set(mode, self.saved_modes & bit != 0);
            t.modes.save(mode);
            t.modes.set(mode, self.current_modes & bit != 0);
        }
        t.flags.shell_redraws_prompt = self.shell_redraw;
        t.flags.modify_other_keys_2 = self.modify_other_keys_2;
        t.flags.mouse_event = self.mouse_event;
        t.flags.mouse_format = self.mouse_format;
        t.flags.mouse_shift_capture = self.mouse_shift_capture;
        t.flags.password_input = self.password_input;
        t.mouse_shape = self.mouse_shape;
        t.set_pwd(&self.pwd);
        t.set_title(&self.title);
        t.tabstops.reset(0);
        for (i, &enabled) in self.tabstops.iter().enumerate() {
            if enabled {
                t.tabstops.set(i);
            }
        }
        Ok(t)
    }
}
#[cfg(test)]
mod tests;
