//! Wire-level cases from graphics_exec.zig and playback tests from
//! graphics_storage.zig at vt-1.1.0.

use super::*;
use crate::kitty::command::Format;
use crate::kitty::image::{Limits, NoDecoder};
use crate::kitty::{CommandParser, Image, Response, execute, execute_with};
use crate::terminal::{Options, Terminal};

const RED: &str = "a=t,f=24,s=1,v=1,i=1;/wAA";
const WIDE: &str = "a=t,f=24,s=2,v=1,i=1;////////";
const BLUE: &str = "a=f,i=1,f=24,s=1,v=1;AAD/";
const WHITE: &str = "a=f,i=1,f=24,s=1,v=1;////";
const CHUNK: &str = "a=f,i=1,f=24,s=2,v=1,z=60,m=1;/wAA";

fn term(base: &str) -> Terminal {
    let mut t = Terminal::new(Options {
        cols: 5,
        rows: 5,
        ..Options::default()
    })
    .unwrap();
    ok(&mut t, base);
    t
}

#[track_caller]
fn send(t: &mut Terminal, input: &str) -> Option<Response> {
    execute(t, &CommandParser::parse_string(input.as_bytes()).unwrap())
}

#[track_caller]
fn ok(t: &mut Terminal, input: &str) -> Response {
    let response = send(t, input).expect("reply");
    assert!(response.ok(), "{input}: {response:?}");
    response
}

fn image(t: &Terminal) -> &Image {
    &t.screen().kitty_images.images[&1]
}

fn animation(t: &Terminal) -> &Animation {
    image(t).animation.as_ref().unwrap()
}

#[test]
fn animation_gap_helpers() {
    let mut a = Animation::default();
    a.frames.push(Frame {
        data: vec![0; 4],
        gap_ms: 100,
        ..Default::default()
    });
    assert_eq!(a.frame_count(), 2);
    assert_eq!((a.gap_at(0), a.gap_at(1)), (0, 100));
    assert_eq!((a.duration_ms(), a.frame_bytes()), (100, 4));
    a.set_gap_at(0, 40);
    a.set_gap_at(1, 60);
    assert_eq!((a.duration_ms(), a.root_gap_ms), (100, 40));
}

#[test]
fn new_frame_with_default_gap_responds_with_frame_number() {
    let mut t = term(RED);
    let r = ok(&mut t, BLUE);
    assert_eq!(r.encode(), "\x1b_Gi=1,r=2;OK\x1b\\");
    let img = image(&t);
    assert_eq!(img.format, Format::Rgba);
    assert_eq!(img.data, [255, 0, 0, 255]);
    assert_eq!(img.render_data(), Some(img.data.as_slice()));
    let a = animation(&t);
    assert_eq!(
        (a.frame_count(), a.root_gap_ms, a.frames[0].gap_ms),
        (2, 0, 40)
    );
    assert_eq!(a.frames[0].data, [0, 0, 255, 255]);
    assert_eq!(t.screen().kitty_images.total_bytes, 8);
}

#[test]
fn frame_gap_normalization_on_create() {
    let mut t = term(RED);
    ok(&mut t, "a=f,i=1,f=24,s=1,v=1,z=100;AAD/");
    ok(&mut t, "a=f,i=1,f=24,s=1,v=1,z=-5;AAD/");
    assert_eq!((animation(&t).gap_at(1), animation(&t).gap_at(2)), (100, 0));
}

#[test]
fn background_fill_and_offset_composition() {
    let mut t = term(WIDE);
    ok(&mut t, "a=f,i=1,f=24,s=1,v=1,x=1,Y=4278190335;////");
    assert_eq!(
        animation(&t).frames[0].data,
        [255, 0, 0, 255, 255, 255, 255, 255]
    );
}

#[test]
fn create_from_base_frame_with_overwrite() {
    let mut t = term(RED);
    ok(&mut t, "a=f,i=1,f=32,s=1,v=1,c=1,X=1;AAD/gA==");
    assert_eq!(animation(&t).frames[0].data, [0, 0, 255, 128]);
}

#[test]
fn alpha_blend_composes_over_base_frame() {
    let mut t = term(RED);
    ok(&mut t, "a=f,i=1,f=32,s=1,v=1,c=1;AAD//w==");
    ok(&mut t, "a=f,i=1,f=32,s=1,v=1,c=1;AAD/AA==");
    assert_eq!(animation(&t).frames[0].data, [0, 0, 255, 255]);
    assert_eq!(animation(&t).frames[1].data, [255, 0, 0, 255]);
}

#[test]
fn edit_root_frame_bumps_generation() {
    let mut t = term(RED);
    let before = image(&t).generation;
    assert_eq!(ok(&mut t, "a=f,i=1,f=24,s=1,v=1,r=1;AAD/").frame, 1);
    assert_eq!(image(&t).data, [0, 0, 255, 255]);
    assert!(image(&t).generation > before);
}

