//! Ports of the `render.zig` image tests. Upstream's tests of its own caches ("placeholders: only
//! dirty rows are resolved again", "fixed: viewport scroll does not rebuild roots", the marker
//! checks in "fixed: region scroll …" and "fixed: rowIndexOfPin …") have no counterpart here: this
//! module doesn't have those caches. "placeholders: runs" is covered by `kitty/unicode.rs`.

use super::*;
use crate::csi::EraseDisplay;
use crate::kitty::command::Format;
use crate::kitty::storage::{PlacementId, PlacementTag, Relative};
use crate::kitty::{Image, Placement, PlacementKey};
use crate::modes::Mode;
use crate::page::size::CellCountInt;
use crate::point::Point;
use crate::render::RenderState;
use crate::sgr::Attribute;
use crate::terminal::{Options, ScrollViewport, SwitchScreenMode, Terminal};

/// A placeholder cell for the first row and column of an image.
const FIRST_CELL: &str = "\u{10EEEE}\u{0305}\u{0305}";

fn terminal(cols: CellCountInt, rows: CellCountInt) -> Terminal {
    let mut t = Terminal::new(Options {
        cols,
        rows,
        max_scrollback: usize::MAX,
        ..Default::default()
    });
    t.width_px = u32::from(cols) * 10;
    t.height_px = u32::from(rows) * 10;
    t.modes.set(Mode::GraphemeCluster, true);
    t
}

/// Store image 1, which is `size` by `size` pixels.
fn add_image(t: &mut Terminal, size: u32) {
    let s = t.screen_mut();
    let image = Image {
        id: 1,
        width: size,
        height: size,
        format: Format::Rgb,
        data: vec![0; (size * size * 3) as usize],
        ..Default::default()
    };
    s.kitty_images.add_image(&mut s.pages, image).unwrap();
}

/// Place image 1.
fn place(t: &mut Terminal, id: u32, columns: u32, rows: u32, location: Location) {
    let placement = Placement {
        columns,
        rows,
        ..Placement::new(location)
    };
    add_placement(t, id, placement);
}

fn add_placement(t: &mut Terminal, id: u32, placement: Placement) {
    let s = t.screen_mut();
    s.kitty_images
        .add_placement(&mut s.pages, 1, id, placement)
        .unwrap();
}

fn pin_at(t: &mut Terminal, x: CellCountInt, y: u32) -> Location {
    let pages = &mut t.screen_mut().pages;
    let pin = pages.pin(Point::active(x, y)).unwrap();
    Location::Pin(pages.track_pin(pin))
}

/// Place image 1 at a cell of the active area.
fn place_fixed(t: &mut Terminal, id: u32, x: CellCountInt, y: u32, columns: u32, rows: u32) {
    let location = pin_at(t, x, y);
    place(t, id, columns, rows, location);
}

fn key(id: u32) -> PlacementKey {
    PlacementKey {
        image_id: 1,
        placement_id: PlacementId {
            tag: PlacementTag::External,
            id,
        },
    }
}

fn relative(parent: u32, horizontal_offset: i32, vertical_offset: i32) -> Location {
    Location::Relative(Relative {
        parent: key(parent),
        horizontal_offset,
        vertical_offset,
    })
}

/// Print placeholder cells of image 1.
fn placeholders(t: &mut Terminal, placement: u8, x: CellCountInt, y: CellCountInt, text: &str) {
    t.set_attribute(Attribute::Fg256(1));
    t.set_attribute(Attribute::UnderlineColor256(placement));
    t.screen_mut().cursor_absolute(x, y);
    t.print_string(text);
    t.set_attribute(Attribute::Unset);
}

/// Scroll up by `n` rows from the bottom row.
fn scroll(t: &mut Terminal, n: usize) {
    t.set_cursor_pos(usize::from(t.rows), 1);
    for _ in 0..n {
        t.index();
    }
}

fn page_rows(t: &Terminal) -> usize {
    // SAFETY: the first page is live.
    unsafe {
        usize::from(
            (*t.screen().pages.get_top_left(Tag::Screen).node)
                .data
                .capacity
                .rows,
        )
    }
}

