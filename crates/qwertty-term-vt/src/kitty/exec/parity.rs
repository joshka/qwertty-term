//! Execution cases from Kitty graphics_exec.zig at vt-1.1.0 (58deb5fb9).
//! Use the wire parser so the checks cover both protocol replies and screen state.

use super::execute;
use crate::kitty::command::{
    Command, Control, CursorMovement, CursorMovementDefault, Display, Format, Parser, Quiet,
    Response,
};
use crate::kitty::{Location, PlacementKey, TerminalGeometry};
use crate::point::Tag;
use crate::terminal::{Options, Terminal};

fn term() -> Terminal {
    Terminal::new(Options {
        cols: 5,
        rows: 5,
        ..Options::default()
    })
    .unwrap()
}

#[track_caller]
fn send(t: &mut Terminal, input: &str) -> Option<Response> {
    let cmd = Parser::parse_string(input.as_bytes()).unwrap();
    execute(t, &cmd)
}

#[track_caller]
fn ok(t: &mut Terminal, input: &str) -> Response {
    let response = send(t, input).expect("missing response");
    assert!(response.ok(), "{input}: {response:?}");
    response
}

#[track_caller]
fn error(t: &mut Terminal, input: &str, message: &str) -> Response {
    let response = send(t, input).expect("missing error response");
    assert_eq!(response.message, message, "{input}");
    response
}

#[track_caller]
fn silent(t: &mut Terminal, input: &str) {
    assert_eq!(send(t, input), None, "{input}");
}

const BLACK: &str = "a=t,f=24,s=1,v=1,i=1;AAAA";
const SECOND: &str = "a=t,f=24,s=1,v=1,i=2;AAAA";
const CHUNK: &str = "a=t,f=24,s=1,v=2,i=1,m=1;AAAA";
const DISPLAY: &str = "a=T,t=d,f=24,i=1,s=1,v=2,C=1;////////";
const PUT: &str = "a=p,i=1,p=1,C=1";
const CHILD: &str = "a=p,i=1,p=2,P=1,Q=1";

#[test]
fn query_validates_image_data() {
    let mut t = term();
    let r = error(&mut t, "a=q,f=24,s=1,v=1,i=31;AAA=", "EINVAL: invalid data");
    assert_eq!(r.id, 31);
    assert!(t.screen().kitty_images.images.is_empty());
}

#[test]
fn valid_query_does_not_replace_or_store_image() {
    let mut t = term();
    ok(&mut t, "a=t,f=24,s=1,v=1,i=31;/wAA");
    ok(&mut t, "a=q,f=24,s=1,v=1,i=31;AAAA");
    let images = &t.screen().kitty_images.images;
    assert_eq!(images.len(), 1);
    assert_eq!(images[&31].data, [255, 0, 0]);
}

#[test]
fn image_id_and_number_are_mutually_exclusive_for_every_action() {
    let mut t = term();
    for input in [
        "a=q,f=24,s=1,v=1,i=1,I=2,p=3;AAAA",
        "a=t,f=24,s=1,v=1,i=1,I=2,p=3;AAAA",
        "a=T,f=24,s=1,v=1,i=1,I=2,p=3;AAAA",
        "a=p,i=1,I=2,p=3",
        "a=d,d=a,i=1,I=2,p=3",
        "a=f,i=1,I=2,p=3;AAAA",
        "a=a,i=1,I=2,p=3",
        "a=c,i=1,I=2,p=3",
    ] {
        let r = error(
            &mut t,
            input,
            "EINVAL: image ID and number are mutually exclusive",
        );
        assert_eq!(
            r.encode(),
            "\x1b_Gi=1,I=2,p=3;EINVAL: image ID and number are mutually exclusive\x1b\\"
        );
    }
    assert!(t.screen().kitty_images.images.is_empty());
    assert!(t.screen().kitty_images.placements.is_empty());
}

