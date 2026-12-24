//! State that a program cannot ask for directly, read from both engines through 1.1 snapshots.
//!
//! Examples are tab stops, the saved cursor, margins, character sets, saved modes and everything
//! on the screen that is not showing. The reference writes a snapshot, the Rust decoder reads it,
//! and the Rust engine fills in the same structure.

use std::fmt::Write as _;

use qwertty_term_vt::snapshot_format::State as Snapshot;

use crate::state::{Aspect, State};

/// Record the `settings` and `screens` aspects.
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
    header.tabstops.clear();
    header.current_modes = 0;
    header.saved_modes = 0;
    header.default_modes = 0;
    header.pwd.clear();
    header.title.clear();
    let mut lines = format!("{header:#?}");
    // The colors have their own aspect.
    if let Some(start) = lines.find("\n    palette:") {
        lines.truncate(start);
    }
    settings.push_str(&lines);
    state.set(Aspect::Settings, settings);

    let mut screens = String::new();
    for screen in snapshot.screens {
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
}
