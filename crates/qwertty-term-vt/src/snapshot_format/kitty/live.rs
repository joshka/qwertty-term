//! Map live image pins to wire page ordinals.
use std::collections::HashMap;

use super::*;
use crate::kitty::{
    self,
    command::{self, Compression, CursorMovement, Format, Quiet},
};
use crate::point::Point;
use crate::screen::Screen;

impl From<kitty::PlacementKey> for PlacementKey {
    fn from(k: kitty::PlacementKey) -> Self {
        Self {
            image_id: k.image_id,
            tag: u8::from(k.placement_id.tag == kitty::PlacementTag::External),
            id: k.placement_id.id,
        }
    }
}

impl From<&kitty::animation::Animation> for Animation {
    fn from(a: &kitty::animation::Animation) -> Self {
        Self {
            state: a.state as u8,
            max_loops: a.max_loops,
            current_loop: a.current_loop,
            current_index: a.current_index,
            root_gap_ms: a.root_gap_ms,
            frames: a
                .frames
                .iter()
                .map(|f| Frame {
                    gap_ms: f.gap_ms,
                    pixels: Pixels {
                        len: f.storage_size() as u64,
                        data: (!f.is_pending()).then(|| f.data.clone()),
                    },
                })
                .collect(),
        }
    }
}

impl From<command::AnimationFrameLoading> for FrameLoad {
    fn from(f: command::AnimationFrameLoading) -> Self {
        let t = f.transmission;
        let b = f.background;
        Self {
            format: t.format as u8,
            medium: t.medium as u8,
            width: t.width,
            height: t.height,
            size: t.size,
            offset: t.offset,
            image_id: t.image_id,
            image_number: t.image_number,
            placement_id: t.placement_id,
            compression: t.compression as u8,
            more_chunks: t.more_chunks.into(),
            usage: t.usage.transient.into(),
            x: f.x,
            y: f.y,
            create_frame: f.create_frame,
            edit_frame: f.edit_frame,
            gap_ms: f.gap_ms,
            composition_mode: f.composition_mode.0 as u8,
            background: u32::from_be_bytes([b.r, b.g, b.b, b.a]),
        }
    }
}

impl ImageInfo {
    fn capture(i: &kitty::Image) -> Self {
        Self {
            id: i.id,
            number: i.number,
            width: i.width,
            height: i.height,
            format: match i.format {
                Format::Rgb => 0,
                Format::Rgba => 1,
                Format::Png => 2,
                Format::GrayAlpha => 3,
                Format::Gray => 4,
            },
        }
    }
}

impl From<command::Display> for Display {
    fn from(d: command::Display) -> Self {
        Self {
            image_id: d.image_id,
            image_number: d.image_number,
            placement_id: d.placement_id,
            x: d.x,
            y: d.y,
            width: d.width,
            height: d.height,
            x_offset: d.x_offset,
            y_offset: d.y_offset,
            columns: d.columns,
            rows: d.rows,
            cursor_movement: u8::from(d.cursor_movement.0 == CursorMovement::None),
            virtual_placement: d.virtual_placement.into(),
            parent_id: d.parent_id,
            parent_placement_id: d.parent_placement_id,
            horizontal_offset: d.horizontal_offset,
            vertical_offset: d.vertical_offset,
            z: d.z,
        }
    }
}

impl Loading {
    fn capture(load: &kitty::LoadingImage) -> Self {
        let image = &load.image;
        Self {
            info: ImageInfo::capture(image),
            compression: u8::from(image.compression == Compression::ZlibDeflate),
            flags: u8::from(image.transient) | u8::from(image.implicit_id) << 1,
            quiet: match load.quiet {
                Quiet::No => 0,
                Quiet::Ok => 1,
                Quiet::Failures => 2,
            },
            response: Response {
                id: load.response.id,
                image_number: load.response.image_number,
                placement_id: load.response.placement_id,
                frame: load.response.frame,
            },
            display: load.display.map(Into::into),
            frame: load.frame.map(|frame| frame.cmd.into()),
            data: load.data.clone(),
        }
    }
}

