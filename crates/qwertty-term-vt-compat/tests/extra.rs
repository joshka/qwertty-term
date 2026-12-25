//! The engine features that libghostty has no API for.

use qwertty_term_vt_compat::effect::OnPtyWrite;
use qwertty_term_vt_compat::extra::dnd::{
    DragEvent, DragInput, DropEvent, DropInput, InputError, Motion, Operations, Position,
};
use qwertty_term_vt_compat::extra::notification::NotificationPayload;
use qwertty_term_vt_compat::extra::{lend_pane, tmux};
use qwertty_term_vt_compat::point::{Coordinate, Point};
use qwertty_term_vt_compat::selection::gesture::{Gesture, PressEvent};
use qwertty_term_vt_compat::{RenderState, Terminal};

#[derive(Default)]
struct Pty(Vec<u8>);

impl OnPtyWrite for Pty {
    fn on_pty_write<'t>(&mut self, terminal: &'t Terminal<'_>, data: &'t [u8]) {
        assert_eq!(terminal.cols().ok(), Some(20));
        self.0.extend_from_slice(data);
    }
}

fn terminal() -> Terminal<'static> {
    let mut terminal = Terminal::new(20, 4).unwrap();
    let effects = terminal.register_effects(Pty::default()).unwrap();
    effects.with_on_pty_write().unwrap();
    terminal
}

fn written(terminal: &mut Terminal<'_>) -> String {
    let pty = terminal.effect_handler_mut::<Pty>().unwrap();
    String::from_utf8(std::mem::take(&mut pty.0)).unwrap()
}

fn text() -> Motion {
    Motion {
        operations: Operations {
            copy: true,
            r#move: false,
        },
        mimes: vec![b"text/plain".to_vec()],
        ..Motion::default()
    }
}

const ACCEPT_TEXT: &[u8] = b"\x1b]72;t=a;text/plain\x1b\\";

#[test]
fn a_program_gets_dropped_text() {
    let mut terminal = terminal();
    terminal.enable_drops(true);
    terminal.vt_write(ACCEPT_TEXT);
    let events = terminal.take_drop_events();
    let mimes = vec![b"text/plain".to_vec()];
    let accepting = true;
    assert_eq!(events, [DropEvent::Registration { accepting, mimes }]);

    terminal.drop_input(DropInput::Drop(text())).unwrap();
    assert!(written(&mut terminal).contains("text/plain"));

    terminal.vt_write(b"\x1b]72;t=r:x=1\x1b\\");
    let events = terminal.take_drop_events();
    let [DropEvent::DataRequest { id, mime, .. }] = &events[..] else {
        panic!("{events:?}");
    };
    assert_eq!(mime, b"text/plain");
    let bytes = b"hello".to_vec();
    terminal
        .drop_input(DropInput::Data { id: *id, bytes })
        .unwrap();
    terminal.drop_input(DropInput::End(*id)).unwrap();
    assert!(written(&mut terminal).contains("aGVsbG8"));
}

#[test]
fn drops_are_ignored_unless_enabled() {
    let mut terminal = terminal();
    terminal.vt_write(ACCEPT_TEXT);
    assert!(terminal.take_drop_events().is_empty());
    let dropped = terminal.drop_input(DropInput::Drop(text()));
    assert_eq!(dropped, Err(InputError::Inactive));
    assert_eq!(written(&mut terminal), "");
}

#[test]
fn a_program_learns_of_drag_gestures() {
    let mut terminal = terminal();
    let gesture = || DragInput::Gesture(Position::default());
    assert_eq!(terminal.drag_input(gesture()), Err(InputError::Inactive));
    terminal.enable_drags(true);
    terminal.vt_write(b"\x1b]72;t=o:x=1\x1b\\");
    assert_eq!(terminal.take_drag_events(), [DragEvent::Offers(true)]);
    terminal.drag_input(gesture()).unwrap();
    assert!(written(&mut terminal).starts_with("\x1b]72;t=o"));
}

#[test]
fn registered_glyphs_can_be_read_until_the_protocol_is_off() {
    // A triangle with corners at (0, 0), (500, 1000) and (1000, 0).
    const REGISTER: &[u8] = b"\x1b_25a1;r;cp=e0a0;AAEAAAAAA+gD6AACAAABAQEAAAH0AfQAAAPo/Bg=\x1b\\";
    let mut terminal = terminal();
    terminal.vt_write(REGISTER);
    assert!(terminal.registered_glyph('\u{e0a0}').is_none());

    terminal.enable_glyph_protocol(true).unwrap();
    let before = terminal.glyph_generation();
    terminal.vt_write(REGISTER);
    assert_ne!(terminal.glyph_generation(), before);
    let glyph = terminal.registered_glyph('\u{e0a0}').expect("registered");
    let points = glyph.outline.points.iter().map(|p| (p.x, p.y));
    assert!(points.eq([(0, 0), (500, 1000), (1000, 0)]));
    assert!(written(&mut terminal).starts_with("\x1b_25a1;r"));

    terminal.enable_glyph_protocol(false).unwrap();
    assert!(terminal.registered_glyph('\u{e0a0}').is_none());
}

