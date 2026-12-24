//! Port of the tests in `SelectionGesture.zig` at `vt-1.1.0`.

use super::*;
use crate::osc::PromptKind;
use crate::screen::SemanticContentSet;
use crate::terminal::Options;

const NOW: Duration = Duration::from_secs(10);

fn terminal(cols: u16, rows: u16, text: &str) -> Terminal {
    let mut t = Terminal::new(Options {
        cols,
        rows,
        ..Options::default()
    });
    t.print_string(text);
    t
}

fn pin(t: &Terminal, x: u16, y: u32) -> Pin {
    t.screen().pages.pin(Point::active(x, y)).unwrap()
}

fn press_at(t: &Terminal, x: u16, y: u32) -> Press<'static> {
    Press {
        time: Some(NOW),
        pin: pin(t, x, y),
        xpos: f64::from(x),
        ypos: f64::from(y),
        max_distance: 1.0,
        repeat_interval: Duration::MAX,
        word_boundary_codepoints: &[],
        behaviors: DEFAULT_BEHAVIORS,
    }
}

const GEOMETRY: Geometry = Geometry {
    columns: 5,
    cell_width: 10,
    padding_left: 0,
    screen_height: 100,
};

fn drag_at(t: &Terminal, x: u16, y: u32, xpos: f64, ypos: f64) -> Drag<'static> {
    Drag {
        pin: pin(t, x, y),
        xpos,
        ypos,
        rectangle: false,
        word_boundary_codepoints: &[],
        geometry: GEOMETRY,
    }
}

fn tick_at(x: u16, y: u32, xpos: f64, ypos: f64) -> AutoscrollTick<'static> {
    AutoscrollTick {
        viewport: Coordinate { x, y },
        xpos,
        ypos,
        rectangle: false,
        word_boundary_codepoints: &[],
        geometry: GEOMETRY,
    }
}

/// Press cell (1, 1) of a 5 by 5 terminal, at its left edge.
fn pressed() -> (Terminal, SelectionGesture) {
    let mut t = terminal(5, 5, "");
    let mut gesture = SelectionGesture::new();
    let event = Press {
        xpos: 10.0,
        ..press_at(&t, 1, 1)
    };
    gesture.press(&mut t, event);
    (t, gesture)
}

fn click(gesture: &mut SelectionGesture, t: &mut Terminal, x: u16, y: u32, times: usize) {
    for _ in 0..times {
        let event = press_at(t, x, y);
        gesture.press(t, event);
    }
}

fn switch_to_alternate(t: &mut Terminal) {
    let opts = crate::screen::Options {
        cols: t.cols,
        rows: t.rows,
        ..Default::default()
    };
    t.screens.get_init(ScreenKey::Alternate, opts);
    t.screens.switch_to(ScreenKey::Alternate);
}

#[track_caller]
fn assert_selects(t: &Terminal, sel: Option<Selection>, start: (u16, u32), end: (u16, u32)) {
    let expected = Selection::init(pin(t, start.0, start.1), pin(t, end.0, end.1), false);
    let sel = sel.expect("something is selected");
    assert!(sel.eql(&expected), "{sel:?} is not {start:?} to {end:?}");
}

type Bounds = (u16, u32, u16, u32);
type DragCase = (f64, u32, f64, u32, bool, Option<Bounds>);

