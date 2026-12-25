//! Resolve Kitty images to viewport-relative draw data while the page list
//! and its tracked pins are borrowed. The resulting rectangles can cross
//! threads without carrying a pin. Mirrors the Kitty path in
//! `src/terminal/render.zig` at vt-1.1.0.

use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;

use super::image::Image;
use super::storage::{
    ImageStorage, Location, PARENT_CHAIN_LIMIT, PinIndex, Placement, PlacementKey, PlacementTag,
    Relative,
};
use super::{TerminalGeometry, unicode};
use crate::pagelist::{PageList, Pin};
use crate::point::Tag;

/// The first non-relative placement and total offset from its origin, in cells.
#[derive(Debug)]
pub struct ResolvedChain<'a> {
    pub root_key: PlacementKey,
    pub root: &'a Placement,
    pub horizontal_offset: i32,
    pub vertical_offset: i32,
}

impl ImageStorage {
    /// A replacement can deepen a previously valid chain. Skip it if the
    /// root is now out of reach or if an ancestor is missing.
    pub fn resolve_chain(&self, rel: Relative) -> Option<ResolvedChain<'_>> {
        let mut key = rel.parent;
        let mut dx = rel.horizontal_offset;
        let mut dy = rel.vertical_offset;
        for _ in 0..PARENT_CHAIN_LIMIT {
            let root = self.placements.get(&key)?;
            let Location::Relative(parent) = root.location else {
                return Some(ResolvedChain {
                    root_key: key,
                    root,
                    horizontal_offset: dx,
                    vertical_offset: dy,
                });
            };
            key = parent.parent;
            dx = dx.saturating_add(parent.horizontal_offset);
            dy = dy.saturating_add(parent.vertical_offset);
        }
        None
    }

    /// A placeholder can only show a virtual placement. An omitted ID
    /// selects the preferred virtual placement of this image deterministically.
    pub fn placeholder_target(
        &self,
        image_id: u32,
        placement_id: u32,
    ) -> Option<(PlacementKey, &Placement)> {
        if placement_id != 0 {
            let key = PlacementKey::external(image_id, placement_id);
            let p = self.placements.get(&key)?;
            return matches!(p.location, Location::Virtual).then_some((key, p));
        }
        self.placements
            .iter()
            .filter(|(key, p)| key.image_id == image_id && matches!(p.location, Location::Virtual))
            .map(|(&key, p)| (key, p))
            .reduce(|best, next| {
                if next.0.placement_id.preferred_over(best.0.placement_id) {
                    next
                } else {
                    best
                }
            })
    }
}

/// How a rectangle was positioned in the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum PlacementKind {
    Fixed,
    Relative,
    Virtual,
}

/// One resolved kitty placement, ready to draw: viewport-relative grid
/// position, per-cell pixel offset, source rectangle within the image, and
/// destination pixel size. Flat and `Pin`-free (see the module docs).
///
/// Field meanings mirror upstream `renderer.image.Placement` and the GPU-side
/// `Image` vertex struct: the renderer places the image starting at grid cell
/// (`grid_col`, `grid_row`), offset by (`cell_offset_x`, `cell_offset_y`)
/// pixels, sampling the source rectangle and scaling it to
/// (`dest_width`, `dest_height`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RenderImagePlacement {
    /// The image this placement draws (key into [`ImageStorage::image_by_id`]).
    pub image_id: u32,
    /// The client-supplied placement ID, or zero for an implicit ID.
    pub placement_id: u32,
    pub kind: PlacementKind,
    /// Changes when the displayed pixels change.
    pub image_generation: u64,
    pub z: i32,
    /// The unclipped rectangle in cells. Either coordinate can be negative.
    pub cols: u32,
    pub rows: u32,
    pub grid_col: i32,
    pub grid_row: i32,
    /// Pixel offset from the top-left of the grid cell.
    pub cell_offset_x: u32,
    pub cell_offset_y: u32,
    /// Source rectangle within the image, in pixels (already clamped to the
    /// image bounds; `0`-width/height source fields resolve to "the rest of
    /// the image").
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,
    /// Final on-screen size of the image in pixels.
    pub dest_width: u32,
    pub dest_height: u32,
}