#[test]
fn edit_frame_gap_without_data_change() {
    let mut t = term(RED);
    ok(&mut t, "a=f,i=1,f=24,s=1,v=1,z=77;AAD/");
    let before = image(&t).generation;
    ok(&mut t, "a=f,i=1,f=24,s=1,v=1,r=2;/wAA");
    assert_eq!(animation(&t).gap_at(1), 77);
    ok(&mut t, "a=f,i=1,f=24,s=1,v=1,r=2,z=-1;/wAA");
    assert_eq!(animation(&t).gap_at(1), 0);
    assert_eq!(image(&t).generation, before);
}

#[test]
fn frame_errors() {
    let mut t = term(RED);
    for (input, message) in [
        ("a=f,i=9,f=24,s=1,v=1;AAD/", "ENOENT: image not found"),
        (
            "a=f,i=1,f=24,s=2,v=1;////////",
            "EINVAL: frame dimensions exceed image",
        ),
        (
            "a=f,i=1,f=24,s=1,v=1,c=5;AAD/",
            "EINVAL: base frame not found",
        ),
        ("a=f,i=1,f=24,s=1,v=1;AA==", "ENODATA: insufficient data"),
    ] {
        assert_eq!(send(&mut t, input).unwrap().message, message);
    }
    assert!(animation(&t).frames.is_empty());
    t.set_kitty_graphics_size_limit(7);
    assert_eq!(
        send(&mut t, BLUE).unwrap().message,
        "ENOSPC: animation frame storage full"
    );
    assert_eq!(t.screen().kitty_images.total_bytes, 4);
    assert!(animation(&t).frames.is_empty());
}

#[test]
fn excess_frame_data_is_truncated() {
    let mut t = term(RED);
    ok(&mut t, "a=f,i=1,f=24,s=1,v=1;AAD/////");
    assert_eq!(animation(&t).frames[0].data, [0, 0, 255, 255]);
}

#[test]
fn chunked_frame_transmission() {
    let mut t = term(WIDE);
    assert_eq!(send(&mut t, CHUNK), None);
    assert!(t.screen().kitty_loading.is_some());
    let r = ok(&mut t, "a=f,m=0;AAD/");
    assert_eq!((r.id, r.frame), (1, 2));
    assert!(t.screen().kitty_loading.is_none());
    assert_eq!(animation(&t).frames[0].gap_ms, 60);
    assert_eq!(
        animation(&t).frames[0].data,
        [255, 0, 0, 255, 0, 0, 255, 255]
    );
}

#[test]
fn chunked_frame_continuation_without_action() {
    let mut t = term(WIDE);
    assert_eq!(send(&mut t, CHUNK), None);
    assert_eq!(ok(&mut t, "m=0;AAD/").frame, 2);
    assert_eq!(animation(&t).frames.len(), 1);
}

#[test]
fn non_direct_transmission_abandons_chunked_frame_load() {
    let mut t = term(WIDE);
    assert_eq!(send(&mut t, CHUNK), None);
    assert!(t.screen().kitty_loading.is_some());
    t.screen_mut().kitty_images.image_limits = Limits::all_with_temp_dir(std::env::temp_dir());
    let cmd = CommandParser::parse_string(b"a=f,t=f,i=1,f=24,s=2,v=1;ZmlsZQ==").unwrap();
    let r = execute_with(&mut t, &cmd, &NoDecoder, |_, _, path| {
        assert_eq!(path, b"file");
        Ok(vec![0, 255, 0, 0, 255, 0])
    })
    .unwrap();
    assert!(r.ok());
    assert_eq!(r.frame, 2);
    assert!(t.screen().kitty_loading.is_none());
    assert_eq!(animation(&t).frames.len(), 1);
    assert_eq!(
        animation(&t).frames[0].data,
        [0, 255, 0, 255, 0, 255, 0, 255]
    );
}

#[test]
fn control_command_sets_gap_current_state_and_loops() {
    let mut t = term(RED);
    ok(&mut t, BLUE);
    let before = image(&t).generation;
    assert_eq!(send(&mut t, "a=a,i=1,r=1,z=50,c=2,s=3,v=3"), None);
    let a = animation(&t);
    assert_eq!(
        (a.root_gap_ms, a.current_index, a.state, a.max_loops),
        (50, 1, State::Running, 2)
    );
    assert!(image(&t).generation > before);
    assert_eq!(image(&t).render_data().unwrap(), [0, 0, 255, 255]);
}

#[test]
fn control_command_ignores_invalid_values() {
    let mut t = term(RED);
    assert_eq!(send(&mut t, "a=a,i=1,r=9,z=50,c=9,s=7"), None);
    assert_eq!(animation(&t), &Animation::default());
}