/// Generated from the calls in "drag selection logic" and "rectangle drag selection logic".
///
/// Each row is a press, a drag, whether it is a rectangle, and the selection. Horizontal positions
/// are in cells: 3.9 is near the right edge of cell 3.
const DRAGS: &[DragCase] = &[
    (3.0, 3, 3.9, 3, false, Some((3, 3, 3, 3))),
    (3.0, 3, 5.9, 3, false, Some((3, 3, 5, 3))),
    (3.0, 3, 5.0, 3, false, Some((3, 3, 4, 3))),
    (3.9, 3, 5.9, 3, false, Some((4, 3, 5, 3))),
    (3.9, 3, 5.0, 3, false, Some((4, 3, 4, 3))),
    (3.0, 3, 3.1, 3, false, None),
    (3.8, 3, 3.9, 3, false, None),
    (3.9, 3, 4.0, 3, false, None),
    (3.9, 3, 3.0, 3, false, Some((3, 3, 3, 3))),
    (5.9, 3, 3.0, 3, false, Some((5, 3, 3, 3))),
    (5.9, 3, 3.9, 3, false, Some((5, 3, 4, 3))),
    (5.0, 3, 3.0, 3, false, Some((4, 3, 3, 3))),
    (5.0, 3, 3.9, 3, false, Some((4, 3, 4, 3))),
    (3.1, 3, 3.0, 3, false, None),
    (3.9, 3, 3.8, 3, false, None),
    (4.0, 3, 3.9, 3, false, None),
    (9.9, 2, 0.0, 4, false, Some((0, 3, 9, 3))),
    (0.0, 4, 9.9, 2, false, Some((9, 3, 0, 3))),
    (3.0, 2, 3.9, 4, true, Some((3, 2, 3, 4))),
    (3.0, 2, 5.9, 4, true, Some((3, 2, 5, 4))),
    (3.0, 2, 5.0, 4, true, Some((3, 2, 4, 4))),
    (3.9, 2, 5.9, 4, true, Some((4, 2, 5, 4))),
    (3.9, 2, 5.0, 4, true, Some((4, 2, 4, 4))),
    (3.0, 2, 3.1, 4, true, None),
    (3.8, 2, 3.9, 4, true, None),
    (3.9, 2, 4.0, 4, true, None),
    (3.9, 2, 3.0, 4, true, Some((3, 2, 3, 4))),
    (5.9, 2, 3.0, 4, true, Some((5, 2, 3, 4))),
    (5.9, 2, 3.9, 4, true, Some((5, 2, 4, 4))),
    (5.0, 2, 3.0, 4, true, Some((4, 2, 3, 4))),
    (5.0, 2, 3.9, 4, true, Some((4, 2, 4, 4))),
    (3.1, 2, 3.0, 4, true, None),
    (3.9, 2, 3.8, 4, true, None),
    (4.0, 2, 3.9, 4, true, None),
    (9.9, 2, 0.0, 4, true, Some((9, 2, 0, 4))),
    (0.0, 4, 9.9, 2, true, Some((0, 4, 9, 2))),
];

#[test]
fn drag_and_rectangle_drag_selection_logic() {
    let t = terminal(10, 5, "");
    // Cells of 10 by 20 pixels, with 5 pixels of padding.
    let geometry = Geometry {
        columns: 10,
        cell_width: 10,
        padding_left: 5,
        screen_height: 110,
    };
    for row in DRAGS {
        let &(click_x, click_y, drag_x, drag_y, rectangle, expected) = row;
        let pixels = |x: f64| (x * 10.0).floor() as u32 + 5;
        let sel = drag_cells(
            pin(&t, click_x as u16, click_y),
            pin(&t, drag_x as u16, drag_y),
            pixels(click_x),
            pixels(drag_x),
            rectangle,
            geometry,
        );
        let expected = expected
            .map(|(x, y, x2, y2)| Selection::init(pin(&t, x, y), pin(&t, x2, y2), rectangle));
        match (sel, expected) {
            (Some(sel), Some(expected)) => assert!(sel.eql(&expected), "{row:?}: {sel:?}"),
            (sel, expected) => assert_eq!(sel.is_some(), expected.is_some(), "{row:?}"),
        }
    }
}

#[test]
fn press_records_initial_click() {
    let mut t = terminal(5, 5, "");
    let mut gesture = SelectionGesture::new();
    click(&mut gesture, &mut t, 1, 2, 1);
    assert_eq!(gesture.count, 1);
    assert_eq!(gesture.time, Some(NOW));
    assert_eq!((gesture.xpos, gesture.ypos), (1.0, 2.0));
    assert!(!gesture.dragged);
}

#[test]
fn press_returns_standard_click_selections() {
    let mut t = terminal(20, 5, "alpha beta\none two");
    let mut gesture = SelectionGesture::new();
    let event = Press {
        word_boundary_codepoints: &[' ' as u32],
        ..press_at(&t, 1, 0)
    };
    assert!(gesture.press(&mut t, event).is_none());
    let sel = gesture.press(&mut t, event);
    assert_selects(&t, sel, (0, 0), (4, 0));
    let sel = gesture.press(&mut t, event);
    assert_selects(&t, sel, (0, 0), (19, 0));
}

