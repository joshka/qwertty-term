//! The image placements a [`RenderState`](super::RenderState) reports. Port of the public image
//! types in `render.zig`.

#[cfg(test)]
mod tests;

use super::Overscan;
use crate::kitty::render::{PlacementKind, RenderImagePlacement, resolve_captured};
use crate::kitty::{Location, TerminalGeometry};
use crate::pagelist::Pin;
use crate::point::Tag;
use crate::screen::Screen;

/// The layer an image is drawn in. Port of `RenderState.ImageLayer`.
///
/// Draw in this order: images below backgrounds, cell backgrounds, images below text, text, images
/// above text. Within a layer, draw the lowest z-index first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ImageLayer {
    /// Below the cell background colors.
    BelowBackground,
    /// Above the cell background colors and below the text.
    BelowText,
    /// Above the text.
    AboveText,
}

impl ImageLayer {
    /// The layer for a Kitty graphics z-index. Port of `RenderState.imageLayerFromZ`.
    pub fn from_z(z: i32) -> ImageLayer {
        if z < i32::MIN / 2 {
            ImageLayer::BelowBackground
        } else if z < 0 {
            ImageLayer::BelowText
        } else {
            ImageLayer::AboveText
        }
    }
}

/// How a Kitty placement gets its position. Port of `render.zig` `Kitty.Placement.Kind`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KittyPlacementKind {
    /// Placed at the cursor.
    Fixed,
    /// Placed relative to another placement.
    Relative,
    /// One run of Unicode placeholder cells of a virtual placement.
    Virtual,
}

/// The protocol an image came from, with what only applies to it. Port of
/// `RenderState.ImagePlacement.Protocol`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageProtocol {
    /// The Kitty graphics protocol.
    Kitty {
        kind: KittyPlacementKind,
        /// The placement ID, or 0 when the program gave none.
        placement_id: u32,
    },
}

/// One rectangle of an image to draw. Port of `RenderState.ImagePlacement`.
///
/// Take the `source_*` rectangle of the image and draw it `width` by `height` pixels in size at
/// `x * cell_width + offset_x`, `y * cell_height + offset_y`, relative to the top left of the
/// viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImagePlacement {
    pub protocol: ImageProtocol,
    /// Only unique within one protocol.
    pub image_id: u32,
    /// Changes whenever the image's pixels change, so it works as a texture cache key.
    pub image_generation: u64,
    pub layer: ImageLayer,
    pub z: i32,
    /// The top-left cell, relative to the viewport. Either can be negative.
    pub x: i32,
    pub y: i32,
    /// The size in cells.
    pub cols: u32,
    pub rows: u32,
    /// Where the image starts within the top-left cell, in pixels.
    pub offset_x: u32,
    pub offset_y: u32,
    /// The size to draw at, in pixels.
    pub width: u32,
    pub height: u32,
    /// The part of the image to draw, in image pixels.
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,
}

impl ImagePlacement {
    fn from_kitty(p: &RenderImagePlacement) -> ImagePlacement {
        ImagePlacement {
            protocol: ImageProtocol::Kitty {
                kind: match p.kind {
                    PlacementKind::Fixed => KittyPlacementKind::Fixed,
                    PlacementKind::Relative => KittyPlacementKind::Relative,
                    PlacementKind::Virtual => KittyPlacementKind::Virtual,
                },
                placement_id: p.placement_id,
            },
            image_id: p.image_id,
            image_generation: p.image_generation,
            layer: ImageLayer::from_z(p.z),
            z: p.z,
            x: p.grid_col,
            y: p.grid_row,
            cols: p.cols,
            rows: p.rows,
            offset_x: p.cell_offset_x,
            offset_y: p.cell_offset_y,
            width: p.dest_width,
            height: p.dest_height,
            source_x: p.source_x,
            source_y: p.source_y,
            source_width: p.source_width,
            source_height: p.source_height,
        }
    }
}

/// The placements found by the last update. Port of `render.zig` `Kitty.Data`.
///
/// Upstream caches the parts of a placement that don't depend on its position. This finds every
/// placement again when any of them may have changed, which is still never on a frame that only
/// changes text, unless the text can hold placeholders.
#[derive(Debug, Clone, Default)]
pub(super) struct State {
    pub(super) placements: Vec<ImagePlacement>,
    /// Changes whenever `placements` does, and when it may have.
    pub(super) generation: u64,
    seen: Option<Seen>,
    /// The storage generation, pixel size and grid size that decided what the runs of placeholder
    /// cells draw.
    runs_seen: Option<(u64, [u32; 2], [u16; 2])>,
}

/// What the placements were found from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Seen {
    storage_generation: u64,
    storage_dirty: u64,
    width_px: u32,
    height_px: u32,
}

impl State {
    /// Find the placements again if they may have changed. `redraw` and `any_dirty` say whether
    /// every row or some rows were rebuilt. Port of `Kitty.update`.
    ///
    /// The generation also changes when runs of placeholder cells may draw something else, even
    /// if they still draw nothing: `runs_changed` says whether a rebuilt row has or had one, and
    /// `has_runs` whether any row has one now.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn update(
        &mut self,
        screen: &Screen,
        geo: &TerminalGeometry,
        viewport: Pin,
        overscan: Overscan,
        redraw: bool,
        any_dirty: bool,
        runs_changed: bool,
        has_runs: impl FnOnce() -> bool,
    ) {
        let storage = &screen.kitty_images;
        let runs_seen = Some((
            storage.generation,
            [geo.width_px, geo.height_px],
            [geo.cols, geo.rows],
        ));
        let look_up_again = self.runs_seen != runs_seen;
        self.runs_seen = runs_seen;
        let runs_changed = runs_changed || (look_up_again && has_runs());
        if runs_changed {
            self.generation += 1;
        }

        if storage.placements.is_empty() {
            self.seen = None;
            if !self.placements.is_empty() {
                self.placements.clear();
                self.generation += u64::from(!runs_changed);
            }
            return;
        }

        // No two storages share a generation, so this also notices a switch to the other screen.
        // Resizing the terminal always redraws.
        let seen = Some(Seen {
            storage_generation: storage.generation,
            storage_dirty: storage.dirty,
            width_px: geo.width_px,
            height_px: geo.height_px,
        });
        let has_virtual = || {
            let mut placements = storage.placements.values();
            placements.any(|p| matches!(p.location, Location::Virtual))
        };
        if !redraw && self.seen == seen && !(any_dirty && has_virtual()) {
            return;
        }
        self.seen = seen;

        let pages = &screen.pages;
        let top = pages
            .point_from_pin(Tag::Screen, viewport)
            .expect("the viewport is on the screen")
            .coord()
            .y as usize;
        let history = pages.total_rows() - usize::from(geo.rows);
        let found = resolve_captured(
            storage,
            pages,
            geo,
            history - top,
            overscan.above.into(),
            overscan.below.into(),
        );
        let found = found.iter().map(ImagePlacement::from_kitty);
        if !self.placements.iter().copied().eq(found.clone()) {
            self.placements.clear();
            self.placements.extend(found);
            self.generation += u64::from(!runs_changed);
        }
    }
}