#[test]
fn control_command_missing_image_responds_enoent() {
    let mut t = term(RED);
    assert_eq!(
        send(&mut t, "a=a,i=9,s=3").unwrap().message,
        "ENOENT: image not found"
    );
}

#[test]
fn compose_frames() {
    let mut t = term("a=t,f=24,s=2,v=1,i=1;/wAAAAD/");
    ok(&mut t, WHITE);
    let r = ok(&mut t, "a=c,i=1,r=1,c=2,w=1,h=1,X=1,x=0");
    assert_eq!(r.frame, 0);
    assert_eq!(animation(&t).frames[0].data, [0, 0, 255, 255, 0, 0, 0, 0]);
    ok(&mut t, WHITE);
    ok(&mut t, "a=c,i=1,r=2,c=3,w=1,h=1,x=1");
    assert_eq!(
        animation(&t).frames[1].data,
        [255, 255, 255, 255, 0, 0, 255, 255]
    );
    ok(&mut t, "a=c,i=1,r=3,c=1");
    assert_eq!(image(&t).data, animation(&t).frames[1].data);
}

#[test]
fn compose_current_frame_bumps_generation() {
    let mut t = term(WIDE);
    let before = image(&t).generation;
    ok(&mut t, "a=c,i=1,r=1,c=1,w=1,h=1,x=1");
    assert!(image(&t).generation > before);
}

#[test]
fn compose_errors() {
    let mut t = term(RED);
    for (input, message) in [
        ("a=c,i=9,r=1,c=1", "ENOENT: image not found"),
        ("a=c,i=1,r=2,c=1", "ENOENT: source frame not found"),
        ("a=c,i=1,r=1,c=2", "ENOENT: destination frame not found"),
        (
            "a=c,i=1,r=1,c=1,x=1",
            "EINVAL: destination rectangle out of bounds",
        ),
        (
            "a=c,i=1,r=1,c=1,X=1",
            "EINVAL: source rectangle out of bounds",
        ),
        (
            "a=c,i=1,r=1,c=1",
            "EINVAL: source and destination rectangles overlap",
        ),
        (
            "a=c,i=1,r=1,c=1,x=4294967295,w=2",
            "EINVAL: destination rectangle out of bounds",
        ),
    ] {
        assert_eq!(send(&mut t, input).unwrap().message, message);
    }
}

#[test]
fn delete_frame_promotes_root_and_fixes_current() {
    let mut t = term(RED);
    ok(&mut t, "a=f,i=1,f=24,s=1,v=1,z=10;AAD/");
    ok(&mut t, "a=f,i=1,f=24,s=1,v=1,z=20;////");
    let before = t.screen().kitty_images.total_bytes;
    assert_eq!(send(&mut t, "a=d,d=f,i=1"), None);
    assert_eq!(animation(&t).frame_count(), 2);
    assert_eq!(animation(&t).root_gap_ms, 10);
    assert_eq!(image(&t).data, [0, 0, 255, 255]);
    assert_eq!(t.screen().kitty_images.total_bytes, before - 4);
    assert_eq!(send(&mut t, "a=d,d=f,i=1,r=9"), None);
    assert_eq!(animation(&t).frame_count(), 1);
    assert_eq!(t.screen().kitty_images.total_bytes, before - 8);
    assert_eq!(send(&mut t, "a=d,d=f,i=1"), None);
    assert!(t.screen().kitty_images.image_by_id(1).is_some());
}

#[test]
fn uppercase_frame_delete_removes_non_animated_image() {
    let mut t = term("a=T,f=24,s=1,v=1,i=1,C=1;/wAA");
    assert_eq!(t.screen().kitty_images.placements.len(), 1);
    assert_eq!(send(&mut t, "a=d,d=F,i=1"), None);
    let s = &t.screen().kitty_images;
    assert!(s.image_by_id(1).is_none());
    assert!(s.placements.is_empty());
    assert_eq!(s.total_bytes, 0);
}

#[test]
fn deleting_current_frame_refreshes_display() {
    let mut t = term(RED);
    ok(&mut t, BLUE);
    ok(&mut t, WHITE);
    assert_eq!(send(&mut t, "a=a,i=1,c=3"), None);
    assert_eq!(animation(&t).current_index, 2);
    let before = image(&t).generation;
    assert_eq!(send(&mut t, "a=d,d=f,i=1,r=3"), None);
    assert_eq!(animation(&t).current_index, 1);
    assert!(image(&t).generation > before);
    assert_eq!(image(&t).render_data().unwrap(), [0, 0, 255, 255]);
}