#[test]
fn press_behaviors_choose_press_and_drag_behavior() {
    let mut t = terminal(20, 5, "alpha beta\none two\nthree four");
    let mut gesture = SelectionGesture::new();
    let event = Press {
        word_boundary_codepoints: &[' ' as u32],
        behaviors: [Behavior::Cell, Behavior::Line, Behavior::Word],
        ..press_at(&t, 1, 0)
    };
    gesture.press(&mut t, event);
    assert_eq!(gesture.behavior, Behavior::Cell);

    let sel = gesture.press(&mut t, event);
    assert_eq!(gesture.behavior, Behavior::Line);
    assert_selects(&t, sel, (0, 0), (19, 0));

    let sel = gesture.drag(&t, drag_at(&t, 2, 2, 20.0, 50.0));
    assert_selects(&t, sel, (0, 0), (19, 2));
}

#[test]
fn output_behavior_selects_and_drags_semantic_output() {
    let mut t = terminal(10, 6, "");
    for (content, text) in [
        (SemanticContentSet::Output, "out1\n"),
        (SemanticContentSet::Prompt(PromptKind::Initial), "$ "),
        (SemanticContentSet::Input { clear_eol: false }, "cmd\n"),
        (SemanticContentSet::Output, "out2"),
    ] {
        let screen = t.screen_mut();
        screen.cursor_set_semantic_content(content);
        screen.test_write_string(text);
    }

    let mut gesture = SelectionGesture::new();
    let event = Press {
        behaviors: [Behavior::Output, Behavior::Word, Behavior::Line],
        ..press_at(&t, 1, 0)
    };
    let sel = gesture.press(&mut t, event);
    assert_eq!(gesture.behavior, Behavior::Output);
    assert_selects(&t, sel, (0, 0), (3, 0));

    let sel = gesture.drag(&t, drag_at(&t, 1, 2, 10.0, 50.0));
    assert_selects(&t, sel, (0, 0), (3, 2));
}

#[test]
fn drag_returns_selection_and_records_autoscroll() {
    let (t, mut gesture) = pressed();
    let sel = gesture.drag(&t, drag_at(&t, 3, 1, 39.0, 50.0));
    assert_eq!(gesture.autoscroll, Autoscroll::None);
    assert!(gesture.dragged);
    assert_selects(&t, sel, (1, 1), (3, 1));

    gesture.drag(&t, drag_at(&t, 3, 1, 39.0, 1.0));
    assert_eq!(gesture.autoscroll, Autoscroll::Up);
    gesture.drag(&t, drag_at(&t, 3, 1, 39.0, 100.0));
    assert_eq!(gesture.autoscroll, Autoscroll::Down);
}

#[test]
fn drag_clamps_unrepresentable_positions() {
    let (t, mut gesture) = pressed();
    let sel = gesture.drag(&t, drag_at(&t, 1, 1, f64::INFINITY, 50.0));
    assert_selects(&t, sel, (1, 1), (1, 1));
    let sel = gesture.drag(&t, drag_at(&t, 1, 1, f64::NAN, 50.0));
    assert!(sel.is_none());
}

/// Covers "drag saturates overflowing geometry" and "drag rejects empty geometry".
#[test]
fn drag_survives_extreme_geometry() {
    for size in [u32::MAX, 0] {
        let mut t = terminal(5, 5, "");
        let mut gesture = SelectionGesture::new();
        click(&mut gesture, &mut t, 1, 1, 1);
        let mut event = drag_at(&t, 1, 1, 10.0, 50.0);
        event.geometry.columns = size;
        event.geometry.cell_width = size;
        assert!(gesture.drag(&t, event).is_none(), "{size}");
    }
}

#[test]
fn release_clears_autoscroll_and_records_drag() {
    let mut t = terminal(5, 5, "");
    let mut gesture = SelectionGesture::new();
    click(&mut gesture, &mut t, 1, 1, 1);
    gesture.drag(&t, drag_at(&t, 1, 1, 10.0, 1.0));
    assert_eq!(gesture.autoscroll, Autoscroll::Up);
    assert!(!gesture.dragged);

    gesture.release(&t, Some(pin(&t, 2, 1)));
    assert_eq!(gesture.autoscroll, Autoscroll::None);
    assert!(gesture.dragged);
}

