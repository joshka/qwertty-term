//! Kitty graphics protocol (src/terminal/kitty/graphics*.zig, vt-1.1.0).
//!
//! [`command`] parses APC payloads and encodes responses. [`exec`] applies
//! commands to the active screen, including chunked transfers, queries,
//! cursor movement and quiet mode. [`image`] loads bounded image data.
//! PNG decoding and access to non-direct transmission media are opt-in.
//!
//! [`storage`] owns the images, placements, tracked pins and byte budget.
//! [`animation`] updates the displayed frame on an embedder-supplied clock.
//! [`render`] resolves fixed, relative and [`unicode`] placeholder placements
//! into owned draw data while the screen's page list is available.

pub mod animation;
pub mod clipboard;
pub mod command;
pub mod exec;
pub mod image;
mod pixel;
pub mod render;
pub mod storage;
pub mod unicode;

pub use command::{Command, Parser as CommandParser, Response};
pub use exec::{execute, execute_with};
pub use image::{Image, LoadingImage, Rect};
pub use render::{
    RenderImagePlacement, SnapshotKittyImage, image_rgba, resolve_placements, resolve_window,
};
pub use storage::{
    AddImageError, ImageStorage, Location, Placement, PlacementId, PlacementKey, PlacementTag,
    next_generation,
};
pub use unicode::{PlacementIterator, RenderPlacement, RenderPlacementError};

use crate::page::size::CellCountInt;

/// Cell and pixel dimensions shared by placement and rendering calculations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalGeometry {
    /// Active-area columns.
    pub cols: CellCountInt,
    /// Active-area rows.
    pub rows: CellCountInt,
    /// Screen width in pixels.
    pub width_px: u32,
    /// Screen height in pixels.
    pub height_px: u32,
}

impl TerminalGeometry {
    pub fn new(cols: CellCountInt, rows: CellCountInt, width_px: u32, height_px: u32) -> Self {
        Self {
            cols,
            rows,
            width_px,
            height_px,
        }
    }
}

/// The scope of log messages from here, except those of the unscoped logger.
const LOG_SCOPE: &str = "kitty_gfx";
