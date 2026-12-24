//! Per-screen Kitty records (upstream snapshot/kitty.zig, vt-1.1.0).
//!
//! Storage declares images before READY. A frame owns no pixel allocation until
//! its matching payload arrives. Malformed framing is fatal, but invalid
//! image descriptors, orphan placements and unmatched payloads are ignored.
use std::collections::{BTreeMap, BTreeSet};

use super::{Error, Result};

mod live;
mod plan;
pub(super) use plan::{Plan, Stage};
mod wire;
pub use wire::{Display, FrameLoad, Geometry, ImageInfo, PlacementKey, Response};
use wire::{Wire, take};

/// One image or animation frame. Frame 1 is the base image.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pixels {
    pub len: u64,
    pub data: Option<Vec<u8>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub gap_ms: u32,
    pub pixels: Pixels,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Animation {
    /// 0 stopped, 1 loading, 2 running.
    pub state: u8,
    pub max_loops: u32,
    pub current_loop: u32,
    /// Zero selects the base image, one selects the first extra frame.
    pub current_index: u32,
    pub root_gap_ms: u32,
    pub frames: Vec<Frame>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Image {
    pub info: ImageInfo,
    pub flags: u8,
    pub pixels: Pixels,
    pub animation: Option<Animation>,
}

impl Image {
    fn read(input: &mut &[u8]) -> Result<Option<Self>> {
        let info = ImageInfo::read(input)?;
        let flags = u8::read(input)? & 3;
        let len = u64::read(input)?;
        let area = u64::from(info.width) * u64::from(info.height);
        // Stored images must already be decoded. PNG is only valid in a load.
        let bpp = match info.format {
            0 => 3,
            1 => 4,
            3 => 2,
            4 => 1,
            _ => 0,
        };
        let mut valid = info.id != 0 && len != 0 && area.checked_mul(bpp) == Some(len);
        let animation = if u8::read(input)? == 0 {
            None
        } else {
            let state = match u8::read(input)? {
                s @ (1 | 2) => s,
                _ => 0,
            };
            let max_loops = u32::read(input)?;
            let current_loop = u32::read(input)?;
            let current_index = u32::read(input)?;
            let root_gap_ms = u32::read(input)?;
            let count = u32::read(input)?;
            let mut frames = Vec::new();
            for _ in 0..count {
                let gap_ms = u32::read(input)?;
                let len = u64::read(input)?;
                valid &= area.checked_mul(4) == Some(len);
                if valid {
                    frames.push(Frame {
                        gap_ms,
                        pixels: Pixels { len, data: None },
                    });
                }
            }
            Some(Animation {
                state,
                max_loops,
                current_loop,
                current_index: if current_index <= count {
                    current_index
                } else {
                    0
                },
                root_gap_ms,
                frames,
            })
        };
        Ok(valid.then_some(Self {
            info,
            flags,
            pixels: Pixels { len, data: None },
            animation,
        }))
    }

    fn write(&self, out: &mut Vec<u8>) {
        self.info.write(out);
        self.flags.write(out);
        self.pixels.len.write(out);
        out.push(self.animation.is_some().into());
        if let Some(a) = &self.animation {
            a.state.write(out);
            a.max_loops.write(out);
            a.current_loop.write(out);
            a.current_index.write(out);
            a.root_gap_ms.write(out);
            (a.frames.len() as u32).write(out);
            for frame in &a.frames {
                frame.gap_ms.write(out);
                frame.pixels.len.write(out);
            }
        }
    }

    fn frame_mut(&mut self, frame: u32) -> Option<&mut Pixels> {
        match frame {
            0 => None,
            1 => Some(&mut self.pixels),
            n => Some(
                &mut self
                    .animation
                    .as_mut()?
                    .frames
                    .get_mut((n - 2) as usize)?
                    .pixels,
            ),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Loading {
    pub info: ImageInfo,
    pub compression: u8,
    pub flags: u8,
    pub quiet: u8,
    pub response: Response,
    pub display: Option<Display>,
    pub frame: Option<FrameLoad>,
    pub data: Vec<u8>,
}

impl Loading {
    fn read(input: &mut &[u8]) -> Result<Option<Self>> {
        let info = ImageInfo::read(input)?;
        let compression = u8::read(input)?;
        let flags = u8::read(input)? & 3;
        let quiet = u8::read(input)?;
        let response = Response::read(input)?;
        let display = (u8::read(input)? != 0)
            .then(|| Display::read(input))
            .transpose()?;
        let frame = (u8::read(input)? != 0)
            .then(|| FrameLoad::read(input))
            .transpose()?;
        let len = u32::read(input)?;
        let data = take(input, len as usize)?;
        if data.len() > crate::kitty::image::MAX_SIZE
            || info.format > 4
            || compression > 1
            || quiet > 2
            || display.is_some_and(|d| d.cursor_movement > 1)
            || frame.is_some_and(|f| {
                f.format > 4 || f.medium > 3 || f.compression > 1 || f.composition_mode > 1
            })
        {
            return Ok(None);
        }
        Ok(Some(Self {
            info,
            compression,
            flags,
            quiet,
            response,
            display,
            frame,
            data: data.to_vec(),
        }))
    }

    fn write(&self, out: &mut Vec<u8>) {
        self.info.write(out);
        self.compression.write(out);
        self.flags.write(out);
        self.quiet.write(out);
        self.response.write(out);
        out.push(self.display.is_some().into());
        if let Some(d) = self.display {
            d.write(out);
        }
        out.push(self.frame.is_some().into());
        if let Some(f) = self.frame {
            f.write(out);
        }
        (self.data.len() as u32).write(out);
        out.extend_from_slice(&self.data);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Location {
    /// Index in the SCREEN sequence, or zero for a history placement.
    Pin {
        page: u16,
        y: u16,
        x: u16,
    },
    Virtual,
    Relative {
        parent: PlacementKey,
        horizontal: i32,
        vertical: i32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Placement {
    pub key: PlacementKey,
    pub location: Location,
    pub geometry: Geometry,
}

impl Placement {
    fn write(&self, out: &mut Vec<u8>, history: bool) {
        self.key.write(out);
        match self.location {
            Location::Pin { page, y, x } => {
                out.push(0);
                if !history {
                    page.write(out);
                }
                y.write(out);
                x.write(out);
            }
            Location::Virtual => out.push(1),
            Location::Relative {
                parent,
                horizontal,
                vertical,
            } => {
                out.push(2);
                parent.write(out);
                horizontal.write(out);
                vertical.write(out);
            }
        }
        self.geometry.write(out);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Storage {
    pub key: u16,
    pub next_image_id: u32,
    pub next_internal_placement_id: u32,
    /// Images in transmission order, oldest first.
    pub images: Vec<Image>,
    pub placements: Vec<Placement>,
    /// History page ordinal, newest first.
    pub history: BTreeMap<usize, Vec<Placement>>,
    pub loading: Option<Loading>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct DecodeState {
    screen_pages: Vec<(u16, u16)>,
    history_count: usize,
    last_history: Option<(u16, u16)>,
    images: BTreeMap<u32, usize>,
    placed: BTreeSet<PlacementKey>,
}

/// A screen's image storage. Access by shared reference to keep all wire
/// counts, placement dependencies and image sizes valid for re-encoding.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Graphics {
    storage: Option<Box<Storage>>,
    pending: DecodeState,
}

impl Graphics {
    pub fn state(&self) -> Option<&Storage> {
        self.storage.as_deref()
    }

    pub(super) fn page(&mut self, rows: u16, cols: u16, history: bool) {
        if history {
            self.pending.history_count += 1;
            self.pending.last_history = Some((rows, cols));
        } else {
            self.pending.screen_pages.push((rows, cols));
        }
    }

    pub(super) fn read(&mut self, tag: u16, mut payload: &[u8]) -> Result<()> {
        let input = &mut payload;
        let key = u16::read(input)?;
        if key > 1 || self.state().is_some_and(|s| s.key != key) {
            return Err(Error::Invalid("Kitty screen key"));
        }
        match tag {
            8 => {
                if self.storage.is_some() {
                    return Err(Error::Invalid("duplicate Kitty storage"));
                }
                let next_image_id = u32::read(input)?;
                let next_internal_placement_id = u32::read(input)?;
                let count = u32::read(input)?;
                let placements = u32::read(input)?;
                let loading = u8::read(input)? != 0;
                let mut images = Vec::new();
                for _ in 0..count {
                    if let Some(image) = Image::read(input)? {
                        let index = *self
                            .pending
                            .images
                            .entry(image.info.id)
                            .or_insert(images.len());
                        if index == images.len() {
                            images.push(image);
                        } else {
                            images[index] = image;
                        }
                    }
                }
                let placements = self.pending.read_placements(input, placements, false)?;
                let loading = if loading { Loading::read(input)? } else { None };
                self.storage = Some(Box::new(Storage {
                    key,
                    next_image_id,
                    next_internal_placement_id,
                    images,
                    placements,
                    history: BTreeMap::new(),
                    loading,
                }));
            }
            9 => {
                let id = u32::read(input)?;
                let frame = u32::read(input)?;
                let len = u64::read(input)?;
                // A missing image, already completed frame, or mismatched
                // ticket consumes the record without trusting the byte count.
                let Some(index) = self.pending.images.get(&id) else {
                    return Ok(());
                };
                let Some(pixels) = self
                    .storage
                    .as_mut()
                    .and_then(|s| s.images.get_mut(*index))
                    .and_then(|i| i.frame_mut(frame))
                    .filter(|p| p.data.is_none() && p.len == len)
                else {
                    return Ok(());
                };
                let bytes = take(input, usize::try_from(len).map_err(|_| Error::Truncated)?)?;
                if !input.is_empty() {
                    return Err(Error::Invalid("trailing Kitty pixels"));
                }
                pixels.data = Some(bytes.to_vec());
            }
            10 => {
                let count = u32::read(input)?;
                let placements = self.pending.read_placements(input, count, true)?;
                if let Some(storage) = &mut self.storage
                    && !placements.is_empty()
                {
                    let index = self
                        .pending
                        .history_count
                        .checked_sub(1)
                        .ok_or(Error::Invalid("missing history page"))?;
                    storage.history.insert(index, placements);
                }
            }
            _ => return Err(Error::Invalid("Kitty record tag")),
        }
        if !input.is_empty() {
            return Err(Error::Invalid("trailing Kitty data"));
        }
        Ok(())
    }

    pub(super) fn finish(&mut self) -> Result<()> {
        // FINISH does not require every pending payload to have arrived.
        self.pending = DecodeState::default();
        Ok(())
    }
}

impl DecodeState {
    fn read_placements(
        &mut self,
        input: &mut &[u8],
        count: u32,
        history: bool,
    ) -> Result<Vec<Placement>> {
        let mut result = Vec::new();
        for _ in 0..count {
            let key = PlacementKey::read(input)?;
            let location = match u8::read(input)? {
                0 => {
                    let page = if history { 0 } else { u16::read(input)? };
                    let y = u16::read(input)?;
                    let x = u16::read(input)?;
                    let size = if history {
                        self.last_history
                    } else {
                        self.screen_pages.get(page as usize).copied()
                    };
                    size.filter(|&(rows, cols)| y < rows && x < cols)
                        .map(|_| Location::Pin { page, y, x })
                }
                1 if !history => Some(Location::Virtual),
                2 => {
                    let parent = PlacementKey::read(input)?;
                    let horizontal = i32::read(input)?;
                    let vertical = i32::read(input)?;
                    self.placed.contains(&parent).then_some(Location::Relative {
                        parent,
                        horizontal,
                        vertical,
                    })
                }
                _ => None,
            };
            let geometry = Geometry::read(input)?;
            let Some(location) = location else { continue };
            if key.tag > 1
                || (key.tag == 1 && key.id == 0)
                || !self.images.contains_key(&key.image_id)
                || !self.placed.insert(key)
            {
                continue;
            }
            result.push(Placement {
                key,
                location,
                geometry,
            });
        }
        Ok(result)
    }
}

impl Graphics {
    pub(super) fn storage(&self) -> Result<Option<Vec<u8>>> {
        let Some(s) = self.state() else {
            return Ok(None);
        };
        let mut out = Vec::new();
        s.key.write(&mut out);
        s.next_image_id.write(&mut out);
        s.next_internal_placement_id.write(&mut out);
        (s.images.len() as u32).write(&mut out);
        (s.placements.len() as u32).write(&mut out);
        out.push(s.loading.is_some().into());
        for image in &s.images {
            image.write(&mut out);
        }
        for placement in &s.placements {
            placement.write(&mut out, false);
        }
        if let Some(loading) = &s.loading {
            loading.write(&mut out);
        }
        Ok(Some(out))
    }

    pub(super) fn placements(&self, history_page: usize) -> Result<Option<Vec<u8>>> {
        let Some(s) = self.state() else {
            return Ok(None);
        };
        let Some(placements) = s.history.get(&history_page) else {
            return Ok(None);
        };
        let mut out = Vec::new();
        s.key.write(&mut out);
        (placements.len() as u32).write(&mut out);
        for placement in placements {
            placement.write(&mut out, true);
        }
        Ok(Some(out))
    }

    #[cfg(test)]
    fn payloads(&self) -> Vec<Vec<u8>> {
        Plan::new(self, &[], 0).all()
    }
}

#[cfg(test)]
mod tests;

impl Graphics {
    pub(super) fn take_history_placements(&mut self) -> Vec<Placement> {
        self.storage
            .as_mut()
            .and_then(|s| s.history.remove(&(self.pending.history_count - 1)))
            .unwrap_or_default()
    }
}