#[test]
fn release_with_invalidated_click_records_drag() {
    let (mut t, mut gesture) = pressed();
    assert!(!gesture.dragged);
    switch_to_alternate(&mut t);
    gesture.release(&t, Some(pin(&t, 1, 1)));
    assert!(gesture.dragged);
    assert_eq!(gesture.autoscroll, Autoscroll::None);
}

#[test]
fn same_cell_threshold_selection_records_drag() {
    let (t, mut gesture) = pressed();
    assert!(!gesture.dragged);
    let sel = gesture.drag(&t, drag_at(&t, 1, 1, 19.0, 50.0));
    assert!(gesture.dragged);
    assert_selects(&t, sel, (1, 1), (1, 1));
}

#[test]
fn drag_without_press_returns_none() {
    let t = terminal(5, 5, "");
    let mut gesture = SelectionGesture::new();
    assert!(gesture.drag(&t, drag_at(&t, 1, 1, 10.0, 50.0)).is_none());
    assert_eq!(gesture.autoscroll, Autoscroll::None);
}

#[test]
fn drag_autoscroll_edge_boundaries() {
    let (t, mut gesture) = pressed();
    for (ypos, expected) in [
        (1.0, Autoscroll::Up),
        (1.1, Autoscroll::None),
        (99.0, Autoscroll::None),
        (99.1, Autoscroll::Down),
    ] {
        gesture.drag(&t, drag_at(&t, 2, 1, 20.0, ypos));
        assert_eq!(gesture.autoscroll, expected, "{ypos}");
    }
}

#[test]
fn autoscroll_tick_scrolls_and_continues_drag() {
    let (mut t, mut gesture) = pressed();
    gesture.drag(&t, drag_at(&t, 3, 1, 39.0, 100.0));
    assert_eq!(gesture.autoscroll, Autoscroll::Down);
    let sel = gesture.autoscroll_tick(&mut t, tick_at(3, 2, 39.0, 100.0));
    assert_eq!(gesture.autoscroll, Autoscroll::Down);
    assert!(gesture.dragged);
    assert_selects(&t, sel, (1, 1), (3, 2));
}

#[test]
fn autoscroll_tick_resolves_drag_pin_after_scrolling() {
    let mut t = terminal(5, 3, "1111\n2222\n3333\n4444\n5555");
    t.scroll_viewport(ScrollViewport::Delta(-2));
    let mut gesture = SelectionGesture::new();
    let event = Press {
        xpos: 10.0,
        ..press_at(&t, 1, 1)
    };
    gesture.press(&mut t, event);
    gesture.drag(&t, drag_at(&t, 3, 2, 39.0, 100.0));
    assert_eq!(gesture.autoscroll, Autoscroll::Down);

    let under_pointer = |t: &Terminal| t.screen().pages.pin(Point::viewport(3, 2)).unwrap();
    let before = under_pointer(&t);
    let sel = gesture
        .autoscroll_tick(&mut t, tick_at(3, 2, 39.0, 100.0))
        .unwrap();
    let after = under_pointer(&t);
    assert!(!before.eql(after));
    assert!(sel.eql(&Selection::init(pin(&t, 1, 1), after, false)));
}

#[test]
fn autoscroll_tick_stops_with_invalidated_click() {
    let (mut t, mut gesture) = pressed();
    gesture.drag(&t, drag_at(&t, 2, 1, 20.0, 1.0));
    assert_eq!(gesture.autoscroll, Autoscroll::Up);
    switch_to_alternate(&mut t);
    let sel = gesture.autoscroll_tick(&mut t, tick_at(2, 1, 20.0, 1.0));
    assert!(sel.is_none());
    assert_eq!(gesture.autoscroll, Autoscroll::None);
    assert_eq!(gesture.count, 0);
}

#[test]
fn deep_press_selects_word_and_consumes_drag() {
    let mut t = terminal(20, 5, "alpha beta");
    let mut gesture = SelectionGesture::new();
    click(&mut gesture, &mut t, 1, 0, 1);
    gesture.drag(&t, drag_at(&t, 1, 0, 10.0, 1.0));
    assert_eq!(gesture.autoscroll, Autoscroll::Up);

    let sel = gesture.deep_press(&mut t, &[' ' as u32]);
    assert_selects(&t, sel, (0, 0), (4, 0));
    assert_eq!(gesture.count, 0);
    assert_eq!(gesture.time, None);
    assert!(gesture.dragged);
    assert_eq!(gesture.autoscroll, Autoscroll::None);
    assert!(gesture.click.is_none());

    assert!(gesture.drag(&t, drag_at(&t, 7, 0, 70.0, 50.0)).is_none());
    gesture.release(&t, Some(pin(&t, 7, 0)));
    assert!(gesture.dragged);
}