#[test]
fn conflicting_identifiers_are_rejected_before_mutation() {
    let mut t = term();
    ok(&mut t, "a=t,f=24,s=1,v=1,i=1;/wAA");
    // Bypass parsing to exercise validation for programmatically built commands.
    let cmd = Command {
        control: Control::Display(Display {
            image_id: 1,
            image_number: 2,
            placement_id: 7,
            cursor_movement: CursorMovementDefault(CursorMovement::None),
            ..Display::default()
        }),
        quiet: Quiet::No,
        data: Vec::new(),
    };
    let r = execute(&mut t, &cmd).unwrap();
    assert!(!r.ok());
    assert_eq!((r.id, r.image_number, r.placement_id), (1, 2, 7));
    assert!(t.screen().kitty_images.placements.is_empty());
    ok(&mut t, "a=p,i=1,p=7,C=1");
    assert!(!send(&mut t, "a=d,d=i,i=1,I=2,p=7").unwrap().ok());
    assert!(
        t.screen()
            .kitty_images
            .placements
            .contains_key(&PlacementKey::external(1, 7))
    );
    silent(&mut t, "a=d,d=i,i=1,I=2,p=7,q=2");
    assert!(
        t.screen()
            .kitty_images
            .placements
            .contains_key(&PlacementKey::external(1, 7))
    );
}

#[test]
fn chunked_success_response_uses_initial_identifiers() {
    let mut t = term();
    silent(&mut t, "a=t,f=24,s=1,v=2,I=93,p=7,m=1;AAAA");
    assert_eq!(
        ok(&mut t, "m=0;AAAA").encode(),
        "\x1b_Gi=1,I=93,p=7;OK\x1b\\"
    );
}

#[test]
fn chunked_error_response_uses_initial_identifiers() {
    let mut t = term();
    silent(&mut t, "a=t,f=24,s=1,v=1,i=41,p=7,m=1;AA==");
    let r = error(&mut t, "m=0;AA==", "EINVAL: invalid data");
    assert_eq!((r.id, r.placement_id), (41, 7));
}

#[test]
fn delete_aborts_chunked_image_load() {
    let mut t = term();
    silent(&mut t, CHUNK);
    assert!(t.screen().kitty_loading.is_some());
    silent(&mut t, "a=d");
    assert!(t.screen().kitty_loading.is_none());
    silent(&mut t, CHUNK);
    ok(&mut t, "m=0;AAAA");
    assert_eq!(t.screen().kitty_images.images[&1].data.len(), 6);
}

fn limited() -> Terminal {
    let mut t = term();
    t.set_kitty_graphics_size_limit(8);
    t
}

#[test]
fn chunked_load_past_the_storage_limit_is_abandoned() {
    let mut t = limited();
    silent(&mut t, "a=t,f=24,s=1,v=3,i=1,m=1;AAAA");
    silent(&mut t, "m=1;AAAA");
    assert_eq!(t.screen().kitty_loading.as_ref().unwrap().data.len(), 6);
    assert_eq!(error(&mut t, "m=1;AAAA", "ENOMEM: out of memory").id, 1);
    assert!(t.screen().kitty_loading.is_none());
    assert!(t.screen().kitty_images.images.is_empty());
}

#[test]
fn chunked_animation_frame_past_the_storage_limit_is_abandoned() {
    let mut t = limited();
    ok(&mut t, BLACK);
    silent(&mut t, "a=f,f=24,s=1,v=1,i=1,m=1;AAAA");
    assert!(t.screen().kitty_loading.is_some());
    assert_eq!(
        error(&mut t, "m=1;AAAAAAAAAAAA", "ENOMEM: out of memory").id,
        1
    );
    assert!(t.screen().kitty_loading.is_none());
    assert!(t.screen().kitty_images.images.contains_key(&1));
}

#[test]
fn first_chunk_past_the_storage_limit_is_rejected() {
    let mut t = limited();
    error(
        &mut t,
        "a=t,f=24,s=1,v=3,i=1,m=1;AAAAAAAAAAAA",
        "ENOMEM: out of memory",
    );
    assert!(t.screen().kitty_loading.is_none());
    assert!(t.screen().kitty_images.images.is_empty());
}