#[test]
fn retransmitting_base_image_resets_animation() {
    let mut t = term(RED);
    ok(&mut t, BLUE);
    assert_eq!(t.screen().kitty_images.total_bytes, 8);
    ok(&mut t, RED);
    assert!(image(&t).animation.is_none());
    assert_eq!(t.screen().kitty_images.total_bytes, 3);
}

#[test]
fn control_negative_gap_makes_frame_gapless() {
    let mut t = term(RED);
    ok(&mut t, BLUE);
    assert_eq!(send(&mut t, "a=a,i=1,r=2,z=-1"), None);
    assert_eq!(animation(&t).gap_at(1), 0);
}

fn placed() -> Terminal {
    let mut t = term("a=T,f=24,s=1,v=1,i=1,C=1;/wAA");
    ok(&mut t, BLUE);
    t
}

fn tick(t: &mut Terminal, now_ms: u64) -> Option<u64> {
    t.screen_mut().kitty_images.animation_tick(now_ms)
}

#[test]
fn animation_tick_advances_and_schedules() {
    let mut t = term(RED);
    ok(&mut t, BLUE);
    assert_eq!(send(&mut t, "a=a,i=1,s=3"), None);
    assert_eq!(tick(&mut t, 0), None);
    assert_eq!(animation(&t).current_index, 0);
    ok(&mut t, "a=p,i=1,C=1");
    let before = image(&t).generation;
    let dirty = t.screen().kitty_images.dirty;
    assert_eq!(tick(&mut t, 0), Some(40));
    assert_eq!(animation(&t).current_index, 1);
    let after = image(&t).generation;
    assert!(after > before);
    assert_ne!(dirty, t.screen().kitty_images.dirty);
    assert_eq!(tick(&mut t, 10), Some(30));
    assert_eq!(image(&t).generation, after);
    assert_eq!(tick(&mut t, 40), Some(40));
    assert_eq!(
        (animation(&t).current_index, animation(&t).current_loop),
        (1, 1)
    );
}

#[test]
fn animation_tick_loading_state_parks_on_last_frame() {
    let mut t = placed();
    assert_eq!(send(&mut t, "a=a,i=1,s=2"), None);
    assert_eq!(tick(&mut t, 0), Some(40));
    assert_eq!(tick(&mut t, 100), None);
    assert_eq!(
        (animation(&t).current_index, animation(&t).current_loop),
        (1, 0)
    );
    ok(&mut t, "a=f,i=1,f=24,s=1,v=1,z=25;////");
    assert_eq!(tick(&mut t, 150), Some(25));
    assert_eq!(animation(&t).current_index, 2);
}

#[test]
fn animation_tick_exhausts_loop_budget() {
    let mut t = placed();
    assert_eq!(send(&mut t, "a=a,i=1,s=3,r=1,z=10,v=2"), None);
    assert_eq!(tick(&mut t, 0), Some(10));
    assert_eq!(animation(&t).current_index, 0);
    assert_eq!(tick(&mut t, 10), Some(40));
    assert_eq!(animation(&t).current_index, 1);
    assert_eq!(tick(&mut t, 50), None);
    assert_eq!(animation(&t).current_index, 1);
    assert_eq!(tick(&mut t, 500), None);
}

#[test]
fn animation_tick_ignores_ineligible_animations() {
    let mut t = placed();
    assert_eq!(tick(&mut t, 0), None);
    assert_eq!(send(&mut t, "a=a,i=1,s=3,r=2,z=-1"), None);
    assert_eq!(tick(&mut t, 0), None);
    assert_eq!(animation(&t).current_index, 0);
}

#[test]
fn animation_tick_skips_the_walk_while_idle() {
    let mut t = placed();
    let s = &mut t.screen_mut().kitty_images;
    assert_eq!(s.animation_tick(0), None);
    assert_eq!(s.animation_idle_generation, Some(s.generation));
    // Bypass the notification to prove the cached generation skips the walk.
    s.images
        .get_mut(&1)
        .unwrap()
        .animation
        .as_mut()
        .unwrap()
        .state = State::Running;
    assert_eq!(s.animation_tick(10), None);
    assert_eq!(s.images[&1].animation.as_ref().unwrap().current_index, 0);
    s.mark_mutated();
    assert_eq!(s.animation_tick(20), Some(40));
    assert_eq!(s.images[&1].animation.as_ref().unwrap().current_index, 1);
    assert_eq!(s.animation_idle_generation, None);
}

#[test]
fn animation_tick_reanchors_a_restarted_clock() {
    let mut t = placed();
    assert_eq!(send(&mut t, "a=a,i=1,s=3"), None);
    assert_eq!(tick(&mut t, 1000), Some(40));
    assert_eq!(tick(&mut t, 5), Some(40));
    assert_eq!(animation(&t).frame_shown_at_ms, Some(5));
}