#[test]
fn drag_with_invalidated_click_returns_none() {
    let (mut t, mut gesture) = pressed();
    gesture.drag(&t, drag_at(&t, 2, 1, 20.0, 1.0));
    assert_eq!(gesture.autoscroll, Autoscroll::Up);
    switch_to_alternate(&mut t);
    assert!(gesture.drag(&t, drag_at(&t, 2, 1, 20.0, 50.0)).is_none());
    assert_eq!(gesture.autoscroll, Autoscroll::Up);
}

/// Covers the "double-click drag" tests: forwards, backwards and onto an empty cell.
#[test]
fn double_click_drag_selects_by_word() {
    for (text, from, to) in [
        ("alpha beta gamma", 1, 7),
        ("alpha beta gamma", 7, 1),
        ("alpha beta", 1, 15),
    ] {
        let mut t = terminal(20, 5, text);
        let mut gesture = SelectionGesture::new();
        click(&mut gesture, &mut t, from, 0, 2);
        let event = Drag {
            word_boundary_codepoints: &[' ' as u32],
            ..drag_at(&t, to, 0, f64::from(to) * 10.0, 50.0)
        };
        let sel = gesture.drag(&t, event);
        assert_selects(&t, sel, (0, 0), (9, 0));
    }
}

/// Covers the "triple-click drag" tests: forwards, backwards and through a blank line.
#[test]
fn triple_click_drag_selects_by_line() {
    for (text, from, to, last_row) in [
        ("alpha beta\none two\nthree four", (1, 0), (2, 2), 2),
        ("alpha beta\none two\nthree four", (2, 2), (1, 0), 2),
        ("alpha beta", (1, 0), (2, 1), 1),
    ] {
        let mut t = terminal(20, 5, text);
        let mut gesture = SelectionGesture::new();
        click(&mut gesture, &mut t, from.0, from.1, 3);
        let sel = gesture.drag(&t, drag_at(&t, to.0, to.1, f64::from(to.0) * 10.0, 50.0));
        assert_selects(&t, sel, (0, 0), (19, last_row));
    }
}

#[test]
fn triple_click_keeps_indentation() {
    let text = "    let x = 1;\n        y();";
    let mut t = terminal(20, 5, text);
    let mut gesture = SelectionGesture::new();
    click(&mut gesture, &mut t, 6, 0, 2);
    let event = press_at(&t, 6, 0);
    let sel = gesture.press(&mut t, event);
    assert_selects(&t, sel, (0, 0), (19, 0));

    let sel = gesture
        .drag(&t, drag_at(&t, 2, 1, 20.0, 50.0))
        .expect("two lines are selected");
    assert_eq!(t.screen().selection_string(&sel, true), text);
}

/// Covers the "repeat" and "resets click count" tests that differ only in the second press.
#[test]
fn click_count_follows_time_and_distance() {
    let later = NOW + Duration::from_secs(1);
    for (first, (time, x, repeat_interval), count) in [
        (Some(NOW), (Some(NOW), 1, Duration::MAX), 2),
        (None, (Some(NOW), 1, Duration::MAX), 1),
        (Some(NOW), (None, 1, Duration::MAX), 1),
        (Some(NOW), (Some(NOW), 4, Duration::MAX), 1),
        (Some(NOW), (Some(later), 1, Duration::ZERO), 1),
        (Some(later), (Some(NOW), 1, Duration::MAX), 1),
    ] {
        let mut t = terminal(5, 5, "");
        let mut gesture = SelectionGesture::new();
        let event = Press {
            time: first,
            ..press_at(&t, 1, 1)
        };
        gesture.press(&mut t, event);
        let event = Press {
            time,
            repeat_interval,
            ..press_at(&t, x, 1)
        };
        gesture.press(&mut t, event);
        assert_eq!(gesture.count, count, "{first:?} then {time:?} at {x}");
        assert_eq!(gesture.time, time);
        assert_eq!(gesture.xpos, f64::from(x));
    }
}