impl Graphics {
    pub(in crate::snapshot_format) fn capture(
        screen: &Screen,
        key: u16,
        first_resident: usize,
    ) -> Self {
        let s = &screen.kitty_images;
        if s.images.is_empty() && screen.kitty_loading.is_none() {
            return Self::default();
        }
        let mut images: Vec<_> = s.images.values().collect();
        images.sort_unstable_by_key(|i| (i.generation, i.id));
        let images = images
            .into_iter()
            .map(|i| Image {
                info: ImageInfo::capture(i),
                flags: u8::from(i.transient) | u8::from(i.implicit_id) << 1,
                pixels: Pixels {
                    len: i.pending_len.unwrap_or(i.data.len()) as u64,
                    data: i.pending_len.is_none().then(|| i.data.clone()),
                },
                animation: i.animation.as_deref().map(Into::into),
            })
            .collect();
        let mut node = screen.pages.head_node();
        let mut ordinals = HashMap::new();
        // SAFETY: the immutable screen owns all nodes, including cold history.
        while !node.is_null() {
            ordinals.insert(node, ordinals.len());
            node = unsafe { (*node).next };
        }
        let tracked: HashMap<_, _> = screen
            .pages
            .tracked_pins()
            .iter()
            .map(|&ptr| {
                // SAFETY: dereference the page list's own allocation, never an
                // unchecked pointer supplied by a public Placement.
                (ptr, unsafe { *ptr })
            })
            .collect();
        let mut placements = Vec::new();
        let mut history: BTreeMap<usize, Vec<Placement>> = BTreeMap::new();
        let mut depths = BTreeMap::new();
        'placement: for (k, p) in &s.placements {
            if !s.images.contains_key(&k.image_id) {
                continue;
            }
            // A relative child travels with its root, even in history.
            let mut root = p;
            let mut depth = 0;
            while let kitty::Location::Relative(rel) = root.location {
                depth += 1;
                if depth > s.placements.len() {
                    continue 'placement;
                }
                let Some(parent) = s.placements.get(&rel.parent) else {
                    continue 'placement;
                };
                root = parent;
            }
            let mut dst = &mut placements;
            let anchor = match root.location {
                kitty::Location::Virtual => Location::Virtual,
                kitty::Location::Pin(ptr) => {
                    let Some(pin) = tracked.get(&ptr).filter(|p| !p.garbage) else {
                        continue;
                    };
                    let Some(&ordinal) = ordinals.get(&pin.node) else {
                        continue;
                    };
                    let page = if ordinal < first_resident {
                        dst = history.entry(first_resident - ordinal - 1).or_default();
                        0
                    } else {
                        (ordinal - first_resident) as u16
                    };
                    Location::Pin {
                        page,
                        y: pin.y,
                        x: pin.x,
                    }
                }
                kitty::Location::Relative(_) => unreachable!(),
            };
            let location = if let kitty::Location::Relative(rel) = p.location {
                Location::Relative {
                    parent: rel.parent.into(),
                    horizontal: rel.horizontal_offset,
                    vertical: rel.vertical_offset,
                }
            } else {
                anchor
            };
            let key = PlacementKey::from(*k);
            depths.insert(key, depth);
            dst.push(Placement {
                key,
                location,
                geometry: Geometry {
                    x_offset: p.x_offset,
                    y_offset: p.y_offset,
                    source_x: p.source_x,
                    source_y: p.source_y,
                    source_width: p.source_width,
                    source_height: p.source_height,
                    columns: p.columns,
                    rows: p.rows,
                    z: p.z,
                },
            });
        }
        for group in std::iter::once(&mut placements).chain(history.values_mut()) {
            group.sort_unstable_by_key(|p| (depths[&p.key], p.key));
        }
        Self {
            storage: Some(Box::new(Storage {
                key,
                next_image_id: s.next_image_id,
                next_internal_placement_id: s.next_internal_placement_id,
                images,
                placements,
                history,
                loading: screen.kitty_loading.as_ref().map(Loading::capture),
            })),
            pending: DecodeState::default(),
        }
    }
}

impl ImageInfo {
    fn restore(self, flags: u8, data: Vec<u8>) -> Result<kitty::Image> {
        let format = match self.format {
            0 => Format::Rgb,
            1 => Format::Rgba,
            2 => Format::Png,
            3 => Format::GrayAlpha,
            4 => Format::Gray,
            _ => return Err(Error::Invalid("Kitty image format")),
        };
        Ok(kitty::Image {
            id: self.id,
            number: self.number,
            width: self.width,
            height: self.height,
            format,
            transient: flags & 1 != 0,
            implicit_id: flags & 2 != 0,
            data,
            ..Default::default()
        })
    }
}