fn state(t: &mut Terminal) -> RenderState {
    let mut state = RenderState::new();
    state.update(t);
    state
}

fn all(state: &RenderState) -> Vec<ImagePlacement> {
    state.image_placement_iterator().copied().collect()
}

#[track_caller]
fn only(state: &RenderState) -> ImagePlacement {
    let all = all(state);
    assert_eq!(all.len(), 1, "{all:?}");
    all[0]
}

fn kind_and_id(p: &ImagePlacement) -> (KittyPlacementKind, u32) {
    let ImageProtocol::Kitty { kind, placement_id } = p.protocol;
    (kind, placement_id)
}

#[track_caller]
fn by_id(state: &RenderState, id: u32) -> ImagePlacement {
    let mut found = all(state);
    found.retain(|p| kind_and_id(p).1 == id);
    assert_eq!(found.len(), 1, "{found:?}");
    found[0]
}

use KittyPlacementKind::{Fixed, Relative as RelativeKind, Virtual};

#[test]
fn layer_boundaries() {
    let half = i32::MIN / 2;
    assert_eq!(ImageLayer::from_z(half - 1), ImageLayer::BelowBackground);
    assert_eq!(ImageLayer::from_z(half), ImageLayer::BelowText);
    assert_eq!(ImageLayer::from_z(-1), ImageLayer::BelowText);
    assert_eq!(ImageLayer::from_z(0), ImageLayer::AboveText);
}

// "placeholders: resolved virtual placements"
#[test]
fn virtual_placements() {
    let mut t = terminal(10, 5);
    add_image(&mut t, 10);
    place(&mut t, 1, 2, 2, Location::Virtual);
    placeholders(&mut t, 1, 3, 1, "\u{10EEEE}\u{0305}\u{0305}\u{10EEEE}");
    placeholders(&mut t, 1, 3, 2, "\u{10EEEE}\u{030D}\u{0305}\u{10EEEE}");

    let state = state(&mut t);
    let image_generation = t.screen().kitty_images.image_by_id(1).unwrap().generation;
    let expected = [0, 1].map(|y| ImagePlacement {
        protocol: ImageProtocol::Kitty {
            kind: Virtual,
            placement_id: 1,
        },
        image_id: 1,
        image_generation,
        layer: ImageLayer::BelowText,
        z: -1,
        x: 3,
        y: y + 1,
        cols: 2,
        rows: 1,
        offset_x: 0,
        offset_y: 0,
        width: 20,
        height: 10,
        source_x: 0,
        source_y: y as u32 * 5,
        source_width: 10,
        source_height: 5,
    });
    assert_eq!(all(&state), expected);
}

// The visible parts of "placeholders: only dirty rows are resolved again".
#[test]
fn cell_size_change_updates_virtual_placements() {
    let mut t = terminal(10, 5);
    add_image(&mut t, 10);
    place(&mut t, 1, 2, 2, Location::Virtual);
    placeholders(&mut t, 1, 0, 0, "\u{10EEEE}\u{0305}\u{0305}\u{10EEEE}");
    let mut state = state(&mut t);
    assert_eq!((only(&state).width, only(&state).offset_x), (20, 0));

    // With wider cells, the image is centered in the placement grid.
    t.width_px = 200;
    state.update(&mut t);
    assert_eq!((only(&state).width, only(&state).offset_x), (20, 10));
}