#[test]
fn repeat_clamps_at_triple_click() {
    let mut t = terminal(5, 5, "");
    let mut gesture = SelectionGesture::new();
    click(&mut gesture, &mut t, 1, 1, 4);
    assert_eq!(gesture.count, 3);
}

#[test]
fn screen_switch_resets_click_count() {
    let mut t = terminal(5, 5, "");
    let tracked = t.screen().pages.count_tracked_pins();
    let mut gesture = SelectionGesture::new();
    click(&mut gesture, &mut t, 1, 1, 1);
    switch_to_alternate(&mut t);
    click(&mut gesture, &mut t, 1, 1, 1);

    assert_eq!(gesture.count, 1);
    assert_eq!(gesture.click.unwrap().screen, ScreenKey::Alternate);
    let primary = t.screens.get(ScreenKey::Primary).unwrap();
    assert_eq!(primary.pages.count_tracked_pins(), tracked);
}

#[test]
fn removed_screen_resets_without_untracking_stale_pin() {
    let mut t = terminal(5, 5, "");
    switch_to_alternate(&mut t);
    let mut gesture = SelectionGesture::new();
    click(&mut gesture, &mut t, 1, 1, 1);
    t.screens.switch_to(ScreenKey::Primary);
    t.screens.remove(ScreenKey::Alternate);
    click(&mut gesture, &mut t, 1, 1, 1);
    assert_eq!(gesture.count, 1);
    assert_eq!(gesture.click.unwrap().screen, ScreenKey::Primary);
}

/// Port of "deinit untracks pin". `reset` does the job of `deinit`.
#[test]
fn reset_untracks_pin() {
    let mut t = terminal(5, 5, "");
    let tracked = t.screen().pages.count_tracked_pins();
    let mut gesture = SelectionGesture::new();
    click(&mut gesture, &mut t, 1, 1, 1);
    assert_eq!(t.screen().pages.count_tracked_pins(), tracked + 1);
    gesture.reset(&mut t);
    assert_eq!(t.screen().pages.count_tracked_pins(), tracked);
}

// Not a Zig test: Zig leaves it to the caller to keep a gesture with its terminal.
#[test]
fn another_terminal_does_not_own_the_click() {
    let (first, mut gesture) = pressed();
    let mut other = terminal(5, 5, "hello");
    assert!(gesture.anchor(&first.screens).is_some());
    assert!(gesture.anchor(&other.screens).is_none());

    // The pin is gone with its terminal, so nothing may read or release it.
    drop(first);
    assert!(gesture.anchor(&other.screens).is_none());
    let event = drag_at(&other, 3, 0, 30.0, 0.0);
    assert!(gesture.drag(&other, event).is_none());
    let event = press_at(&other, 1, 0);
    gesture.press(&mut other, event);
    assert_eq!(gesture.click_count(), 1);
    assert!(gesture.anchor(&other.screens).is_some());
    gesture.reset(&mut other);
}

/// Pins that are not on the screen of `t`. The terminal of the second one is gone.
fn pins_off_screen(t: &Terminal, other: &Terminal) -> [Pin; 5] {
    let dropped = pin(&terminal(5, 5, "gone"), 1, 1);
    let valid = pin(t, 1, 1);
    [
        Pin::default(),
        dropped,
        pin(other, 1, 1),
        Pin { x: 5, ..valid },
        Pin { y: 5, ..valid },
    ]
}

#[test]
fn press_off_screen_ends_the_gesture() {
    let mut t = terminal(5, 5, "one");
    let tracked = t.screen().pages.count_tracked_pins();
    for pin in pins_off_screen(&t, &terminal(5, 5, "other")) {
        for behavior in [
            Behavior::Cell,
            Behavior::Word,
            Behavior::Line,
            Behavior::Output,
        ] {
            // As the first press, and as a repeat of a good one.
            for clicks in 0..2 {
                let mut gesture = SelectionGesture::new();
                click(&mut gesture, &mut t, 1, 0, clicks);
                let event = Press {
                    pin,
                    behaviors: [behavior; 3],
                    ..press_at(&t, 1, 0)
                };
                assert!(gesture.press(&mut t, event).is_none());
                assert_eq!(gesture.click_count(), 0);
                assert!(gesture.anchor(&t.screens).is_none());
                let drag = drag_at(&t, 2, 0, 29.0, 50.0);
                assert!(gesture.drag(&t, drag).is_none());
                assert_eq!(t.screen().pages.count_tracked_pins(), tracked);
            }
        }
    }
}

