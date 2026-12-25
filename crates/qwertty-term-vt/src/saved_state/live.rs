//! Read exactly through READY, then one history page or image at a time.
//! Like snapshot.zig:nextPage, retain one lookahead header after a page.
use super::*;
use crate::kitty::storage::PendingImage;
use std::io::Read;

#[derive(Default, Debug, Clone, Copy)]
pub struct DecodeOptions {
    pub max_continuation_bytes: usize,
    pub kitty_storage_limit: Option<usize>,
    /// Compress history pages as they arrive, except where they are in view.
    pub compress_history: bool,
}
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum LiveProgress {
    Page {
        key: u16,
        rows: usize,
        remaining: u32,
    },
    Image {
        key: u16,
        image_id: u32,
        frame: u32,
        bytes: usize,
    },
}
struct Target {
    generation: usize,
    // Tickets by transmission, which survives a change of displayed frame.
    images: std::collections::HashMap<u32, PendingImage>,
    graphics: Graphics,
    apply: bool,
    routed: bool,
}
pub struct LiveDecoder {
    pub history_rows: [Option<u64>; 2],
    pub image_count: [usize; 2],
    pub pending_bytes: [usize; 2],
    targets: Vec<Target>,
    cols: u16,
    current: usize,
    remaining: u32,
    pending: Option<Result<HeaderBytes>>,
    failed: bool,
    finished: bool,
    compress: bool,
    budget: grid::Budget,
}
type HeaderBytes = [u8; 10];

fn read(input: &mut impl Read, buf: &mut [u8]) -> Result<()> {
    input.read_exact(buf).map_err(|e| {
        if e.kind() == std::io::ErrorKind::UnexpectedEof {
            Error::Truncated
        } else {
            Error::Io
        }
    })
}
fn header(input: &mut impl Read) -> Result<HeaderBytes> {
    let mut h = [0; 10];
    read(input, &mut h)?;
    Ok(h)
}
fn tag(h: &HeaderBytes) -> u16 {
    u16::from_le_bytes([h[0], h[1]])
}
fn length(h: &HeaderBytes) -> usize {
    u32::from_le_bytes(h[2..6].try_into().unwrap()) as usize
}
fn append(input: &mut impl Read, h: HeaderBytes, buf: &mut Vec<u8>) -> Result<()> {
    let start = buf.len();
    let n = length(&h);
    buf.extend(h);
    // Never reserve an advertised multi-megabyte payload before reading it.
    let mut take = input.take(n.min(MAX_RECORD_BYTES) as u64);
    take.read_to_end(buf).map_err(|_| Error::Io)?;
    if take.limit() != 0 {
        return Err(Error::Truncated);
    }
    // Only a record that has this much data is too large. Otherwise its length is damaged.
    if n > MAX_RECORD_BYTES {
        return Err(Error::LimitExceeded);
    }
    record::read(&mut &buf[start..])?;
    Ok(())
}
fn next_header(input: &mut impl Read) -> Result<HeaderBytes> {
    loop {
        let h = header(input)?;
        if (1..=10).contains(&tag(&h)) {
            return Ok(h);
        }
        append(input, h, &mut Vec::new())?;
    }
}
impl LiveDecoder {
    /// Consume through READY. The returned terminal is usable immediately.
    /// Replay the returned suffix on a fresh stream before feeding PTY input.
    pub fn ready(
        input: &mut impl Read,
        options: DecodeOptions,
    ) -> Result<(Self, Terminal, Vec<u8>)> {
        let mut bytes = header(input)?.to_vec();
        record::envelope(&mut &bytes[..])?;
        loop {
            let h = next_header(input)?;
            if tag(&h) == 7 && length(&h) > options.max_continuation_bytes {
                return Err(Error::ContinuationTooLong);
            }
            if !matches!(tag(&h), 1 | 2 | 3 | 5 | 7 | 8) {
                return Err(Error::Invalid("record before READY"));
            }
            append(input, h, &mut bytes)?;
            if bytes.len() > MAX_READY_BYTES {
                return Err(Error::LimitExceeded);
            }
            if tag(&h) == 5 {
                break;
            }
        }
        let mut decoder = Decoder::ready(&mut &bytes[..], options.max_continuation_bytes)?;
        let state = &mut decoder.state;
        let mut budget = grid::Budget::new();
        let t = state.restore_inner(
            options.kitty_storage_limit,
            options.compress_history,
            &mut budget,
        )?;
        let mut result = Self {
            history_rows: [None; 2],
            image_count: [0; 2],
            pending_bytes: [0; 2],
            targets: vec![],
            cols: t.cols,
            current: 0,
            remaining: 0,
            pending: None,
            failed: false,
            finished: false,
            compress: options.compress_history,
            budget,
        };
        for (i, s) in state.screens.iter_mut().enumerate() {
            let screen = t.screens.get(KEYS[i]).unwrap();
            let images = &screen.kitty_images.images;
            result.history_rows[i] = Some(s.header.history_rows);
            result.image_count[i] = images.len();
            result.pending_bytes[i] = images.values().map(|img| img.storage_size()).sum();
            result.targets.push(Target {
                generation: t.screens.generation(KEYS[i]),
                images: images
                    .iter()
                    .map(|(&id, img)| {
                        let transmission = img.transmission;
                        (id, PendingImage { id, transmission })
                    })
                    .collect(),
                graphics: std::mem::take(&mut s.graphics),
                apply: true,
                routed: false,
            });
        }
        Ok((result, t, std::mem::take(&mut state.continuation)))
    }