impl From<Display> for command::Display {
    fn from(d: Display) -> Self {
        Self {
            image_id: d.image_id,
            image_number: d.image_number,
            placement_id: d.placement_id,
            x: d.x,
            y: d.y,
            width: d.width,
            height: d.height,
            x_offset: d.x_offset,
            y_offset: d.y_offset,
            columns: d.columns,
            rows: d.rows,
            cursor_movement: command::CursorMovementDefault(if d.cursor_movement == 0 {
                CursorMovement::After
            } else {
                CursorMovement::None
            }),
            virtual_placement: d.virtual_placement != 0,
            parent_id: d.parent_id,
            parent_placement_id: d.parent_placement_id,
            horizontal_offset: d.horizontal_offset,
            vertical_offset: d.vertical_offset,
            z: d.z,
        }
    }
}

impl Loading {
    fn restore(&self, store: &kitty::ImageStorage) -> Result<kitty::LoadingImage> {
        let mut image = self.info.restore(self.flags, vec![])?;
        if self.compression == 1 {
            image.compression = Compression::ZlibDeflate;
        }
        let frame = self.frame.map(|f| {
            let [r, g, b, a] = f.background.to_be_bytes();
            let cmd = command::AnimationFrameLoading {
                transmission: command::Transmission {
                    format: match f.format {
                        0 => Format::Rgb,
                        1 => Format::Rgba,
                        2 => Format::Png,
                        3 => Format::GrayAlpha,
                        _ => Format::Gray,
                    },
                    medium: match f.medium {
                        0 => command::Medium::Direct,
                        1 => command::Medium::File,
                        2 => command::Medium::TemporaryFile,
                        _ => command::Medium::SharedMemory,
                    },
                    width: f.width,
                    height: f.height,
                    size: f.size,
                    offset: f.offset,
                    image_id: f.image_id,
                    image_number: f.image_number,
                    placement_id: f.placement_id,
                    compression: if f.compression == 0 {
                        Compression::None
                    } else {
                        Compression::ZlibDeflate
                    },
                    more_chunks: f.more_chunks != 0,
                    usage: command::Usage {
                        transient: f.usage != 0,
                    },
                    format_unknown: false,
                },
                x: f.x,
                y: f.y,
                create_frame: f.create_frame,
                edit_frame: f.edit_frame,
                gap_ms: f.gap_ms,
                composition_mode: command::CompositionModeDefault(if f.composition_mode == 0 {
                    command::CompositionMode::AlphaBlend
                } else {
                    command::CompositionMode::Overwrite
                }),
                background: command::Background { r, g, b, a },
            };
            kitty::image::FrameContext {
                cmd,
                image_generation: // The client may have named the image by number instead.
                if f.image_id != 0 {
                    store.image_by_id(f.image_id)
                } else if f.image_number != 0 {
                    store.image_by_number(f.image_number)
                } else {
                    None
                }
                .map_or(0, |i| i.generation),
            }
        });
        Ok(kitty::LoadingImage {
            image,
            data: self.data.clone(),
            display: self.display.map(Into::into),
            frame,
            response: command::Response {
                id: self.response.id,
                image_number: self.response.image_number,
                placement_id: self.response.placement_id,
                frame: self.response.frame,
                ..Default::default()
            },
            quiet: match self.quiet {
                0 => Quiet::No,
                1 => Quiet::Ok,
                _ => Quiet::Failures,
            },
        })
    }
}
impl Graphics {
    pub(in crate::snapshot_format) fn restore(
        &self,
        screen: &mut Screen,
        history: &[u16],
        active: &[u16],
    ) -> Result<()> {
        let Some(s) = self.state() else { return Ok(()) };
        let store = &mut screen.kitty_images;
        if !store.enabled() {
            return Ok(());
        }

        for i in &s.images {
            let mut img = i
                .info
                .restore(i.flags, i.pixels.data.clone().unwrap_or_default())?;
            img.pending_len = i.pixels.data.is_none().then_some(i.pixels.len as usize);
            img.animation = i.animation.as_ref().map(|a| {
                Box::new(kitty::animation::Animation {
                    frames: a
                        .frames
                        .iter()
                        .map(|f| kitty::animation::Frame {
                            data: f.pixels.data.clone().unwrap_or_default(),
                            pending_len: if f.pixels.data.is_none() {
                                f.pixels.len as usize
                            } else {
                                0
                            },
                            gap_ms: f.gap_ms,
                        })
                        .collect(),
                    root_gap_ms: a.root_gap_ms,
                    current_index: a.current_index,
                    max_loops: a.max_loops,
                    current_loop: a.current_loop,
                    state: match a.state {
                        1 => kitty::animation::State::Loading,
                        2 => kitty::animation::State::Running,
                        _ => kitty::animation::State::Stopped,
                    },
                    frame_shown_at_ms: None,
                })
            });
            if img.storage_size() <= store.total_limit {
                store
                    .add_image(&mut screen.pages, img)
                    .map_err(|_| Error::LimitExceeded)?;
            }
        }
        store.next_image_id = s.next_image_id;
        store.next_internal_placement_id = s.next_internal_placement_id;
        screen.kitty_loading = s.loading.as_ref().map(|l| l.restore(store)).transpose()?;

        // Count backwards from the bottom, which survives history eviction.
        let mut start = screen.pages.total_rows() as i64;
        let mut resident = Vec::new();
        for &rows in active.iter().rev() {
            start -= i64::from(rows);
            resident.push(start);
        }
        resident.reverse();
        for p in &s.placements {
            p.restore(screen, &resident)?;
        }
        for (index, &rows) in history.iter().enumerate() {
            if start <= 0 {
                break;
            }
            start -= i64::from(rows);
            if let Some(group) = s.history.get(&index) {
                for p in group {
                    p.restore(screen, &[start])?;
                }
            }
        }
        Ok(())
    }
}