#[test]
fn drag_off_screen_is_ignored() {
    let mut t = terminal(5, 5, "one");
    for off_screen in pins_off_screen(&t, &terminal(5, 5, "other")) {
        for behavior in [
            Behavior::Cell,
            Behavior::Word,
            Behavior::Line,
            Behavior::Output,
        ] {
            let mut gesture = SelectionGesture::new();
            let event = Press {
                behaviors: [behavior; 3],
                ..press_at(&t, 0, 0)
            };
            gesture.press(&mut t, event);
            let event = Drag {
                pin: off_screen,
                ..drag_at(&t, 0, 0, 29.0, 0.0)
            };
            assert!(gesture.drag(&t, event).is_none());
            assert!(!gesture.dragged());
            assert_eq!(gesture.autoscroll(), Autoscroll::None);
            // The gesture goes on with the next good position.
            let event = drag_at(&t, 2, 0, 29.0, 50.0);
            let selected = gesture.drag(&t, event).is_some();
            // Without a prompt there is no output to select.
            assert_eq!(selected, behavior != Behavior::Output);
            assert!(gesture.dragged());
            gesture.reset(&mut t);
        }
    }
}

#[test]
fn screen_selects_nothing_off_screen() {
    let t = terminal(5, 5, "one");
    let screen = t.screen();
    let valid = pin(&t, 0, 0);
    for pin in pins_off_screen(&t, &terminal(5, 5, "other")) {
        assert!(screen.select_word(pin, &[]).is_none());
        assert!(screen.select_word_between(pin, valid, &[]).is_none());
        assert!(screen.select_word_between(valid, pin, &[]).is_none());
        assert!(screen.select_line(SelectLine::new(pin)).is_none());
        assert!(screen.select_output(pin).is_none());
    }
}

/// A new page can have the address of a freed one. An old pin then compares equal, but its pointer
/// may still not be followed. Only Miri can tell: a pointer without provenance stands for the old
/// one here.
#[test]
fn a_reused_address_is_read_through_the_live_page() {
    use crate::formatter::{Content, Options as Format, ScreenExtra};

    fn old<T>(p: *mut T) -> *mut T {
        std::ptr::without_provenance_mut(p.addr())
    }

    let mut t = terminal(5, 5, "one");
    let valid = pin(&t, 1, 0);
    let stale = Pin {
        node: old(valid.node),
        ..valid
    };

    let untracked = Selection::init(stale, stale, false);
    let kept = Selection::init(valid, valid, false).track(&mut t.screen_mut().pages);
    let (start, end) = (kept.tracked_start().unwrap(), kept.tracked_end().unwrap());
    let tracked = Selection::from_tracked(old(start), old(end), false);
    for sel in [untracked, tracked] {
        let content = Content::Selection(sel);
        let out = t
            .screen()
            .format(&Format::plain(), &ScreenExtra::default(), content);
        assert_eq!(out, "n");
        t.screen_mut().selection = Some(sel);
        let mut state = crate::render::RenderState::new();
        state.begin_update(&mut t);
        assert_eq!(state.row_data[0].selection, Some([1, 1]));
    }
    t.screen_mut().selection = None;

    let screen = t.screen();
    assert_selects(&t, screen.select_word(stale, &[]), (0, 0), (2, 0));
    let between = screen.select_word_between(stale, stale, &[]);
    assert_selects(&t, between, (0, 0), (2, 0));
    let line = screen.select_line(SelectLine::new(stale));
    assert_selects(&t, line, (0, 0), (2, 0));
    assert!(screen.select_output(stale).is_none());

    for behavior in [
        Behavior::Cell,
        Behavior::Word,
        Behavior::Line,
        Behavior::Output,
    ] {
        let mut gesture = SelectionGesture::new();
        let event = Press {
            pin: stale,
            behaviors: [behavior; 3],
            ..press_at(&t, 1, 0)
        };
        gesture.press(&mut t, event);
        let event = Drag {
            pin: stale,
            ..drag_at(&t, 1, 0, 19.0, 50.0)
        };
        let selected = gesture.drag(&t, event).is_some();
        assert_eq!(selected, behavior != Behavior::Output);
        gesture.reset(&mut t);
    }
}
