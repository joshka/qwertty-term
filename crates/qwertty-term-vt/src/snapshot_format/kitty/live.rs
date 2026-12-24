//! Map live image pins to wire page ordinals.
use std::collections::HashMap;

use super::*;
use crate::kitty::{
    self,
    command::{self, Compression, CursorMovement, Format, Quiet},
};
use crate::pagelist::Direction;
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
        let mut pages = screen
            .pages
            .page_iterator(Direction::RightDown, Point::screen(0, 0), None);
        let mut ordinals = HashMap::new();
        // SAFETY: the shared screen keeps the iterator's nodes and all
        // tracked pin allocations live throughout this immutable walk.
        while let Some(chunk) = unsafe { pages.next() } {
            ordinals.insert(chunk.node, ordinals.len());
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