// "placeholders: relative placement rooted at a virtual placement"
#[test]
fn relative_to_virtual() {
    let mut t = terminal(10, 5);
    add_image(&mut t, 10);
    place(&mut t, 1, 2, 2, Location::Virtual);
    // Children start from the smallest column and row, (1, 1), though no cell is there.
    placeholders(&mut t, 1, 3, 1, FIRST_CELL);
    placeholders(&mut t, 1, 1, 2, "\u{10EEEE}\u{030D}\u{0305}");
    let placement = Placement {
        columns: 1,
        rows: 1,
        z: 5,
        ..Placement::new(relative(1, 1, 2))
    };
    add_placement(&mut t, 2, placement);

    let mut state = state(&mut t);
    let found = all(&state);
    let kinds: Vec<_> = found.iter().map(kind_and_id).collect();
    assert_eq!(kinds, [(Virtual, 1), (Virtual, 1), (RelativeKind, 2)]);
    let child = found[2];
    assert_eq!((child.image_id, child.layer), (1, ImageLayer::AboveText));
    assert_eq!((child.x, child.y, child.z), (2, 3, 5));
    assert_eq!((child.cols, child.rows), (1, 1));
    assert_eq!((child.width, child.height), (10, 10));

    // A new placeholder further left moves the child, though the storage didn't change.
    placeholders(&mut t, 1, 0, 3, FIRST_CELL);
    state.update(&mut t);
    assert_eq!(all(&state).len(), 4);
    assert_eq!((by_id(&state, 2).x, by_id(&state, 2).y), (1, 3));

    // Without placeholder cells in the viewport the child isn't drawn.
    t.erase_display(EraseDisplay::Complete, false);
    state.update(&mut t);
    assert_eq!(all(&state), []);
}

// "placeholders: relative rooted at a virtual placement in an overscan row"
#[test]
fn relative_to_virtual_in_overscan() {
    let mut t = terminal(10, 5);
    add_image(&mut t, 1);
    place(&mut t, 1, 1, 1, Location::Virtual);
    place(&mut t, 2, 1, 1, relative(1, 1, 2));
    placeholders(&mut t, 1, 3, 0, FIRST_CELL);
    scroll(&mut t, 1);

    let mut state = RenderState::new();
    state.overscan_request.above = 1;
    state.update(&mut t);
    assert_eq!(state.overscan.above, 1);
    let found = all(&state);
    assert_eq!(found.len(), 2);
    assert_eq!((kind_and_id(&found[0]), found[0].y), ((Virtual, 1), -1));
    assert_eq!(kind_and_id(&found[1]), (RelativeKind, 2));
    assert_eq!((found[1].x, found[1].y), (4, 1));
}

// "fixed: pin placement in viewport"
#[test]
fn fixed_in_viewport() {
    let mut t = terminal(10, 10);
    add_image(&mut t, 1);
    let placement = Placement {
        columns: 3,
        rows: 2,
        x_offset: 4,
        y_offset: 3,
        z: -5,
        ..Placement::new(pin_at(&mut t, 2, 1))
    };
    add_placement(&mut t, 7, placement);

    let p = only(&state(&mut t));
    let storage = &t.screen().kitty_images;
    let image = storage.image_by_id(1).unwrap();
    let stored = &storage.placements[&key(7)];
    let geo = TerminalGeometry::new(10, 10, 100, 100);
    let source = stored.source_rect(image);
    assert_eq!(kind_and_id(&p), (Fixed, 7));
    assert_eq!((p.image_id, p.image_generation), (1, image.generation));
    assert_eq!((p.x, p.y), (2, 1));
    assert_eq!((p.cols, p.rows), (3, 2));
    assert_eq!((p.offset_x, p.offset_y), (4, 3));
    assert_eq!((p.width, p.height), stored.pixel_size(image, &geo));
    assert_eq!((p.source_x, p.source_y), (source.x, source.y));
    let source_size = (source.width, source.height);
    assert_eq!((p.source_width, p.source_height), source_size);
    assert_eq!((p.z, p.layer), (-5, ImageLayer::BelowText));
}