impl Placement {
    pub(in crate::snapshot_format) fn restore(
        &self,
        screen: &mut Screen,
        starts: &[i64],
    ) -> Result<()> {
        let key = kitty::PlacementKey::from(self.key);
        let store = &mut screen.kitty_images;
        // Keep the count that deletion, eviction and animation rely on in step
        // with the map (kitty.zig:1628). Upstream stores it in a packed u30.
        let Some(image) = store.images.get(&key.image_id) else {
            return Ok(());
        };
        let count = image.placement_count + 1;
        if count >= 1 << 30 || store.placements.contains_key(&key) {
            return Ok(());
        }
        let location = match self.location {
            Location::Pin { page, x, y } => {
                let start = starts
                    .get(usize::from(page))
                    .ok_or(Error::Invalid("Kitty pin page"))?;
                let Ok(row) = u32::try_from(*start + i64::from(y)) else {
                    return Ok(());
                };
                // Its page may have been wider than the terminal.
                let x = x.min(screen.pages.cols() - 1);
                let Some(pin) = screen.pages.pin(Point::screen(x, row)) else {
                    return Ok(());
                };
                kitty::Location::Pin(screen.pages.track_pin(pin))
            }
            Location::Virtual => kitty::Location::Virtual,
            Location::Relative {
                parent,
                horizontal,
                vertical,
            } => {
                let parent = kitty::PlacementKey::from(parent);
                if !store.placements.contains_key(&parent) {
                    return Ok(());
                }
                kitty::Location::Relative(kitty::storage::Relative {
                    parent,
                    horizontal_offset: horizontal,
                    vertical_offset: vertical,
                })
            }
        };
        let g = self.geometry;
        store.placements.insert(
            key,
            kitty::Placement {
                location,
                x_offset: g.x_offset,
                y_offset: g.y_offset,
                source_x: g.source_x,
                source_y: g.source_y,
                source_width: g.source_width,
                source_height: g.source_height,
                columns: g.columns,
                rows: g.rows,
                z: g.z,
            },
        );
        if let Some(image) = store.images.get_mut(&key.image_id) {
            image.placement_count = count;
        }
        store.mark_mutated();
        Ok(())
    }
}

impl From<PlacementKey> for kitty::PlacementKey {
    fn from(k: PlacementKey) -> Self {
        Self {
            image_id: k.image_id,
            placement_id: kitty::PlacementId {
                tag: if k.tag == 0 {
                    kitty::PlacementTag::Internal
                } else {
                    kitty::PlacementTag::External
                },
                id: k.id,
            },
        }
    }
}