/// Captured rows, including any overscan. Positions are relative to the
/// viewport, so `start` is non-positive and `end` is exclusive.
struct Window<'a> {
    pages: &'a PageList,
    top: Pin,
    bottom: Pin,
    start: i64,
    end: i64,
}

impl<'a> Window<'a> {
    fn new(
        pages: &'a PageList,
        rows: usize,
        offset: usize,
        above: usize,
        below: usize,
    ) -> Option<Self> {
        let history = pages.total_rows().checked_sub(rows)?;
        let offset = offset.min(history);
        let above = above.min(history - offset);
        let below = below.min(offset);
        let last = pages.get_bottom_right(Tag::Screen)?;
        // SAFETY: both walks stay in the borrowed list and are limited to
        // the number of rows between the viewport and each end.
        let bottom = unsafe { last.up(offset - below) }?;
        let top = unsafe { bottom.up(rows + above + below - 1) }?;
        Some(Self {
            pages,
            top,
            bottom,
            start: -(above as i64),
            end: (rows + below) as i64,
        })
    }

    /// Search outwards from the first captured page, visiting only pages
    /// whose pins could place at least one row in this window. Counting from
    /// the start of history instead would scale with scrollback per image.
    fn row(&self, pin: Pin, rows: u32, dy: i32) -> Option<i64> {
        if pin.garbage {
            return None;
        }
        let top = self.top.node;
        let base = self.start - i64::from(self.top.y());
        let y = i64::from(pin.y());
        if pin.node == top {
            return Some(base + y);
        }

        // SAFETY: top is a live node in self.pages. Follow only non-null
        // links from it, without dereferencing the caller's pin node.
        unsafe {
            let mut node = (*top).prev;
            let mut end = base;
            while !node.is_null() && end + i64::from(dy) + i64::from(rows) - 1 > self.start {
                end -= i64::from((*node).data.size.rows);
                if node == pin.node {
                    return Some(end + y);
                }
                node = (*node).prev;
            }
            let mut start = base + i64::from((*top).data.size.rows);
            node = (*top).next;
            while !node.is_null() && start + i64::from(dy) < self.end {
                if node == pin.node {
                    return Some(start + y);
                }
                start += i64::from((*node).data.size.rows);
                node = (*node).next;
            }
        }
        None
    }
}

/// Resolve the visible window, with zero offset meaning the live active area.
#[must_use]
pub fn resolve_placements(
    storage: &ImageStorage,
    pages: &PageList,
    geo: &TerminalGeometry,
    scrollback_offset: usize,
) -> Vec<RenderImagePlacement> {
    resolve_captured(storage, pages, geo, scrollback_offset, 0, 0)
}