// "fixed: scrolled partially above the viewport"
#[test]
fn fixed_partially_above_viewport() {
    let mut t = terminal(10, 5);
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 1, 0, 2, 3);
    let mut state = RenderState::new();
    state.overscan_request.above = 1;
    state.update(&mut t);
    assert_eq!((only(&state).x, only(&state).y), (1, 0));

    // The top row is now above the one overscan row, and it is still reported whole.
    scroll(&mut t, 2);
    state.update(&mut t);
    assert_eq!(state.overscan.above, 1);
    let p = only(&state);
    assert_eq!((p.x, p.y, p.cols, p.rows), (1, -2, 2, 3));
    assert_eq!((p.width, p.height), (20, 30));

    // Scrolling the viewport up a row moves it back down.
    t.scroll_viewport(ScrollViewport::Delta(-1));
    state.update(&mut t);
    assert_eq!((only(&state).y, only(&state).height), (-1, 30));

    // Three lines up, only the overscan row shows it.
    t.scroll_viewport(ScrollViewport::Bottom);
    t.index();
    state.update(&mut t);
    assert_eq!(only(&state).y, -3);

    // Four lines up, it doesn't reach the captured rows.
    t.index();
    state.update(&mut t);
    assert_eq!(all(&state), []);
}

// "fixed: pin on a page above the captured rows"
#[test]
fn fixed_on_page_above() {
    let mut t = terminal(10, 5);
    let distance = page_rows(&t) + 6;
    add_image(&mut t, 1);
    // One is tall enough to reach the viewport's second row; the other ends just above it.
    place_fixed(&mut t, 1, 1, 0, 1, distance as u32 + 2);
    place_fixed(&mut t, 2, 1, 0, 1, distance as u32);
    scroll(&mut t, distance);
    let p = only(&state(&mut t));
    assert_eq!(kind_and_id(&p).1, 1);
    assert_eq!((p.x, p.y), (1, -(distance as i32)));
    assert_eq!(p.rows, distance as u32 + 2);
}

// "fixed: region scroll moves the placement without a generation change" and
// "placements_generation: changes on a region scroll that moves a fixed placement", with the child
// from "fixed: relative moves with its parent on a region scroll"
#[test]
#[ignore = "needs `scrollMarginsBegin` in `Terminal::index`"]
fn region_scroll_moves_placements() {
    let mut t = terminal(10, 6);
    t.switch_screen_mode(SwitchScreenMode::M1049, true);
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 2, 3, 1, 1);
    place(&mut t, 2, 1, 1, relative(1, 1, 1));
    let mut state = state(&mut t);
    assert_eq!((by_id(&state, 1).y, by_id(&state, 2).y), (3, 4));
    let placements_generation = state.image_placements_generation();

    let generation = t.screen().kitty_images.generation;
    t.set_top_and_bottom_margin(2, 5);
    t.set_cursor_pos(5, 1);
    t.index();
    assert_eq!(t.screen().kitty_images.generation, generation);
    state.update(&mut t);
    assert_eq!((by_id(&state, 1).x, by_id(&state, 1).y), (2, 2));
    assert_eq!((by_id(&state, 2).x, by_id(&state, 2).y), (3, 3));
    assert_ne!(state.image_placements_generation(), placements_generation);
}

// "fixed: garbage pin is skipped" and "fixed: relative to a parent with a garbage pin is not drawn"
#[test]
fn garbage_pin_is_not_drawn() {
    let mut t = terminal(10, 5);
    let distance = page_rows(&t) + 6;
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 0, 0, 1, distance as u32 + 2);
    place(&mut t, 2, 1, 1, relative(1, 0, distance as i32 + 1));
    scroll(&mut t, distance);
    let mut state = state(&mut t);
    assert_eq!(by_id(&state, 1).y, -(distance as i32));
    assert_eq!(by_id(&state, 2).y, 1);

    // Pruning the first page leaves the placements in the storage.
    let generation = t.screen().kitty_images.generation;
    t.screen_mut().pages.set_max_lines(Some(1));
    // `Terminal.setScrollbackMaxLines` does both.
    t.screen_mut().kitty_images.mark_dirty();
    let storage = &t.screen().kitty_images;
    assert_eq!(storage.generation, generation);
    assert_eq!(storage.placements.len(), 2);
    state.update(&mut t);
    assert_eq!(all(&state), []);
}