#[test]
fn kitty_notifications_are_ignored_unless_enabled() {
    let mut terminal = terminal();
    let input = b"\x1b]99;i=1:p=body:x=\xff;w\xc3\xb6rld\x07\x1b]99;i=1:p=?;\x1b\\";
    terminal.vt_write(input);
    terminal.enable_kitty_notifications(true);
    assert!(terminal.take_kitty_notifications().is_empty());
    terminal.vt_write(input);
    let parts = terminal.take_kitty_notifications();
    let kinds: Vec<_> = parts.iter().map(|part| part.payload_type()).collect();
    assert_eq!(
        kinds,
        [NotificationPayload::Body, NotificationPayload::Query]
    );
    assert_eq!((parts[0].id(), &*parts[0].payload), (Some("1"), "wörld"));
    assert!(terminal.take_kitty_notifications().is_empty());
    assert_eq!(written(&mut terminal), "");
}

/// Feed tmux's side of a session with one pane, and return its viewer.
fn tmux_session(terminal: &mut Terminal<'_>) -> tmux::Viewer {
    terminal.enable_tmux(true);
    let mut viewer = None;
    let mut commands = 0;
    let mut say = |terminal: &mut Terminal<'_>, text: &str| {
        terminal.vt_write(text.as_bytes());
        for notification in terminal.take_tmux_notifications() {
            if notification == tmux::Notification::Enter {
                viewer = Some(terminal.tmux_viewer());
            }
            let actions = viewer.as_mut().unwrap().next(notification);
            commands += actions
                .iter()
                .filter(|action| matches!(action, tmux::viewer::Action::Command(_)))
                .count();
        }
    };
    say(terminal, "\x1bP1000p%begin 1 1 0\r\n%end 1 1 0\r\n");
    say(terminal, "%session-changed $0 main\r\n");
    // The replies to the viewer's commands. Only the window list has to be right.
    say(terminal, "%begin 2 2 1\r\n3.5a\r\n%end 2 2 1\r\n");
    say(
        terminal,
        "%begin 3 3 1\r\n$0 @0 20 4 e95d,20x4,0,0,0\r\n%end 3 3 1\r\n",
    );
    for id in 4..12 {
        say(
            terminal,
            &format!("%begin {id} {id} 1\r\n%end {id} {id} 1\r\n"),
        );
    }
    say(terminal, "%output %0 \\033[1mpane\\033[0m text\r\n");
    assert!(commands > 0);
    viewer.unwrap()
}

#[test]
fn tmux_panes_are_terminals() {
    let mut terminal = terminal();
    let mut viewer = tmux_session(&mut terminal);
    let window = viewer.windows()[0].id;
    let rects = viewer.pane_rects(window);
    assert_eq!((rects.len(), rects[0].width, rects[0].height), (1, 20, 4));
    let pane = viewer.pane_mut(rects[0].pane_id).unwrap();

    let mut render = RenderState::new().unwrap();
    let (cols, column) = lend_pane(pane, |terminal| {
        render.update(terminal).unwrap();
        (terminal.cols().unwrap(), terminal.cursor_x().unwrap())
    })
    .unwrap();
    assert_eq!((cols, column), (20, 9));

    // The pane has its terminal back, and can be used again.
    assert_eq!(pane.terminal().cols(), 20);
    assert!(lend_pane(pane, |terminal| terminal.cursor_x().unwrap() == 9).unwrap());
}

/// Lifetimes keep everything else from outliving the loan.
#[test]
fn a_gesture_does_not_keep_a_lent_pane() {
    let mut terminal = terminal();
    let mut viewer = tmux_session(&mut terminal);
    let pane = viewer.pane_mut(0).unwrap();
    let mut gesture = Gesture::new().unwrap();
    let mut press = PressEvent::new().unwrap();
    let origin = Point::Active(Coordinate { x: 0, y: 0 });
    let clicks = |gesture: &Gesture<'_>, terminal: &Terminal<'_>| {
        gesture.query(terminal).click_count().unwrap()
    };
    lend_pane(pane, |terminal| {
        let cell = terminal.grid_ref(origin).unwrap();
        press.apply(&mut gesture, terminal, cell).unwrap();
        assert_eq!(clicks(&gesture, terminal), 1);
    })
    .unwrap();
    assert_eq!(clicks(&gesture, &terminal), 0);
    drop(viewer);

    let cell = terminal.grid_ref(origin).unwrap();
    press.apply(&mut gesture, &terminal, cell).unwrap();
    assert_eq!(clicks(&gesture, &terminal), 1);
}

#[test]
fn a_panic_returns_the_pane() {
    let mut terminal = terminal();
    let mut viewer = tmux_session(&mut terminal);
    let pane = viewer.pane_mut(0).unwrap();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = lend_pane(pane, |_| panic!("while drawing"));
    }));
    assert!(result.is_err());
    assert_eq!(pane.terminal().cols(), 20);
}