/// Resolve placeholder runs in row order followed by fixed and relative
/// placements. Retain the full geometry of partially visible images, including
/// those extending into the captured overscan above and below the viewport.
#[must_use]
pub fn resolve_captured(
    storage: &ImageStorage,
    pages: &PageList,
    geo: &TerminalGeometry,
    scrollback_offset: usize,
    overscan_above: usize,
    overscan_below: usize,
) -> Vec<RenderImagePlacement> {
    let mut out = Vec::new();
    if storage.placements.is_empty()
        || geo.cols == 0
        || geo.rows == 0
        || geo.width_px < u32::from(geo.cols)
        || geo.height_px < u32::from(geo.rows)
    {
        return out;
    }
    let Some(win) = Window::new(
        pages,
        usize::from(geo.rows),
        scrollback_offset,
        overscan_above,
        overscan_below,
    ) else {
        return out;
    };
    let mut anchors = HashMap::new();
    if storage
        .placements
        .values()
        .any(|p| matches!(p.location, Location::Virtual))
    {
        resolve_virtual(storage, geo, &win, &mut anchors, &mut out);
    }

    let runs = out.len();
    let pins = PinIndex::new(win.pages, storage.placements.len());
    for (&key, placement) in &storage.placements {
        let chain = match placement.location {
            Location::Virtual => continue,
            Location::Pin(_) => ResolvedChain {
                root_key: key,
                root: placement,
                horizontal_offset: 0,
                vertical_offset: 0,
            },
            Location::Relative(rel) => {
                let Some(chain) = storage.resolve_chain(rel) else {
                    continue;
                };
                chain
            }
        };
        let Some(image) = storage.image_by_id(key.image_id) else {
            continue;
        };
        if image.render_data().is_none() {
            continue;
        }
        let (cols, rows) = placement.grid_size(image, geo);
        let (dest_width, dest_height) = placement.pixel_size(image, geo);
        if cols == 0 || rows == 0 || dest_width == 0 || dest_height == 0 {
            continue;
        }
        let (x, y) = match chain.root.location {
            Location::Pin(_) => {
                let Some(pin) = pins.get(chain.root) else {
                    continue;
                };
                let Some(y) = win.row(pin, rows, chain.vertical_offset) else {
                    continue;
                };
                (i64::from(pin.x()), y)
            }
            Location::Virtual => {
                let Some(&origin) = anchors.get(&chain.root_key) else {
                    continue;
                };
                origin
            }
            Location::Relative(_) => unreachable!("resolve_chain returns a non-relative root"),
        };
        let x = x + i64::from(chain.horizontal_offset);
        let y = y + i64::from(chain.vertical_offset);
        if x + i64::from(cols) <= 0
            || x >= i64::from(geo.cols)
            || y + i64::from(rows) <= win.start
            || y >= win.end
        {
            continue;
        }
        let (Ok(grid_col), Ok(grid_row)) = (i32::try_from(x), i32::try_from(y)) else {
            continue;
        };
        let source = placement.source_rect(image);
        let (cell_offset_x, cell_offset_y) = placement.cell_offset(geo);
        out.push(RenderImagePlacement {
            image_id: key.image_id,
            image_generation: image.generation,
            placement_id: match key.placement_id.tag {
                PlacementTag::External => key.placement_id.id,
                PlacementTag::Internal => 0,
            },
            kind: if matches!(placement.location, Location::Pin(_)) {
                PlacementKind::Fixed
            } else {
                PlacementKind::Relative
            },
            z: placement.z,
            cols,
            rows,
            grid_col,
            grid_row,
            cell_offset_x,
            cell_offset_y,
            source_x: source.x,
            source_y: source.y,
            source_width: source.width,
            source_height: source.height,
            dest_width,
            dest_height,
        });
    }
    // Preserve placeholder scan order. A new map seed or rehash must
    // not change the order of an otherwise identical placement list.
    out[runs..].sort_unstable();
    out
}

/// One image the terminal holds, resolved for a renderer: identity +
/// `generation` (the re-upload key) + decoded, `Arc`-shared RGBA pixels. Carried
/// through the snapshot boundary so the live-app render path can draw images
/// without a live `&Terminal` (R6 slice 5).
///
/// The RGBA is copied once (from the stored format) when the window is captured;
/// making [`Image`]'s stored data an `Arc<[u8]>` to share it copy-free is a
/// follow-up optimization (#19).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotKittyImage {
    pub id: u32,
    pub generation: u64,
    pub width: u32,
    pub height: u32,
    /// Decoded, tightly-packed RGBA (`width * height * 4` bytes).
    pub rgba: Arc<[u8]>,
}

/// Return visible placements and their decoded RGBA images, plus the full
/// list of live image IDs so offscreen textures stay cached.
#[must_use]
pub fn resolve_window(
    storage: &ImageStorage,
    pages: &PageList,
    geo: &TerminalGeometry,
    scrollback_offset: usize,
) -> (Vec<RenderImagePlacement>, Vec<SnapshotKittyImage>, Vec<u32>) {
    if !storage.enabled() {
        return (Vec::new(), Vec::new(), Vec::new());
    }
    let live_ids: Vec<u32> = storage.images.keys().copied().collect();
    let placements = resolve_placements(storage, pages, geo, scrollback_offset);

    // Decode only the images actually referenced by a visible placement — the
    // ones whose textures the renderer will upload this frame.
    let mut images: Vec<SnapshotKittyImage> = Vec::new();
    for p in &placements {
        if images.iter().any(|i| i.id == p.image_id) {
            continue;
        }
        if let Some(img) = storage.image_by_id(p.image_id) {
            images.push(SnapshotKittyImage {
                id: img.id,
                generation: img.generation,
                width: img.width,
                height: img.height,
                rgba: Arc::from(image_rgba(img)),
            });
        }
    }
    (placements, images, live_ids)
}