// "fixed: screen switch rebuilds roots"
#[test]
fn screen_switch() {
    let mut t = terminal(10, 5);
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 3, 2, 1, 1);
    let mut state = state(&mut t);
    assert_eq!(only(&state).x, 3);
    t.switch_screen_mode(SwitchScreenMode::M1049, true);
    state.update(&mut t);
    assert_eq!(all(&state), []);
    t.switch_screen_mode(SwitchScreenMode::M1049, false);
    state.update(&mut t);
    assert_eq!((only(&state).x, only(&state).y), (3, 2));
}

// "fixed: relative child at parent plus positive offsets", "fixed: relative child with negative
// offsets" and "fixed: relative chain two levels deep"
#[test]
fn relative_offsets() {
    let mut t = terminal(10, 10);
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 2, 1, 1, 1);
    place(&mut t, 2, 2, 3, relative(1, 3, 2));
    place(&mut t, 3, 2, 2, relative(1, -3, -2));
    place(&mut t, 4, 1, 1, relative(2, 2, 1));
    let state = state(&mut t);

    let parent = by_id(&state, 1);
    assert_eq!((kind_and_id(&parent).0, parent.x, parent.y), (Fixed, 2, 1));
    let child = by_id(&state, 2);
    assert_eq!(kind_and_id(&child).0, RelativeKind);
    assert_eq!((child.x, child.y, child.cols, child.rows), (5, 3, 2, 3));
    assert_eq!((child.width, child.height), (20, 30));
    // Reported whole, though its top-left cell is outside the screen.
    let child = by_id(&state, 3);
    assert_eq!((child.x, child.y, child.cols, child.rows), (-1, -1, 2, 2));
    let grandchild = by_id(&state, 4);
    assert_eq!((grandchild.x, grandchild.y), (7, 4));
}

// "fixed: relative to a parent above the captured rows"
#[test]
fn relative_to_parent_above() {
    let mut t = terminal(10, 5);
    let distance = page_rows(&t) + 6;
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 1, 0, 1, 1);
    place(&mut t, 2, 1, 1, relative(1, 2, distance as i32 + 1));
    scroll(&mut t, distance);
    let p = only(&state(&mut t));
    assert_eq!((kind_and_id(&p), p.x, p.y), ((RelativeKind, 2), 3, 1));
}

// "fixed: relative to a parent below the captured rows"
#[test]
fn relative_to_parent_below() {
    let mut t = terminal(10, 5);
    let lines = page_rows(&t) + 10;
    scroll(&mut t, lines);
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 1, 0, 1, 1);
    // The child is on the second row of the scrollback.
    place(&mut t, 2, 1, 1, relative(1, 1, 1 - lines as i32));
    t.scroll_viewport(ScrollViewport::Top);
    let p = only(&state(&mut t));
    assert_eq!((kind_and_id(&p), p.x, p.y), ((RelativeKind, 2), 2, 1));
}

// "fixed: relative with a broken chain is not drawn"
#[test]
fn relative_with_broken_chain() {
    let mut t = terminal(10, 5);
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 1, 1, 1, 1);
    place(&mut t, 2, 1, 1, relative(99, 1, 1));
    assert_eq!(kind_and_id(&only(&state(&mut t))).1, 1);
}

/// A fixed placement at (0, 4), and a virtual one with a placeholder cell at (3, 1).
fn generation_scene() -> Terminal {
    let mut t = terminal(10, 5);
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 0, 4, 1, 1);
    place(&mut t, 2, 1, 1, Location::Virtual);
    placeholders(&mut t, 2, 3, 1, FIRST_CELL);
    t
}

fn mark_dirty(t: &mut Terminal, y: u32) {
    // SAFETY: the pin is live.
    unsafe {
        t.screen()
            .pages
            .pin(Point::active(0, y))
            .unwrap()
            .mark_dirty()
    };
}

// "placements_generation: zero without images"
#[test]
fn generation_is_zero_without_images() {
    let mut t = terminal(10, 5);
    t.print_string("hello");
    let mut state = state(&mut t);
    assert_eq!(state.image_placements_generation(), 0);
    t.print_string("world");
    state.update(&mut t);
    assert_eq!(state.image_placements_generation(), 0);
}

