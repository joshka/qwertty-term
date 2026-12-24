//! State that a program cannot ask for directly, read from both engines through 1.1 snapshots.
//!
//! Examples are tab stops, the saved cursor, margins, character sets, saved modes and everything
//! on the screen that is not showing. The reference writes a snapshot, the Rust decoder reads it,
//! and the Rust engine fills in the same structure.

use std::fmt::Write as _;

use qwertty_term_vt::snapshot_format::State as Snapshot;
use qwertty_term_vt::snapshot_format::kitty::Storage;

use crate::ratchet::{FNV_START, fnv};
use crate::state::{Aspect, State};

/// Goes before the image placements in [`Aspect::ImageStorage`], which name pages.
pub(crate) const PLACEMENTS: &str = "\nplacements by page: ";

/// Record the `settings`, `screens` and `image-storage` aspects.
///
/// What other aspects already cover is left out, so that one cause does not show up twice.
pub(crate) fn record(snapshot: Snapshot, state: &mut State) {
    let mut header = snapshot.header;
    let tabs: Vec<_> = header
        .tabstops
        .iter()
        .enumerate()
        .filter_map(|(x, set)| set.then_some(x))
        .collect();
    let mut settings = format!("tabs {tabs:?}\n");
    let _ = writeln!(settings, "saved modes {:#x}", header.saved_modes);
    let _ = writeln!(settings, "default modes {:#x}", header.default_modes);
    // The current colors have their own aspect, but not the defaults or which entries changed.
    let palette = fnv(FNV_START, format!("{:?}", header.palette).as_bytes());
    let _ = writeln!(settings, "palette and defaults {palette:#x}");
    header.tabstops.clear();
    header.current_modes = 0;
    header.saved_modes = 0;
    header.default_modes = 0;
    header.pwd.clear();
    header.title.clear();
    let mut lines = format!("{header:#?}");
    if let Some(start) = lines.find("\n    palette:") {
        lines.truncate(start);
    }
    settings.push_str(&lines);
    state.set(Aspect::Settings, settings);

    let mut screens = String::new();
    let mut images = String::new();
    for screen in snapshot.screens {
        if let Some(storage) = screen.graphics.state() {
            let mut storage = without_pixels(storage.clone());
            let placements = std::mem::take(&mut storage.placements);
            let history = std::mem::take(&mut storage.history);
            let _ = write!(images, "{storage:#?}{PLACEMENTS}");
            let _ = writeln!(images, "{placements:#?} {history:#?}");
        }
        let mut fields = screen.header;
        fields.page_count = 0;
        let showing = fields.key == header.active;
        if showing {
            fields.cursor_x = 0;
            fields.cursor_y = 0;
            fields.pending_wrap = false;
            fields.cursor_pen = Default::default();
            fields.history_rows = 0;
        }
        let _ = writeln!(screens, "{fields:#?}");
        if !showing {
            for (y, row) in screen.rows.iter().enumerate() {
                let _ = writeln!(screens, "{y}: {row:?}");
            }
        }
    }
    state.set(Aspect::Screens, screens);
    state.set(Aspect::ImageStorage, images);
}

/// Replace pixels with a hash, which is shorter to print.
fn without_pixels(mut storage: Storage) -> Storage {
    let hash = |data: &mut Vec<u8>| *data = fnv(FNV_START, data).to_be_bytes().to_vec();
    for image in &mut storage.images {
        let frames = image.animation.iter_mut().flat_map(|a| &mut a.frames);
        let pixels = std::iter::once(&mut image.pixels).chain(frames.map(|f| &mut f.pixels));
        pixels.filter_map(|p| p.data.as_mut()).for_each(hash);
    }
    if let Some(loading) = &mut storage.loading {
        hash(&mut loading.data);
    }
    storage
}