    /// Apply one history page or pixel payload. A zero count denotes a
    /// discarded record. Leave transport bytes after FINISH unread.
    pub fn advance(
        &mut self,
        input: &mut impl Read,
        t: &mut Terminal,
    ) -> Result<Option<LiveProgress>> {
        if self.failed {
            return Err(Error::Invalid("decoder failed"));
        }
        if self.finished {
            return Ok(None);
        }
        let result = self.step(input, t);
        self.failed = result.is_err();
        result
    }

    fn step(&mut self, input: &mut impl Read, t: &mut Terminal) -> Result<Option<LiveProgress>> {
        loop {
            let h = self.pending.take().unwrap_or_else(|| next_header(input))?;
            let mut data = Vec::new();
            append(input, h, &mut data)?;
            let p = &data[10..];
            match tag(&h) {
                9 => return self.image(t, p).map(Some),
                3 if self.remaining > 0 => return self.page(input, t, p).map(Some),
                4 if self.remaining == 0 => {
                    let (key, count) = decode::history(p)?;
                    self.current = usize::from(key);
                    let target = self
                        .targets
                        .get_mut(self.current)
                        .ok_or(Error::Invalid("history key"))?;
                    if target.routed {
                        return Err(Error::Invalid("duplicate history"));
                    }
                    target.routed = true;
                    self.remaining = count;
                }
                6 if p.is_empty()
                    && self.remaining == 0
                    && self.targets.iter().all(|s| s.routed) =>
                {
                    self.finished = true;
                    return Ok(None);
                }
                _ => return Err(Error::Invalid("history record order")),
            }
        }
    }

    fn page(&mut self, input: &mut impl Read, t: &mut Terminal, p: &[u8]) -> Result<LiveProgress> {
        let key = self.current as u16;
        let name = KEYS[self.current];
        let target = &mut self.targets[self.current];
        self.remaining -= 1;
        let (cap, rows) = grid::decode_page(p)?;
        target.graphics.page(cap.rows, cap.cols, true);
        target.apply &= t.cols == self.cols && t.screens.generation(name) == target.generation;
        let screen = t.screens.get_mut(name);
        let mut applied = None;
        if target.apply
            && let Some(s) = screen
            && grid::prepend(&mut s.pages, &rows, &mut self.budget, self.compress)?
        {
            s.semantic_prompt.seen |= rows.iter().any(Row::has_prompt);
            applied = Some(s);
        }
        target.apply = applied.is_some();
        let progress = LiveProgress::Page {
            key,
            rows: if target.apply { rows.len() } else { 0 },
            remaining: self.remaining,
        };
        match next_header(input) {
            Ok(h) if tag(&h) == 10 => {
                let mut data = vec![];
                append(input, h, &mut data)?;
                if data[10..].get(..2) != Some(&key.to_le_bytes()) {
                    return Err(Error::Invalid("placement screen"));
                }
                target.graphics.read(10, &data[10..])?;
                if let Some(s) = applied {
                    for placement in target.graphics.take_history_placements() {
                        let id = placement.key.image_id;
                        if target.images.get(&id).is_some_and(|ticket| {
                            s.kitty_images
                                .images
                                .get(&id)
                                .is_some_and(|i| i.transmission == ticket.transmission)
                        }) && !s
                            .kitty_images
                            .placements
                            .contains_key(&placement.key.into())
                        {
                            placement.restore(s, &[0])?;
                        }
                    }
                }
            }
            other => self.pending = Some(other),
        }
        Ok(progress)
    }

    fn image(&mut self, t: &mut Terminal, p: &[u8]) -> Result<LiveProgress> {
        let mut p = p;
        let key = u16::from_le_bytes(take(&mut p)?);
        let image_id = u32::from_le_bytes(take(&mut p)?);
        let frame = u32::from_le_bytes(take(&mut p)?);
        let len = u64::from_le_bytes(take(&mut p)?) as usize;
        let i = usize::from(key);
        let target = self.targets.get(i).ok_or(Error::Invalid("image screen"))?;
        let mut bytes = 0;
        if t.screens.generation(KEYS[i]) == target.generation
            && let Some(s) = t.screens.get_mut(KEYS[i])
            && let Some(ticket) = target.images.get(&image_id)
        {
            // Check the length before copying. The ticket rejects pixels for an
            // image that was deleted or sent again since READY.
            let store = &mut s.kitty_images;
            let expected = store
                .images
                .get(&image_id)
                .filter(|img| img.transmission == ticket.transmission)
                .and_then(|img| match frame {
                    0 => None,
                    1 => img.pending_len,
                    _ => img
                        .animation
                        .as_ref()
                        .and_then(|a| a.frames.get(frame as usize - 2))
                        .filter(|f| f.is_pending())
                        .map(|f| f.pending_len),
                });
            if expected == Some(len) {
                let data = pixels(p, len)?;
                let done = if frame == 1 {
                    ticket.complete(store, data)
                } else {
                    ticket.complete_frame(store, frame, data)
                };
                if done.is_ok() {
                    bytes = len;
                }
            }
        }
        Ok(LiveProgress::Image {
            key,
            image_id,
            frame,
            bytes,
        })
    }
}
fn pixels(p: &[u8], len: usize) -> Result<Vec<u8>> {
    if p.len() < len {
        return Err(Error::Truncated);
    }
    if p.len() != len {
        return Err(Error::Invalid("trailing image bytes"));
    }
    Ok(p.to_vec())
}
fn take<const N: usize>(p: &mut &[u8]) -> Result<[u8; N]> {
    let (value, rest) = p.split_first_chunk().ok_or(Error::Truncated)?;
    *p = rest;
    Ok(*value)
}