/// Return the displayed frame as tightly packed RGBA, borrowing an
/// already-RGBA image. Pending frames have no pixels.
#[must_use]
pub fn image_rgba(image: &Image) -> Cow<'_, [u8]> {
    super::pixel::rgba(image.format, image.render_data().unwrap_or_default())
}

fn resolve_virtual(
    storage: &ImageStorage,
    geo: &TerminalGeometry,
    win: &Window<'_>,
    anchors: &mut HashMap<PlacementKey, (i64, i64)>,
    out: &mut Vec<RenderImagePlacement>,
) {
    let cell_width = geo.width_px / u32::from(geo.cols);
    let cell_height = geo.height_px / u32::from(geo.rows);
    // SAFETY: both pins delimit live rows in win.pages for this iteration.
    let mut iter = unsafe { unicode::placement_iterator(win.top, Some(win.bottom)) };
    // SAFETY: the page list remains immutably borrowed throughout the walk.
    while let Some(run) = unsafe { iter.next() } {
        let Some((key, target)) = storage.placeholder_target(run.image_id, run.placement_id) else {
            continue;
        };
        let x = i64::from(run.pin.x());
        let Some(y) = win.row(run.pin, 1, 0) else {
            continue;
        };
        // The two minima can come from different runs. Even a pending
        // image or a run entirely in the letterbox can anchor children.
        let origin = anchors.entry(key).or_insert((x, y));
        origin.0 = origin.0.min(x);
        origin.1 = origin.1.min(y);
        let Some(image) = storage.image_by_id(run.image_id) else {
            continue;
        };
        if image.render_data().is_none() {
            continue;
        }
        let Ok(rp) = run.render_target(target, image, cell_width, cell_height) else {
            continue;
        };
        if rp.dest_width == 0 || rp.dest_height == 0 {
            continue;
        }
        let Ok(grid_row) = i32::try_from(y) else {
            continue;
        };
        out.push(RenderImagePlacement {
            image_id: run.image_id,
            image_generation: image.generation,
            placement_id: run.placement_id,
            kind: PlacementKind::Virtual,
            z: -1,
            cols: run.width,
            rows: 1,
            grid_col: i32::from(run.pin.x()),
            grid_row,
            cell_offset_x: rp.offset_x,
            cell_offset_y: rp.offset_y,
            source_x: rp.source_x,
            source_y: rp.source_y,
            source_width: rp.source_width,
            source_height: rp.source_height,
            dest_width: rp.dest_width,
            dest_height: rp.dest_height,
        });
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;

    use super::*;
    use crate::kitty::command;
    use crate::kitty::exec::execute;
    use crate::terminal::{Options, Terminal};

    fn geo_of(t: &Terminal) -> TerminalGeometry {
        TerminalGeometry {
            cols: t.cols,
            rows: t.rows,
            width_px: t.width_px,
            height_px: t.height_px,
        }
    }

    fn transmit_and_display(t: &mut Terminal, id: u32, w: u32, h: u32, extra: &str) {
        // f=32 (RGBA) direct transmit-and-display of a `w*h*4`-byte solid image.
        let rgba = [7u8, 8, 9, 255].repeat((w * h) as usize);
        let payload = base64::engine::general_purpose::STANDARD.encode(&rgba);
        let s = format!("a=T,f=32,t=d,i={id},s={w},v={h}{extra};{payload}");
        let cmd = command::Parser::parse_string(s.as_bytes()).expect("parse");
        execute(t, &cmd).expect("display response");
    }

    fn terminal() -> Terminal {
        let mut t = Terminal::new(Options {
            cols: 10,
            rows: 5,
            ..Default::default()
        })
        .unwrap();
        t.width_px = 100;
        t.height_px = 50;
        t
    }

    #[test]
    fn captured_fixed_placements_have_stable_order() {
        let mut t = terminal();
        for id in (1..=40).rev() {
            transmit_and_display(&mut t, id, 1, 1, ",C=1");
        }
        let s = t.screen();
        let placements = resolve_captured(&s.kitty_images, &s.pages, &geo_of(&t), 0, 0, 0);
        assert!(placements.iter().map(|p| p.image_id).eq(1..=40));
    }

    fn key(id: u32) -> PlacementKey {
        PlacementKey::external(1, id)
    }

    fn relative(parent: u32, horizontal_offset: i32, vertical_offset: i32) -> Relative {
        Relative {
            parent: key(parent),
            horizontal_offset,
            vertical_offset,
        }
    }

    fn place(t: &mut Terminal, id: u32, placement: Placement) {
        let screen = t.screen_mut();
        screen
            .kitty_images
            .add_placement(&mut screen.pages, 1, id, placement)
            .unwrap();
    }

    #[test]
    fn resolve_chain_accumulates_offsets_to_pin_root() {
        let mut t = terminal();
        transmit_and_display(&mut t, 1, 1, 1, ",p=1");
        place(
            &mut t,
            2,
            Placement::new(Location::Relative(relative(1, 2, 1))),
        );
        let storage = &t.screen().kitty_images;
        let chain = storage.resolve_chain(relative(2, -1, 4)).unwrap();
        assert_eq!(chain.root_key, key(1));
        assert!(matches!(chain.root.location, Location::Pin(_)));
        assert_eq!((chain.horizontal_offset, chain.vertical_offset), (1, 5));
        assert_eq!(
            storage
                .resolve_chain(relative(2, i32::MAX, 0))
                .unwrap()
                .horizontal_offset,
            i32::MAX
        );
        assert!(storage.resolve_chain(relative(7, 0, 0)).is_none());
    }

    #[test]
    fn resolve_chain_finds_virtual_root() {
        let mut t = terminal();
        transmit_and_display(&mut t, 1, 1, 1, ",p=1,U=1,c=1,r=1");
        let storage = &t.screen().kitty_images;
        let chain = storage.resolve_chain(relative(1, 1, 0)).unwrap();
        assert_eq!(chain.root_key, key(1));
        assert!(matches!(chain.root.location, Location::Virtual));
        assert_eq!((chain.horizontal_offset, chain.vertical_offset), (1, 0));
    }

    #[test]
    fn placeholder_target_lookup() {
        let mut t = terminal();
        transmit_and_display(&mut t, 1, 1, 1, ",p=7");
        place(&mut t, 5, Placement::new(Location::Virtual));
        let storage = &t.screen().kitty_images;
        assert_eq!(storage.placeholder_target(1, 5).unwrap().0, key(5));
        assert_eq!(storage.placeholder_target(1, 0).unwrap().0, key(5));
        assert!(storage.placeholder_target(1, 9).is_none());
        assert!(storage.placeholder_target(2, 0).is_none());
        assert!(storage.placeholder_target(1, 7).is_none());
        place(&mut t, 0, Placement::new(Location::Virtual));
        place(&mut t, 3, Placement::new(Location::Virtual));
        assert_eq!(
            t.screen().kitty_images.placeholder_target(1, 0).unwrap().0,
            key(3)
        );
    }

    #[test]
    fn virtual_anchor_uses_minimum_column_and_row_of_captured_runs() {
        let mut t = terminal();
        t.modes.set(crate::modes::Mode::GraphemeCluster, true);
        transmit_and_display(&mut t, 1, 10, 10, ",p=1,U=1,c=2,r=2");
        t.set_attribute(crate::sgr::Attribute::Fg256(1));
        t.set_attribute(crate::sgr::Attribute::UnderlineColor256(1));
        t.screen_mut().cursor_absolute(3, 1);
        t.print_string("\u{10EEEE}\u{0305}\u{0305}");
        t.screen_mut().cursor_absolute(1, 2);
        t.print_string("\u{10EEEE}\u{030D}\u{0305}");

        place(
            &mut t,
            2,
            Placement {
                columns: 1,
                rows: 1,
                z: 5,
                ..Placement::new(Location::Relative(relative(1, 1, 2)))
            },
        );
        let screen = t.screen();
        let placements = resolve_placements(&screen.kitty_images, &screen.pages, &geo_of(&t), 0);
        assert_eq!(placements.len(), 3);
        assert_eq!(placements[0].kind, PlacementKind::Virtual);
        assert_eq!(placements[1].kind, PlacementKind::Virtual);
        let p = placements[2];
        assert_eq!(p.kind, PlacementKind::Relative);
        assert_eq!((p.placement_id, p.z), (2, 5));
        assert_eq!((p.grid_col, p.grid_row), (2, 3));
        assert_eq!((p.cols, p.rows), (1, 1));
    }

    #[test]
    fn virtual_anchor_in_overscan() {
        let mut t = terminal();
        t.modes.set(crate::modes::Mode::GraphemeCluster, true);
        transmit_and_display(&mut t, 1, 10, 10, ",p=1,U=1,c=1,r=1");
        place(
            &mut t,
            2,
            Placement::new(Location::Relative(relative(1, 1, 2))),
        );
        t.set_attribute(crate::sgr::Attribute::Fg256(1));
        t.screen_mut().cursor_absolute(3, 0);
        t.print_string("\u{10EEEE}\u{0305}\u{0305}");
        t.set_cursor_pos(5, 1);
        t.index();
        let screen = t.screen();
        let storage = &screen.kitty_images;
        assert!(resolve_placements(storage, &screen.pages, &geo_of(&t), 0).is_empty());
        let visible = resolve_captured(storage, &screen.pages, &geo_of(&t), 0, 1, 0);
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].kind, PlacementKind::Virtual);
        assert_eq!(visible[0].placement_id, 0);
        assert_eq!(visible[0].grid_row, -1);
        assert_eq!(visible[1].kind, PlacementKind::Relative);
        assert_eq!((visible[1].grid_col, visible[1].grid_row), (4, 1));
    }

    #[test]
    fn snapshot_uses_current_animation_frame_and_omits_pending_pixels() {
        use crate::kitty::animation::{Animation, Frame};
        let mut t = terminal();
        transmit_and_display(&mut t, 1, 1, 1, "");
        let geo = geo_of(&t);
        let screen = t.screen_mut();
        let storage = &mut screen.kitty_images;
        storage.images.get_mut(&1).unwrap().animation = Some(Box::new(Animation {
            frames: vec![Frame {
                data: vec![20, 30, 40, 255],
                ..Default::default()
            }],
            current_index: 1,
            ..Default::default()
        }));
        let (placements, images, _) = resolve_window(storage, &screen.pages, &geo, 0);
        assert_eq!(&*images[0].rgba, &[20, 30, 40, 255]);
        assert_eq!(placements[0].image_generation, images[0].generation);
        let anim = storage
            .images
            .get_mut(&1)
            .unwrap()
            .animation
            .as_mut()
            .unwrap();
        anim.frames[0] = Frame {
            pending_len: 4,
            ..Default::default()
        };
        let (placements, images, live) = resolve_window(storage, &screen.pages, &geo, 0);
        assert!(placements.is_empty());
        assert!(images.is_empty());
        assert_eq!(live, [1]);
    }

    #[test]
    fn relative_placement_partly_left_of_viewport_keeps_full_size() {
        let mut t = terminal();
        transmit_and_display(&mut t, 1, 1, 1, ",p=1");
        for (id, dx) in [(2, -1), (3, -2), (4, i32::MAX)] {
            place(
                &mut t,
                id,
                Placement {
                    columns: 2,
                    rows: 1,
                    ..Placement::new(Location::Relative(relative(1, dx, 0)))
                },
            );
        }
        let screen = t.screen();
        let placements = resolve_placements(&screen.kitty_images, &screen.pages, &geo_of(&t), 0);
        assert_eq!(placements.len(), 2);
        let p = placements.iter().find(|p| p.placement_id == 2).unwrap();
        assert_eq!((p.grid_col, p.grid_row, p.dest_width), (-1, 0, 20));
    }

    #[test]
    fn pending_parent_still_anchors_visible_child() {
        let mut t = terminal();
        transmit_and_display(&mut t, 1, 1, 1, ",p=1");
        transmit_and_display(&mut t, 2, 1, 1, ",p=2");
        let screen = t.screen_mut();
        let storage = &mut screen.kitty_images;
        let image = storage.images.get_mut(&1).unwrap();
        image.pending_len = Some(image.data.len());
        image.data.clear();
        storage
            .add_placement(
                &mut screen.pages,
                2,
                2,
                Placement::new(Location::Relative(relative(1, 1, 1))),
            )
            .unwrap();
        let screen = t.screen();
        let (placements, images, live) =
            resolve_window(&screen.kitty_images, &screen.pages, &geo_of(&t), 0);
        assert_eq!(live.len(), 2);
        assert_eq!(images.len(), 1);
        assert_eq!(images[0].id, 2);
        assert_eq!(placements.len(), 1);
        assert_eq!((placements[0].grid_col, placements[0].grid_row), (1, 1));
    }

    #[test]
    fn resolves_native_pin_placement_at_cursor() {
        let mut t = Terminal::new(Options {
            cols: 10,
            rows: 4,
            ..Default::default()
        })
        .unwrap();
        t.width_px = 80;
        t.height_px = 64;

        // Cursor starts at home (0,0); native-size (no c/r) 3×2 image.
        transmit_and_display(&mut t, 1, 3, 2, "");

        let screen = t.screen();
        let placements = resolve_placements(&screen.kitty_images, &screen.pages, &geo_of(&t), 0);
        assert_eq!(placements.len(), 1);
        let p = placements[0];
        assert_eq!(p.image_id, 1);
        assert_eq!((p.grid_col, p.grid_row), (0, 0));
        // Native size (columns/rows unset): dest == image size.
        assert_eq!((p.dest_width, p.dest_height), (3, 2));
        // Full-image source (0 fields resolve to the whole image).
        assert_eq!(
            (p.source_x, p.source_y, p.source_width, p.source_height),
            (0, 0, 3, 2)
        );
    }

    #[test]
    fn resolves_scaled_placement_dest_size() {
        let mut t = Terminal::new(Options {
            cols: 10,
            rows: 6,
            ..Default::default()
        })
        .unwrap();
        // 8px cells (80/10, 48/6).
        t.width_px = 80;
        t.height_px = 48;

        // 2×2 image scaled to c=4,r=3 cells → dest = (4*8, 3*8) = (32, 24).
        transmit_and_display(&mut t, 1, 2, 2, ",c=4,r=3");

        let screen = t.screen();
        let placements = resolve_placements(&screen.kitty_images, &screen.pages, &geo_of(&t), 0);
        assert_eq!(placements.len(), 1);
        assert_eq!(
            (placements[0].dest_width, placements[0].dest_height),
            (32, 24)
        );
    }

    #[test]
    fn relative_offsets_reach_across_page_boundaries() {
        let mut pages = PageList::init(80, 5, None);
        // Put exactly one viewport on the second page.
        while !pages.grow() {}
        pages.grow_rows(4);
        let offset = pages.total_rows() - 5;
        let top = pages.get_top_left(Tag::Screen);
        let bottom = pages.get_bottom_right(Tag::Screen).unwrap();
        assert_ne!(top.node, bottom.node);

        let live = Window::new(&pages, 5, 0, 0, 0).unwrap();
        assert_eq!(live.row(top, 1, 0), None);
        assert_eq!(live.row(top, 1, offset as i32), Some(-(offset as i64)));
        assert_eq!(live.row(top, offset as u32 + 1, 0), Some(-(offset as i64)));

        let history = Window::new(&pages, 5, offset, 0, 0).unwrap();
        assert_eq!(history.row(bottom, 1, 0), None);
        assert_eq!(
            history.row(bottom, 1, -(offset as i32)),
            Some(offset as i64 + 4)
        );
    }

    /// R6 slice 2: an image scrolled into history is culled in the live view,
    /// clips its top (negative `grid_row`) when the window edge falls inside it,
    /// sits at row 0 when scrolled fully back, and is culled once fully above.
    #[test]
    fn scrolled_placement_clips_top_and_culls() {
        use crate::stream::{Stream, TerminalHandler};

        let mut t = Terminal::new(Options {
            cols: 10,
            rows: 4,
            ..Default::default()
        })
        .unwrap();
        t.width_px = 80; // 8px cells
        t.height_px = 32; // 4 rows × 8px

        // Display a 3-cell-tall image (c=3,r=3) at home (screen rows 0..=2), then
        // push it into scrollback with plenty of newlines.
        let rgba = [3u8, 3, 3, 255].repeat(4); // 2×2 RGBA
        let payload = base64::engine::general_purpose::STANDARD.encode(&rgba);
        let mut stream = Stream::new(TerminalHandler::new(t));
        stream.feed(b"\x1b[H");
        stream.feed(format!("\x1b_Ga=T,f=32,t=d,i=1,s=2,v=2,c=3,r=3;{payload}\x1b\\").as_bytes());
        for _ in 0..12 {
            stream.feed(b"scroll\r\n");
        }
        let t = stream.handler.terminal;

        let geo = geo_of(&t);
        let screen = t.screen();
        let rows = usize::from(t.rows);
        let total = screen.pages.total_rows();
        let scrollback_len = total - rows;
        assert!(scrollback_len >= 3, "need enough scrollback for the test");
        let res = |off: usize| resolve_placements(&screen.kitty_images, &screen.pages, &geo, off);

        // Live view: the image is far above the window → culled.
        assert!(
            res(0).is_empty(),
            "scrolled-away image is culled in the live view"
        );

        // Scrolled fully to the top: window top row is screen row 0, so the image
        // sits at grid_row 0, fully visible.
        let top = res(scrollback_len);
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].grid_row, 0);
        assert_eq!(top[0].grid_col, 0);

        // One row down: the window top falls on the image's second row, so its
        // first row is clipped above the window → grid_row = -1 (rows 1..=2 show).
        let mid = res(scrollback_len - 1);
        assert_eq!(mid.len(), 1);
        assert_eq!(mid[0].grid_row, -1);

        // Overscan includes the last row of the image, still measured from
        // the viewport rather than from the first captured row.
        let overscan = resolve_captured(
            &screen.kitty_images,
            &screen.pages,
            &geo,
            scrollback_len - 3,
            1,
            0,
        );
        assert_eq!(overscan.len(), 1);
        assert_eq!(overscan[0].grid_row, -3);

        // Three rows down: the whole image (rows 0..=2) is above the window → culled.
        assert!(
            res(scrollback_len - 3).is_empty(),
            "image entirely above the window is culled"
        );
    }

    #[test]
    fn no_placements_when_storage_empty() {
        let t = Terminal::new(Options {
            cols: 8,
            rows: 4,
            ..Default::default()
        })
        .unwrap();
        let screen = t.screen();
        let placements = resolve_placements(&screen.kitty_images, &screen.pages, &geo_of(&t), 0);
        assert!(placements.is_empty());
    }

    #[test]
    fn image_rgba_expands_rgb_to_rgba() {
        // A 1×2 RGB image → 2 pixels, each gaining an opaque alpha byte.
        let mut t = Terminal::new(Options {
            cols: 4,
            rows: 4,
            ..Default::default()
        })
        .unwrap();
        let rgb = [10u8, 20, 30, 40, 50, 60]; // 2 px RGB
        let payload = base64::engine::general_purpose::STANDARD.encode(rgb);
        let s = format!("a=t,f=24,t=d,i=1,s=1,v=2;{payload}");
        let cmd = command::Parser::parse_string(s.as_bytes()).expect("parse");
        execute(&mut t, &cmd).expect("transmit response");

        let img = t.screen().kitty_images.image_by_id(1).expect("image");
        assert_eq!(
            &*image_rgba(img),
            &[10, 20, 30, 255, 40, 50, 60, 255],
            "RGB should expand to opaque RGBA"
        );
    }
}