#[test]
fn first_animation_frame_chunk_past_the_storage_limit_is_rejected() {
    let mut t = limited();
    ok(&mut t, BLACK);
    error(
        &mut t,
        "a=f,f=24,s=1,v=1,i=1,m=1;AAAAAAAAAAAA",
        "ENOMEM: out of memory",
    );
    assert!(t.screen().kitty_loading.is_none());
    assert!(t.screen().kitty_images.images.contains_key(&1));
}

#[test]
fn replacing_chunked_load_past_the_storage_limit_is_abandoned() {
    let mut t = limited();
    ok(&mut t, BLACK);
    silent(&mut t, "a=t,f=24,s=1,v=3,i=1,m=1;AAAA");
    assert!(t.screen().kitty_images.images.contains_key(&1));
    error(&mut t, "m=1;AAAAAAAA", "ENOMEM: out of memory");
    assert!(t.screen().kitty_loading.is_none());
    assert!(t.screen().kitty_images.images.is_empty());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn non_direct_transmission_abandons_chunked_image_load() {
    use base64::Engine;
    const FILE: &str = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/src/kitty/testdata/image-rgb-none-20x15-2147483647-raw.data"
    );
    let mut t = term();
    t.screen_mut().kitty_images.image_limits.file = true;
    silent(&mut t, CHUNK);
    assert!(t.screen().kitty_loading.is_some());
    let payload = base64::engine::general_purpose::STANDARD.encode(FILE);
    let r = ok(&mut t, &format!("a=t,t=f,f=24,s=20,v=15,i=2;{payload}"));
    assert_eq!(r.id, 2);
    assert!(t.screen().kitty_loading.is_none());
    assert!(!t.screen().kitty_images.images.contains_key(&1));
    assert_eq!(
        t.screen().kitty_images.images[&2].data,
        std::fs::read(FILE).unwrap()
    );
}

#[test]
fn uppercase_id_delete_preserves_image_when_placement_does_not_match() {
    let mut t = term();
    ok(&mut t, BLACK);
    silent(&mut t, "a=d,d=I,i=1,p=7");
    assert!(t.screen().kitty_images.images.contains_key(&1));
}

#[test]
fn retransmit_same_id_removes_existing_placements() {
    let mut t = term();
    let tracked = t.screen().pages.count_tracked_pins();
    ok(&mut t, DISPLAY);
    ok(&mut t, "a=p,i=1,C=1");
    ok(&mut t, "a=p,i=1,p=7,C=1");
    assert_eq!(t.screen().kitty_images.placements.len(), 3);
    assert_eq!(t.screen().pages.count_tracked_pins(), tracked + 3);
    ok(&mut t, "a=t,t=d,f=24,i=1,s=1,v=2;AAAAAAAA");
    assert!(t.screen().kitty_images.placements.is_empty());
    assert_eq!(t.screen().pages.count_tracked_pins(), tracked);
    ok(&mut t, DISPLAY);
    ok(&mut t, "a=T,t=d,f=24,i=1,s=1,v=2,C=1;AAAAAAAA");
    assert_eq!(t.screen().kitty_images.placements.len(), 1);
    assert_eq!(t.screen().pages.count_tracked_pins(), tracked + 1);
}

#[test]
fn chunked_retransmit_same_id_keeps_image_until_it_ends() {
    // Completing, failing to decode and aborting must all release the old pin.
    for (end, len) in [
        ("m=0;AAAAAAAAAAAA", Some(12)),
        ("m=0;AA==", None),
        ("a=d,d=I,i=2", None),
    ] {
        let mut t = term();
        let tracked = t.screen().pages.count_tracked_pins();
        ok(&mut t, DISPLAY);
        let generation = t.screen().kitty_images.generation;
        silent(&mut t, "a=t,t=d,f=24,i=1,s=1,v=4,m=1;AAAA");
        assert!(t.screen().kitty_loading.is_some());
        let storage = &t.screen().kitty_images;
        assert_eq!(storage.images[&1].data.len(), 6);
        assert_eq!(storage.placements.len(), 1);
        assert_eq!(storage.generation, generation);
        let _ = send(&mut t, end);
        assert!(t.screen().kitty_loading.is_none());
        assert!(t.screen().kitty_images.placements.is_empty());
        assert_eq!(t.screen().pages.count_tracked_pins(), tracked);
        assert_eq!(
            t.screen().kitty_images.image_by_id(1).map(|i| i.data.len()),
            len,
            "{end}"
        );
    }
}