// "placements_generation: stable on a quiet update" and "stable across a dirty row that has no
// placeholders while virtual runs exist elsewhere"
#[test]
fn generation_is_stable() {
    let mut t = generation_scene();
    place(&mut t, 3, 1, 1, relative(2, 1, 1));
    let mut state = state(&mut t);
    assert_eq!(all(&state).len(), 3);
    let generation = state.image_placements_generation();
    assert_ne!(generation, 0);

    state.update(&mut t);
    assert_eq!(state.image_placements_generation(), generation);

    state.clean();
    mark_dirty(&mut t, 3);
    state.update(&mut t);
    assert!(state.row_data[3].dirty);
    assert!(!state.row_data[1].dirty);
    assert_eq!(state.image_placements_generation(), generation);
    assert_eq!(all(&state).len(), 3);
}

// "fixed: dirty row with only fixed placements skips the slow path" and "placements_generation:
// stable across a dirty row with only fixed placements"
#[test]
fn dirty_row_with_only_fixed_placements_skips_the_work() {
    let mut t = terminal(10, 5);
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 0, 1, 1, 1);
    let mut state = state(&mut t);
    let generation = state.image_placements_generation();

    // Finding the placements again would drop the marker.
    const MARKER: u32 = 12345;
    state.images.placements[0].width = MARKER;
    state.clean();
    mark_dirty(&mut t, 3);
    state.update(&mut t);
    assert!(state.row_data[3].dirty);
    assert_eq!(only(&state).width, MARKER);
    assert_eq!(state.image_placements_generation(), generation);
}

// "placements_generation: changes when a placeholder row is overwritten with text" and "changes when
// a placeholder run is added"
#[test]
fn generation_changes_with_placeholders() {
    let mut t = generation_scene();
    let mut state = state(&mut t);
    let first = state.image_placements_generation();
    placeholders(&mut t, 2, 5, 2, FIRST_CELL);
    state.update(&mut t);
    let second = state.image_placements_generation();
    assert_ne!(second, first);
    assert_eq!(all(&state).len(), 3);

    for (x, y) in [(5, 2), (3, 1)] {
        t.screen_mut().cursor_absolute(x, y);
        t.print_string("x");
    }
    state.update(&mut t);
    assert_ne!(state.image_placements_generation(), second);
    assert_eq!(kind_and_id(&only(&state)).0, Fixed);
}

// "placements_generation: changes on viewport scroll with a fixed placement"
#[test]
fn generation_changes_on_viewport_scroll() {
    let mut t = terminal(10, 5);
    add_image(&mut t, 1);
    place_fixed(&mut t, 1, 0, 2, 1, 2);
    scroll(&mut t, 3);
    let mut state = state(&mut t);
    assert_eq!(only(&state).y, -1);
    let generation = state.image_placements_generation();

    t.scroll_viewport(ScrollViewport::Delta(-2));
    state.update(&mut t);
    assert_eq!(only(&state).y, 1);
    let scrolled = state.image_placements_generation();
    assert_ne!(scrolled, generation);
    state.update(&mut t);
    assert_eq!(state.image_placements_generation(), scrolled);
}

// "placements_generation: changes on a storage mutation", except that upstream also counts a
// mutation that leaves every placement the same.
#[test]
fn generation_changes_on_storage_mutation() {
    let mut t = generation_scene();
    let mut state = state(&mut t);
    let before = state.image_placements_generation();
    place_fixed(&mut t, 4, 5, 0, 1, 1);
    state.update(&mut t);
    let added = state.image_placements_generation();
    assert_ne!(added, before);
    assert_eq!(all(&state).len(), 3);

    let s = t.screen_mut();
    let delete = crate::kitty::command::Delete::Id {
        delete: false,
        image_id: 1,
        placement_id: 4,
    };
    let geo = TerminalGeometry::new(10, 5, 100, 50);
    s.kitty_images.delete(&mut s.pages, &geo, (0, 0), delete);
    state.update(&mut t);
    assert_ne!(state.image_placements_generation(), added);
    assert_eq!(all(&state).len(), 2);
}
