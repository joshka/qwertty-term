//! Reconstruct a terminal privately so a bad record never leaves a partially
//! installed cursor, page list, or image store visible to a caller.
use super::*;
use crate::{
    pagelist::PageList,
    point::Point,
    stream::{Stream, TerminalHandler},
};

impl State {
    /// Rebuild a terminal without replaying the stream suffix.
    pub fn restore(&self) -> Result<Terminal> {
        self.restore_inner(None, false)
    }

    pub(super) fn restore_inner(
        &self,
        kitty_limit: Option<usize>,
        compress: bool,
    ) -> Result<Terminal> {
        self.check_layout()?;
        let h = &self.header;
        let mut budget = MAX_BYTES;
        if usize::from(h.cols) * usize::from(h.rows) * self.screens.len() > 16 * 1024 * 1024 {
            return Err(Error::LimitExceeded);
        }
        let mut t = h.restore()?;
        for (snapshot, key) in self.screens.iter().zip(KEYS) {
            t.screens.switch_to(key);
            let s = t.screen_mut();
            let mut start = snapshot.active_start();
            let mut active = Vec::new();
            let mut offset = start;
            for (i, &n) in snapshot.active.iter().enumerate() {
                let rows = &snapshot.rows[offset..offset + usize::from(n)];
                if rows.first().is_none_or(|r| r.cols < h.cols) {
                    return Err(Error::Invalid("narrow active page"));
                }
                let last = i + 1 == snapshot.active.len();
                active.extend(grid::native(rows, &mut budget, last)?);
                offset += usize::from(n);
            }
            let bytes = if key == ScreenKey::Primary {
                h.max_scrollback_bytes.map(|v| v as usize)
            } else {
                Some(0)
            };
            let lines = h.max_scrollback_rows.map(|v| v as usize);
            let mut pages = PageList::from_pages(h.cols, h.rows, bytes, lines, active);
            for &n in &snapshot.history {
                let older = start - usize::from(n);
                let p = grid::native(&snapshot.rows[older..start], &mut budget, false)?;
                if !grid::prepend(&mut pages, p, compress) {
                    break;
                }
                start = older;
            }
            let pin = pages
                .pin(Point::active(0, 0))
                .ok_or(Error::Invalid("missing cursor page"))?;
            s.cursor.page_pin = pages.track_pin(pin);
            s.pages = pages;
            // SAFETY: the pin was allocated by the newly installed list,
            // at column zero of a nonempty active row.
            (s.cursor.page_row, s.cursor.page_cell) =
                unsafe { (*s.cursor.page_pin).row_and_cell() };
            snapshot.header.restore(s, &snapshot.rows[start..])?;
            if let Some(limit) = kitty_limit {
                s.kitty_images.set_limit(&mut s.pages, limit);
            }
            snapshot
                .graphics
                .restore(s, &snapshot.history, &snapshot.active)?;
        }
        t.screens.switch_to(KEYS[usize::from(h.active)]);
        Ok(t)
    }

    pub fn capture_stream(stream: &Stream<TerminalHandler>) -> Result<Self> {
        let mut state = Self::capture(&stream.handler.terminal);
        if !stream.is_ground() {
            state.continuation = stream
                .continuation()
                .map_err(|_| Error::Invalid("continuation unavailable"))?;
        }
        Ok(state)
    }

    /// Rebuild the parser at the exact input cut without replaying committed controls.
    pub fn resume(&self, max_bytes: usize) -> Result<Stream<TerminalHandler>> {
        if self.continuation.len() > max_bytes {
            return Err(Error::ContinuationTooLong);
        }
        continuation::validate(&self.continuation)?;
        let mut stream = Stream::new(TerminalHandler::new(self.restore()?));
        stream.set_continuation_max_bytes(max_bytes);
        stream.feed(&self.continuation);
        stream.handler.take_tmux_notifications();
        if !self.continuation.is_empty()
            && stream.continuation().as_deref() != Ok(&self.continuation[..])
        {
            return Err(Error::Invalid("continuation replay"));
        }
        Ok(stream)
    }
}
