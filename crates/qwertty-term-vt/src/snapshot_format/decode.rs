//! Snapshot sequencing (upstream snapshot/snapshot.zig and history.zig).
use super::{
    Error, Graphics, Header, Result, Row, Screen, ScreenHeader, State, continuation, grid, record,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Progress {
    Page { key: u16, rows: u16 },
    Image { key: u16 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    History,
    Finished,
    Failed,
}

/// Decode through READY, then consume one history page or image at a time.
/// Completed pages stay available if a later record is corrupt. History is
/// staged in wire order so that collecting it at FINISH takes linear time.
pub struct Decoder {
    pub(super) state: State,
    budget: usize,
    phase: Phase,
    routed: [bool; 2],
    current: usize,
    remaining: u32,
    pages: [Vec<Vec<Row>>; 2],
}

fn key(payload: &[u8]) -> Result<u16> {
    Ok(u16::from_le_bytes(
        *payload.first_chunk().ok_or(Error::Truncated)?,
    ))
}

pub(super) fn history(payload: &[u8]) -> Result<(u16, u32)> {
    let bytes: &[u8; 6] = payload
        .try_into()
        .map_err(|_| Error::Invalid("history header"))?;
    Ok((
        key(bytes)?,
        u32::from_le_bytes(bytes[2..].try_into().unwrap()),
    ))
}

fn page(
    input: &mut &[u8],
    screen: &mut Screen,
    history: bool,
    budget: &mut usize,
) -> Result<(crate::page::Capacity, Vec<Row>)> {
    let (cap, rows) = grid::decode_page(record::expect(input, 3)?, budget)?;
    let count = rows.len() as u16;
    screen.graphics.page(count, rows[0].cols, history);
    if history {
        // A corrupt *following* record should not prevent use of this page.
        if record::peek(input) == Ok(10) {
            let payload = record::expect(input, 10)?;
            if key(payload)? != screen.header.key {
                return Err(Error::Invalid("placement screen"));
            }
            screen.graphics.read(10, payload)?;
        }
        screen.history.push(count);
    } else {
        screen.active.push(count);
    }
    Ok((cap, rows))
}

impl Decoder {
    /// Consume just the prefix, without inspecting anything past READY.
    pub fn ready(input: &mut &[u8], max_continuation_bytes: usize) -> Result<Self> {
        let mut budget = super::MAX_BYTES;
        record::envelope(input)?;
        let header = Header::decode(record::expect(input, 1)?)?;
        let mut screens = Vec::new();
        for _ in 0..header.screen_count {
            let h = ScreenHeader::decode(record::expect(input, 2)?, header.cols, header.rows)?;
            if h.key >= header.screen_count
                || screens.iter().any(|s: &Screen| s.header.key == h.key)
            {
                return Err(Error::Invalid("screen routing"));
            }
            let mut screen = Screen {
                header: h,
                rows: vec![],
                graphics: Graphics::default(),
                history: vec![],
                active: vec![],
            };
            let mut capacities = Vec::new();
            for _ in 0..screen.header.page_count {
                let (cap, rows) = page(input, &mut screen, false, &mut budget)?;
                capacities.push(cap);
                screen.rows.extend(rows);
            }
            if screen.rows.len() < usize::from(header.rows) {
                return Err(Error::Invalid("incomplete active area"));
            }
            let cursor_row =
                screen.rows.len() - usize::from(header.rows) + usize::from(screen.header.cursor_y);
            // Screen.manualStyleUpdate retries once after growing the set.
            // A one-slot hint doubles to two, which still leaves no usable
            // entry after load-factor rounding and reserving ID zero.
            let mut end = 0;
            let cursor_page = capacities
                .iter()
                .find(|cap| {
                    end += usize::from(cap.rows);
                    end > cursor_row
                })
                .ok_or(Error::Invalid("cursor page"))?;
            if cursor_page.styles == 1 && !screen.header.cursor_pen.is_default() {
                return Err(Error::Invalid("cursor style capacity"));
            }
            screen.header.cursor_x = screen.header.cursor_x.min(screen.rows[cursor_row].cols - 1);
            if record::peek(input)? == 8 {
                let payload = record::expect(input, 8)?;
                if key(payload)? != screen.header.key {
                    return Err(Error::Invalid("storage screen"));
                }
                screen.graphics.read(8, payload)?;
            }
            screens.push(screen);
        }
        screens.sort_by_key(|s| s.header.key);
        let continuation = continuation::decode(input, max_continuation_bytes)?.to_vec();
        record::marker(input, 5)?;
        Ok(Self {
            state: State {
                header,
                screens,
                continuation,
            },
            budget,
            phase: Phase::History,
            routed: [false; 2],
            current: 0,
            remaining: 0,
            pages: Default::default(),
        })
    }

    /// Resident rows and any pixels already received. Until FINISH, older
    /// pages are available separately via history_pages.
    pub fn state(&self) -> &State {
        &self.state
    }

    pub fn history_pages(&self, key: u16) -> impl Iterator<Item = &[Row]> {
        self.pages
            .get(usize::from(key))
            .into_iter()
            .flatten()
            .rev()
            .map(Vec::as_slice)
    }

    pub fn advance(&mut self, input: &mut &[u8]) -> Result<Option<Progress>> {
        match self.phase {
            Phase::Failed => return Err(Error::Invalid("decoder failed")),
            Phase::Finished => return Ok(None),
            Phase::History => {}
        }
        let result = self.step(input);
        if result.is_err() {
            self.phase = Phase::Failed;
        }
        result
    }

    fn step(&mut self, input: &mut &[u8]) -> Result<Option<Progress>> {
        loop {
            if record::peek(input)? == 9 {
                let payload = record::expect(input, 9)?;
                let key = key(payload)?;
                let screen = self
                    .state
                    .screens
                    .get_mut(usize::from(key))
                    .ok_or(Error::Invalid("image screen"))?;
                super::charge(&mut self.budget, payload.len())?;
                screen.graphics.read(9, payload)?;
                return Ok(Some(Progress::Image { key }));
            }
            if self.remaining != 0 {
                let screen = &mut self.state.screens[self.current];
                let (_, rows) = page(input, screen, true, &mut self.budget)?;
                let event = Progress::Page {
                    key: screen.header.key,
                    rows: rows.len() as u16,
                };
                self.pages[self.current].push(rows);
                self.remaining -= 1;
                return Ok(Some(event));
            }
            if self.routed[..self.state.screens.len()].iter().all(|&r| r) {
                record::marker(input, 6)?;
                for (screen, pages) in self.state.screens.iter_mut().zip(&mut self.pages) {
                    screen.graphics.finish()?;
                    if !pages.is_empty() {
                        let mut rows: Vec<_> = pages.drain(..).rev().flatten().collect();
                        rows.append(&mut screen.rows);
                        screen.rows = rows;
                    }
                }
                self.phase = Phase::Finished;
                return Ok(None);
            }
            let (key, count) = history(record::expect(input, 4)?)?;
            let index = usize::from(key);
            if index >= self.state.screens.len() || self.routed[index] {
                return Err(Error::Invalid("history routing"));
            }
            self.routed[index] = true;
            self.current = index;
            self.remaining = count;
        }
    }

    pub fn finish(self) -> Result<State> {
        if self.phase != Phase::Finished {
            return Err(Error::Invalid("unfinished snapshot"));
        }
        Ok(self.state)
    }
}

#[test]
fn history_header_golden() {
    let bytes = super::fixture(include_str!("testdata/history-header-v1.hex"));
    assert_eq!(history(&bytes), Ok((1, 0x01020304)));
    assert!(history(&bytes[..5]).is_err());
}