// Exercise #327 with an existing image. Even without debug assertions, an
// early display would create a second placement that draws the old pixels.
#[test]
fn intermediate_chunks_do_not_display_the_image_being_replaced() {
    let mut t = term();
    ok(&mut t, "a=T,f=24,s=1,v=1,t=d,i=1,C=1,p=7;/wAA");
    let generation = t.screen().kitty_images.generation;

    for chunk in ["a=T,f=24,s=3,v=1,t=d,i=1,m=1,C=1,p=8;AAEC", "m=1;AwQF"] {
        silent(&mut t, chunk);
        let storage = &t.screen().kitty_images;
        assert_eq!(storage.generation, generation);
        assert_eq!(storage.images[&1].data, [255, 0, 0]);
        assert_eq!(storage.placements.len(), 1);
        assert!(
            storage
                .placements
                .contains_key(&PlacementKey::external(1, 7))
        );
    }
    assert_eq!(ok(&mut t, "m=0;BgcI").encode(), "\x1b_Gi=1,p=8;OK\x1b\\");
    let storage = &t.screen().kitty_images;
    assert_ne!(storage.generation, generation);
    assert_eq!(storage.images[&1].data, [0, 1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(storage.placements.len(), 1);
    assert!(
        storage
            .placements
            .contains_key(&PlacementKey::external(1, 8))
    );
}

#[test]
fn display_clamps_cell_offsets() {
    let mut t = term();
    t.width_px = 50;
    t.height_px = 100;
    ok(
        &mut t,
        "a=T,t=d,f=24,i=1,s=1,v=1,c=2,r=1,X=99,Y=99,C=1;AAAA",
    );
    let storage = &t.screen().kitty_images;
    let p = storage.placements.values().next().unwrap();
    assert_eq!((p.x_offset, p.y_offset), (9, 19));
    assert_eq!(
        p.pixel_size(&storage.images[&1], &TerminalGeometry::new(5, 5, 50, 100)),
        (11, 1)
    );
}

#[test]
fn placement_bounds_cursor_movement_for_untrusted_dimensions() {
    let mut t = term();
    ok(
        &mut t,
        "a=T,t=d,f=24,i=1,s=1,v=1,c=4294967295,r=4294967295;////",
    );
    assert_eq!(t.screen().kitty_images.placements.len(), 1);
    // Four rows to the bottom plus at most one full screen of history.
    assert_eq!(t.screen().pages.total_rows(), 10);
}

#[test]
fn placement_moves_cursor_past_a_tall_image() {
    let mut t = term();
    ok(&mut t, "a=t,t=d,f=24,i=1,s=1,v=1;////");
    ok(&mut t, "a=p,i=1,p=1,c=5,r=8");
    ok(&mut t, "a=p,i=1,p=2,C=1");
    let row = |id| {
        let Location::Pin(pin) =
            t.screen().kitty_images.placements[&PlacementKey::external(1, id)].location
        else {
            panic!("expected a pinned placement")
        };
        // SAFETY: both placements are live and tracked by this screen's page list.
        t.screen()
            .pages
            .point_from_pin(Tag::Screen, unsafe { *pin })
            .unwrap()
            .coord
            .y
    };
    assert_eq!(row(1) + 8, row(2));
}

#[test]
fn unknown_format_responds_with_einval() {
    let mut t = term();
    let r = error(
        &mut t,
        "a=t,f=42,t=d,i=31,s=1,v=1;AAAA",
        "EINVAL: unsupported format",
    );
    assert_eq!(r.id, 31);
    assert!(t.screen().kitty_images.images.is_empty());
}

#[test]
fn unknown_format_on_query_responds_with_einval() {
    let mut t = term();
    let r = error(
        &mut t,
        "a=q,f=42,t=d,i=31,s=1,v=1;AAAA",
        "EINVAL: unsupported format",
    );
    assert_eq!(r.id, 31);
}

#[test]
fn zero_format_is_rgba() {
    let mut t = term();
    ok(&mut t, "a=t,f=0,t=d,i=1,s=1,v=2,c=10,r=1;///////////");
    assert_eq!(t.screen().kitty_images.images[&1].format, Format::Rgba);
}

#[test]
fn unknown_format_with_q_3_has_no_response() {
    silent(&mut term(), "a=t,f=42,t=d,i=31,q=3,s=1,v=1;AAAA");
}

#[test]
fn out_of_range_display_keys_are_tolerated() {
    let mut t = term();
    assert_eq!(ok(&mut t, "a=T,f=24,t=d,i=31,s=1,v=1,C=2,U=2;AAAA").id, 31);
    let p = t.screen().kitty_images.placements.values().next().unwrap();
    assert!(matches!(p.location, Location::Virtual));
}

#[test]
fn number_based_transmission_assigns_smallest_free_id() {
    let mut t = term();
    let r = ok(&mut t, "a=t,f=24,s=1,v=1,I=42;/wAA");
    assert_eq!((r.id, r.image_number), (1, 42));
    ok(&mut t, "a=t,f=24,s=1,v=1,i=2;/wAA");
    assert_eq!(ok(&mut t, "a=t,f=24,s=1,v=1,I=43;/wAA").id, 3);
    silent(&mut t, "a=d,d=I,i=1");
    assert_eq!(ok(&mut t, "a=t,f=24,s=1,v=1,I=44;/wAA").id, 1);
    let images = &t.screen().kitty_images.images;
    assert_eq!(images.len(), 3);
    assert_eq!([1, 2, 3].map(|id| images[&id].number), [44, 0, 43]);
}

fn with_client_image() -> Terminal {
    let mut t = term();
    ok(&mut t, "a=t,f=24,s=1,v=1,i=2147483647;/wAA");
    ok(&mut t, "a=p,i=2147483647,C=1");
    t
}

fn assert_client_image_retained(t: &Terminal) {
    let storage = &t.screen().kitty_images;
    assert_eq!(storage.images.len(), 2);
    assert_eq!(storage.placements.len(), 1);
    assert_eq!(storage.images[&2_147_483_647].data, [255, 0, 0]);
}

#[test]
fn number_based_id_assignment_does_not_replace_client_image() {
    let mut t = with_client_image();
    assert_eq!(ok(&mut t, "a=t,f=24,s=1,v=1,I=42;AAD/").id, 1);
    assert_client_image_retained(&t);
}

#[test]
fn implicit_id_assignment_does_not_replace_client_image() {
    let mut t = with_client_image();
    silent(&mut t, "a=t,f=24,s=1,v=1;AAD/");
    assert_client_image_retained(&t);
    let implicit = &t.screen().kitty_images.images[&2_147_483_648];
    assert!(implicit.implicit_id);
    assert_eq!(implicit.data, [0, 0, 255]);
}

#[test]
fn relative_placement_with_missing_parent_image() {
    let mut t = term();
    ok(&mut t, BLACK);
    error(
        &mut t,
        "a=p,i=1,p=1,P=42,Q=1,H=2,V=2",
        "ENOPARENT: parent image not found",
    );
    assert!(t.screen().kitty_images.placements.is_empty());
    assert_eq!((t.screen().cursor.x, t.screen().cursor.y), (0, 0));
}

#[test]
fn relative_placement_with_missing_parent_placement() {
    let mut t = term();
    ok(&mut t, BLACK);
    ok(&mut t, SECOND);
    error(
        &mut t,
        "a=p,i=1,P=2",
        "ENOPARENT: parent placement not found",
    );
    ok(&mut t, "a=p,i=2,p=1,C=1");
    error(
        &mut t,
        "a=p,i=1,P=2,Q=9",
        "ENOPARENT: parent placement not found",
    );
    assert_eq!(t.screen().kitty_images.placements.len(), 1);
}

fn with_root() -> Terminal {
    let mut t = term();
    ok(&mut t, BLACK);
    ok(&mut t, PUT);
    t
}

#[test]
fn relative_placement_cannot_parent_itself() {
    let mut t = with_root();
    for input in ["a=p,i=1,p=1,P=1,Q=1", "a=p,i=1,p=1,P=1"] {
        error(&mut t, input, "EINVAL: placement cannot be its own parent");
    }
    assert!(matches!(
        t.screen().kitty_images.placements[&PlacementKey::external(1, 1)].location,
        Location::Pin(_)
    ));
}

#[test]
fn relative_placement_cycle() {
    let mut t = with_root();
    ok(&mut t, CHILD);
    error(
        &mut t,
        "a=p,i=1,p=1,P=1,Q=2",
        "ECYCLE: parent chain creates a cycle",
    );
    assert!(matches!(
        t.screen().kitty_images.placements[&PlacementKey::external(1, 1)].location,
        Location::Pin(_)
    ));
}

#[test]
fn relative_placement_chain_depth_limit() {
    let mut t = with_root();
    for id in 2..=9 {
        ok(&mut t, &format!("a=p,i=1,p={id},P=1,Q={}", id - 1));
    }
    error(
        &mut t,
        "a=p,i=1,p=10,P=1,Q=9",
        "ETOODEEP: parent chain too deep",
    );
    assert_eq!(t.screen().kitty_images.placements.len(), 9);
}

#[test]
fn relative_placement_does_not_move_cursor() {
    let mut t = with_root();
    ok(&mut t, "a=p,i=1,p=2,P=1,Q=1,H=3,V=2,c=2,r=2");
    assert_eq!((t.screen().cursor.x, t.screen().cursor.y), (0, 0));
    let Location::Relative(rel) =
        t.screen().kitty_images.placements[&PlacementKey::external(1, 2)].location
    else {
        panic!("expected relative placement")
    };
    assert_eq!(rel.parent, PlacementKey::external(1, 1));
    assert_eq!((rel.horizontal_offset, rel.vertical_offset), (3, 2));
}

#[test]
fn virtual_placement_with_parent_rejected_before_image_lookup() {
    error(
        &mut term(),
        "a=p,i=42,U=1,P=1",
        "EINVAL: virtual placement cannot refer to a parent",
    );
}

#[test]
fn deleting_a_parent_deletes_relative_placements_transitively() {
    let mut t = with_root();
    ok(&mut t, CHILD);
    ok(&mut t, "a=p,i=1,p=3,P=1,Q=2");
    assert_eq!(t.screen().kitty_images.placements.len(), 3);
    silent(&mut t, "a=d,d=i,i=1,p=2");
    assert_eq!(t.screen().kitty_images.placements.len(), 1);
    assert!(
        t.screen()
            .kitty_images
            .placements
            .contains_key(&PlacementKey::external(1, 1))
    );
    silent(&mut t, "a=d,d=i,i=1,p=1");
    assert!(t.screen().kitty_images.placements.is_empty());
    assert!(t.screen().kitty_images.images.contains_key(&1));
}

#[test]
fn retransmitting_parent_image_deletes_relative_placements() {
    let mut t = with_root();
    ok(&mut t, SECOND);
    ok(&mut t, "a=p,i=2,p=1,P=1,Q=1");
    assert_eq!(t.screen().kitty_images.placements.len(), 2);
    ok(&mut t, BLACK);
    assert!(t.screen().kitty_images.placements.is_empty());
    assert!(!t.screen().kitty_images.images.contains_key(&2));
}

#[test]
fn relative_placement_parent_fallback_picks_lowest_external_id() {
    let mut t = term();
    ok(&mut t, BLACK);
    ok(&mut t, SECOND);
    ok(&mut t, "a=p,i=1,p=7,C=1");
    ok(&mut t, "a=p,i=1,p=3,C=1");
    ok(&mut t, "a=p,i=2,P=1");
    let (_, p) = t
        .screen()
        .kitty_images
        .placements
        .iter()
        .find(|(k, _)| k.image_id == 2)
        .unwrap();
    let Location::Relative(rel) = p.location else {
        panic!("expected relative placement")
    };
    assert_eq!(rel.parent, PlacementKey::external(1, 3));
}

#[test]
fn placements_created_after_a_full_reset_are_retained() {
    let mut t = Terminal::new(Options::default()).unwrap();
    t.full_reset();
    // The cursor pin survives reset. A stale garbage flag would be copied into
    // each new placement and cause the next command to reap it prematurely.
    ok(&mut t, BLACK);
    ok(&mut t, PUT);
    ok(&mut t, "a=p,i=1,p=2,C=1");
    ok(&mut t, "a=p,i=1,p=3,P=1,Q=2");
    assert_eq!(t.screen().kitty_images.placements.len(), 3);
}

#[test]
fn relative_placement_with_pruned_parent_is_enoparent() {
    let mut t = with_root();
    let Location::Pin(parent) =
        t.screen().kitty_images.placements[&PlacementKey::external(1, 1)].location
    else {
        panic!("expected pinned parent")
    };
    // SAFETY: the test owns the terminal and this pin is still tracked.
    unsafe {
        (*parent).garbage = true;
    }
    error(&mut t, CHILD, "ENOPARENT: parent placement not found");
    assert!(t.screen().kitty_images.placements.is_empty());
}

#[test]
fn uppercase_delete_frees_image_of_cascaded_placements() {
    let mut t = with_root();
    ok(&mut t, CHILD);
    silent(&mut t, "a=d,d=I,i=1,p=1");
    assert!(t.screen().kitty_images.placements.is_empty());
    assert!(t.screen().kitty_images.images.is_empty());
}

#[test]
fn placement_ending_on_bottom_row_does_not_create_scrollback() {
    use crate::stream::{Stream, TerminalHandler};

    let terminal = Terminal::new(Options {
        cols: 20,
        rows: 6,
        max_scrollback_bytes: Some(100_000),
        ..Options::default()
    })
    .unwrap();
    let mut stream = Stream::new(TerminalHandler::new(terminal));
    stream.feed(b"a long line that wraps around\r\na long line that wraps around\r\n");
    stream.feed(b"\x1b_Ga=T,f=24,s=1,v=1,i=1,c=4,r=2;AAEC\x1b\\");
    let screen = stream.handler.terminal.screen();
    assert_eq!((screen.cursor.x, screen.cursor.y), (4, 5));
    assert_eq!(screen.pages.total_rows(), 6);
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn check_temporary_directory(sequence: &[u8], name: &str) {
    use crate::stream::{Stream, TerminalHandler};
    use base64::Engine;
    use std::io::Write;

    let mut t = term();
    let root = std::env::temp_dir().canonicalize().unwrap();
    let allowed = root.join("kitty-allowed");
    t.screen_mut().kitty_images.image_limits.temporary_directory = Some(allowed.clone().into());
    let mut stream = Stream::new(TerminalHandler::new(t));
    stream.feed(sequence);
    let t = &mut stream.handler.terminal;
    assert_eq!(
        t.screen()
            .kitty_images
            .image_limits
            .temporary_directory
            .as_deref(),
        Some(allowed.as_path())
    );

    // The protocol always allows /tmp and /dev/shm, even with a custom directory.
    // Exercise rejection when the system temporary directory is outside those paths.
    if crate::kitty::image::in_temp_dir(&allowed, &root) {
        return;
    }
    let path = root.join(format!(
        "tty-graphics-protocol-{name}-{}",
        std::process::id()
    ));
    std::fs::File::create_new(&path)
        .unwrap()
        .write_all(b"rgb")
        .unwrap();
    let payload =
        base64::engine::general_purpose::STANDARD.encode(path.as_os_str().as_encoded_bytes());
    let response = send(t, &format!("a=t,t=t,f=24,s=1,v=1,i=1;{payload}")).unwrap();
    let contents = std::fs::read(&path);
    if contents.is_ok() {
        std::fs::remove_file(&path).unwrap();
    }
    assert_eq!(response.message, "EINVAL: temporary file not in temp dir");
    assert_eq!(contents.unwrap(), b"rgb");
    assert!(t.screen().kitty_images.images.is_empty());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn reset_keeps_temporary_directory() {
    check_temporary_directory(b"\x1bc", "reset");
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn first_alternate_screen_keeps_temporary_directory() {
    check_temporary_directory(b"\x1b[?1049h", "alternate");
}
