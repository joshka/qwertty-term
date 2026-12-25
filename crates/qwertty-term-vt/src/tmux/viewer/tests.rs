//! Unit tests for the headless tmux Viewer model. These mirror the inline
//! `test`s in upstream `viewer.zig` (immediate exit, session-changed reset,
//! initial capture flow, layout change, and the queue-gating of command
//! emission), plus qwertty-term-specific assertions for `%output` routing and
//! `list-panes` state parsing.

use super::*;
use crate::point::Tag;
use crate::tmux::control::ControlParser;

// ---- notification builders -------------------------------------------------

fn block_end(s: &str) -> Notification {
    Notification::BlockEnd(s.as_bytes().to_vec())
}

fn session_changed(id: usize) -> Notification {
    Notification::SessionChanged {
        id,
        name: b"session".to_vec(),
    }
}

fn output(pane_id: usize, data: &str) -> Notification {
    Notification::Output {
        pane_id,
        data: data.as_bytes().to_vec(),
    }
}

fn layout_change(window_id: usize, layout: &str) -> Notification {
    Notification::LayoutChange {
        window_id,
        layout: layout.as_bytes().to_vec(),
        visible_layout: layout.as_bytes().to_vec(),
        raw_flags: b"*".to_vec(),
    }
}

fn window_pane_changed(window_id: usize, pane_id: usize) -> Notification {
    Notification::WindowPaneChanged { window_id, pane_id }
}

// ---- action assertions -----------------------------------------------------

fn command_bytes(actions: &[Action]) -> Option<Vec<u8>> {
    actions.iter().find_map(|a| match a {
        Action::Command(b) => Some(b.clone()),
        _ => None,
    })
}

fn has_windows_changed(actions: &[Action]) -> bool {
    actions.iter().any(|a| matches!(a, Action::WindowsChanged))
}

fn has_exit(actions: &[Action]) -> bool {
    actions.iter().any(|a| matches!(a, Action::Exit))
}

fn has_command(actions: &[Action]) -> bool {
    actions.iter().any(|a| matches!(a, Action::Command(_)))
}

fn bytes_contains(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

/// Drive a Viewer from `Enter` to steady state with a single window whose
/// layout is `layout` (with checksum), returning the Viewer. The window listing
/// response uses session `$0`, window `@0`, size `83x44`.
fn viewer_with_window(layout: &str) -> Viewer {
    let mut v = Viewer::new(Colors::default());
    // Startup block.
    let a = v.next(block_end(""));
    assert!(a.is_empty());
    // Session id -> queues tmux_version (display-message) + list-windows.
    let a = v.next(session_changed(0));
    assert!(bytes_contains(
        &command_bytes(&a).unwrap(),
        b"display-message"
    ));
    // Version response -> list-windows sent.
    let a = v.next(block_end("3.5a"));
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"list-windows"));
    // Window list -> parse, WindowsChanged + first capture-pane.
    let line = format!("$0 @0 83 44 {layout}");
    let a = v.next(block_end(&line));
    assert!(has_windows_changed(&a));
    assert!(has_command(&a));
    v
}

// ---- tests -----------------------------------------------------------------

#[test]
fn immediate_exit() {
    let mut v = Viewer::new(Colors::default());
    let a = v.next(Notification::Exit);
    assert!(has_exit(&a));
    assert!(v.is_defunct());
    // A defunct viewer ignores all further input.
    let a = v.next(Notification::Exit);
    assert!(a.is_empty());
}

#[test]
fn startup_advances_through_states() {
    let mut v = Viewer::new(Colors::default());
    // StartupBlock: only a block advances us; other notifications are ignored.
    assert!(v.next(Notification::SessionsChanged).is_empty());
    assert!(v.next(block_end("")).is_empty());
    // StartupSession: session-changed records the id and queues startup commands.
    let a = v.next(session_changed(42));
    assert_eq!(v.session_id(), 42);
    assert!(bytes_contains(
        &command_bytes(&a).unwrap(),
        b"display-message"
    ));
}

#[test]
fn initial_flow_builds_tree_and_routes_output() {
    // Vertical split of two panes: pane 0 (83x20) over pane 1 (83x23).
    let layout = "027b,83x44,0,0[83x20,0,0,0,83x23,0,21,1]";
    let mut v = viewer_with_window(layout);

    assert_eq!(v.windows().len(), 1);
    assert_eq!(v.windows()[0].id, 0);
    assert_eq!(v.pane_count(), 2);
    assert!(v.pane(0).is_some());
    assert!(v.pane(1).is_some());
    assert_eq!(v.tmux_version(), b"3.5a");

    // Pane geometry is flattened from the layout tree.
    let rects = v.pane_rects(0);
    assert_eq!(rects.len(), 2);
    assert_eq!(
        rects[0],
        PaneRect {
            pane_id: 0,
            x: 0,
            y: 0,
            width: 83,
            height: 20
        }
    );
    assert_eq!(
        rects[1],
        PaneRect {
            pane_id: 1,
            x: 0,
            y: 21,
            width: 83,
            height: 23
        }
    );

    // Drain the capture-pane queue. Order: pane 0 {H,V primary; H,V alt}, then
    // pane 1, then a single list-panes (pane_state). The visible-primary
    // captures are applied to the pane's terminal.
    // H0(primary): front was emitted by viewer_with_window; feed its response.
    let a = v.next(block_end("")); // H0 primary response -> V0 primary command
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"-t %0"));
    assert!(!bytes_contains(&command_bytes(&a).unwrap(), b"-a "));

    let a = v.next(block_end("visible-zero")); // V0 primary -> H0 alt command
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"-t %0"));
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"-a "));
    assert!(
        v.pane(0)
            .unwrap()
            .terminal()
            .plain_string()
            .contains("visible-zero")
    );

    let a = v.next(block_end("")); // H0 alt -> V0 alt
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"-a "));
    let a = v.next(block_end("")); // V0 alt -> H1 primary
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"-t %1"));
    let a = v.next(block_end("")); // H1 primary -> V1 primary
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"-t %1"));
    v.next(block_end("visible-one")); // V1 primary -> H1 alt
    assert!(
        v.pane(1)
            .unwrap()
            .terminal()
            .plain_string()
            .contains("visible-one")
    );
    let _ = v.next(block_end("")); // H1 alt -> V1 alt
    let a = v.next(block_end("")); // V1 alt -> list-panes command
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"list-panes"));

    // Respond to list-panes for pane 0; state is parsed and stored.
    let panes_line = "%0;5;7;1;block;;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;0;";
    let a = v.next(block_end(panes_line));
    // Queue is now empty: no further command.
    assert!(!has_command(&a));
    assert_eq!(
        v.pane(0).unwrap().state(),
        Some(&PaneState {
            cursor_x: 5,
            cursor_y: 7,
            cursor_visible: true,
            cursor_shape: "block".to_string(),
            alternate_on: false,
        })
    );
    // The cursor state is APPLIED to the pane terminal on attach, not just parsed.
    let cur = v.pane(0).unwrap().terminal().snapshot().cursor;
    assert_eq!(
        (cur.col, cur.row),
        (5, 7),
        "list-panes cursor position must be applied to the pane terminal"
    );

    // Live %output is routed to the right pane's terminal.
    let a = v.next(output(0, " live"));
    assert!(a.is_empty());
    assert!(
        v.pane(0)
            .unwrap()
            .terminal()
            .plain_string()
            .contains("live")
    );

    // %output for an untracked pane is dropped.
    let a = v.next(output(999, "ignored"));
    assert!(a.is_empty());

    // Exit tears down.
    let a = v.next(Notification::Exit);
    assert!(has_exit(&a));
    assert!(v.is_defunct());
}

#[test]
fn session_changed_resets_state() {
    let layout = "027b,83x44,0,0[83x20,0,0,0,83x23,0,21,1]";
    let mut v = viewer_with_window(layout);
    assert_eq!(v.pane_count(), 2);
    assert_eq!(v.tmux_version(), b"3.5a");

    // A new session resets everything but preserves the version, emits an
    // empty-windows signal, and restarts list-windows.
    let a = v.next(session_changed(2));
    assert!(has_windows_changed(&a));
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"list-windows"));
    assert_eq!(v.session_id(), 2);
    assert_eq!(v.windows().len(), 0);
    assert_eq!(v.pane_count(), 0);
    assert_eq!(v.tmux_version(), b"3.5a");

    // The new session's window list rebuilds the tree.
    let a = v.next(block_end(
        "$2 @1 83 44 027b,83x44,0,0[83x20,0,0,0,83x23,0,21,1]",
    ));
    assert!(has_windows_changed(&a));
    assert_eq!(v.windows().len(), 1);
    assert_eq!(v.windows()[0].id, 1);
    assert_eq!(v.pane_count(), 2);
}

#[test]
fn window_add_refreshes_window_list() {
    let layout = "b7dd,83x44,0,0,0"; // single pane 0
    let mut v = viewer_with_window(layout);
    // Drain the pane-0 capture + state queue (4 captures + 1 list-panes).
    for _ in 0..5 {
        v.next(block_end(""));
    }
    // A window-add queues (and, since the queue is now empty, immediately
    // sends) a fresh list-windows.
    let a = v.next(Notification::WindowAdd { id: 1 });
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"list-windows"));
}

#[test]
fn layout_change_adds_and_prunes_panes() {
    let layout = "b7dd,83x44,0,0,0"; // single pane 0
    let mut v = viewer_with_window(layout);
    assert_eq!(v.pane_count(), 1);
    assert!(v.pane(0).is_some());

    // Drain the single-pane capture + state queue so the queue is empty.
    for _ in 0..5 {
        v.next(block_end(""));
    }

    // A layout change that splits window 0 into panes 0 and 2.
    let a = v.next(layout_change(0, "e07b,83x44,0,0[83x22,0,0,0,83x21,0,23,2]"));
    assert!(has_windows_changed(&a));
    // Queue was empty, so the first capture command for the new pane is emitted.
    assert!(bytes_contains(&command_bytes(&a).unwrap(), b"-t %2"));
    assert_eq!(v.pane_count(), 2);
    assert!(v.pane(0).is_some()); // reused
    assert!(v.pane(2).is_some()); // new
    assert!(v.pane(1).is_none());
}

#[test]
fn layout_change_does_not_emit_command_when_queue_busy() {
    let layout = "b7dd,83x44,0,0,0"; // single pane 0
    let mut v = viewer_with_window(layout);
    // Do NOT drain the capture queue: a command is still in flight.

    let a = v.next(layout_change(0, "e07b,83x44,0,0[83x22,0,0,0,83x21,0,23,2]"));
    assert!(has_windows_changed(&a));
    // A command is in flight, so no new command is emitted.
    assert!(!has_command(&a));
    assert_eq!(v.pane_count(), 2);
}

#[test]
fn layout_change_for_unknown_window_is_ignored() {
    let layout = "b7dd,83x44,0,0,0";
    let mut v = viewer_with_window(layout);
    for _ in 0..5 {
        v.next(block_end(""));
    }
    let before = v.pane_count();
    let a = v.next(layout_change(
        999,
        "e07b,83x44,0,0[83x22,0,0,0,83x21,0,23,2]",
    ));
    assert!(a.is_empty());
    assert_eq!(v.pane_count(), before);
    assert!(!v.is_defunct());
}

#[test]
fn exit_during_steady_state_becomes_defunct() {
    let layout = "b7dd,83x44,0,0,0";
    let mut v = viewer_with_window(layout);
    let a = v.next(Notification::Exit);
    assert!(has_exit(&a));
    assert!(v.is_defunct());
    // Ignored thereafter.
    assert!(v.next(output(0, "x")).is_empty());
}

#[test]
fn ignored_steady_state_notifications_are_noops() {
    let layout = "b7dd,83x44,0,0,0";
    let mut v = viewer_with_window(layout);
    for _ in 0..5 {
        v.next(block_end(""));
    }
    // These are explicitly ignored in steady state (no actions, no state change).
    assert!(v.next(Notification::SessionsChanged).is_empty());
    assert!(
        v.next(Notification::WindowRenamed {
            id: 0,
            name: b"x".to_vec()
        })
        .is_empty()
    );
    assert!(
        v.next(Notification::WindowPaneChanged {
            window_id: 0,
            pane_id: 0
        })
        .is_empty()
    );
    assert!(
        v.next(Notification::ClientDetached {
            client: b"/dev/tty".to_vec()
        })
        .is_empty()
    );
    assert_eq!(v.pane_count(), 1);
}

#[test]
fn layout_change_resizes_existing_pane_terminal() {
    // A split / close / window resize re-lays-out; an EXISTING pane's terminal
    // must follow its new layout size, not stay frozen at its create-time size
    // (the "contents don't resize in tmux mode" bug).
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    let t = v.pane(0).unwrap().terminal();
    assert_eq!((t.screen().pages.cols(), t.screen().pages.rows()), (83, 44));

    // tmux re-lays-out the same pane at a smaller size (e.g. after a split).
    v.next(layout_change(0, &checksummed("40x30,0,0,0")));
    let t = v.pane(0).unwrap().terminal();
    assert_eq!(
        (t.screen().pages.cols(), t.screen().pages.rows()),
        (40, 30),
        "existing pane terminal must resize to the new layout size"
    );
}

/// The size in pixels at which a pane draws each of its images.
fn drawn(v: &Viewer, pane: usize) -> Vec<(u32, u32)> {
    let window = v.pane(pane).unwrap().terminal().snapshot_window(0);
    let size = |p: &crate::kitty::render::RenderImagePlacement| (p.dest_width, p.dest_height);
    window.kitty_placements.iter().map(size).collect()
}

/// A red pixel, scaled to 4x2 cells.
const IMAGE: &str = "\x1b_Ga=T,f=24,s=1,v=1,i=1,c=4,r=2;/wAA\x1b\\";

#[test]
fn panes_draw_images_at_their_cell_size() {
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    v.next(output(0, IMAGE));
    assert_eq!(drawn(&v, 0), [], "no cell size yet");

    v.set_cell_size(10, 20);
    assert_eq!(drawn(&v, 0), [(40, 40)]);
    v.next(layout_change(0, &checksummed("40x30,0,0,0")));
    assert_eq!(drawn(&v, 0), [(40, 40)], "after a resize");

    // Zoom one pane.
    v.pane_mut(0).unwrap().set_cell_size(12, 24);
    assert_eq!(drawn(&v, 0), [(48, 48)]);
    v.next(layout_change(0, &checksummed("50x30,0,0,0")));
    assert_eq!(drawn(&v, 0), [(48, 48)], "a resize keeps the zoom");
}

#[test]
fn a_new_pane_has_the_cell_size() {
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    v.set_cell_size(10, 20);
    v.next(layout_change(
        0,
        &checksummed("83x44,0,0{41x44,0,0,0,41x44,42,0,7}"),
    ));
    v.next(output(7, IMAGE));
    assert_eq!(drawn(&v, 7), [(40, 40)]);

    // A pane on its alternate screen starts over with an empty terminal.
    let pane = v.pane_mut(7).unwrap();
    clear_terminal(&mut pane.stream);
    v.next(output(7, IMAGE));
    assert_eq!(drawn(&v, 7), [(40, 40)], "after starting over");
}

#[test]
fn panes_accept_png_but_no_files() {
    use base64::Engine as _;
    let base64 = |data: &[u8]| base64::engine::general_purpose::STANDARD.encode(data);
    let mut png = Vec::new();
    let mut encoder = png::Encoder::new(&mut png, 1, 1);
    encoder.set_color(png::ColorType::Rgba);
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(&[1, 2, 3, 255]).unwrap();
    writer.finish().unwrap();
    let path = std::env::temp_dir().join(format!("qt-tmux-{}.png", std::process::id()));
    std::fs::write(&path, &png).unwrap();

    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    v.set_cell_size(10, 20);
    let name = base64(path.to_str().unwrap().as_bytes());
    v.next(output(0, &format!("\x1b_Ga=T,f=100,t=f,i=1;{name}\x1b\\")));
    assert_eq!(drawn(&v, 0), [], "tmux can be on another machine");
    v.next(output(
        0,
        &format!("\x1b_Ga=T,f=100,i=2;{}\x1b\\", base64(&png)),
    ));
    assert_eq!(drawn(&v, 0), [(1, 1)]);
    std::fs::remove_file(path).unwrap();
}

// ---- send-keys (ADR 006 slice 5d input) ------------------------------------

/// A full checksummed layout string for `body` (mirrors the smoke helper).
fn checksummed(body: &str) -> String {
    let c = crate::tmux::Checksum::calculate(body.as_bytes()).as_string();
    format!("{},{}", String::from_utf8_lossy(&c), body)
}

/// Feed empty block responses until the capture-pane/list-panes queue drains to
/// an idle steady state (no further command emitted).
fn drain_to_idle(v: &mut Viewer) {
    for _ in 0..100 {
        if !has_command(&v.next(block_end(""))) {
            return;
        }
    }
    panic!("command queue did not drain to idle");
}

#[test]
fn send_keys_emits_hex_send_keys_for_a_known_pane_when_idle() {
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    // Idle queue: the send-keys command is emitted immediately. "hi\r" -> the
    // bytes h(68) i(69) CR(d), each a hex arg to `send-keys -H`.
    let a = v.send_keys(0, b"hi\r");
    let cmd = command_bytes(&a).expect("send-keys command");
    assert!(
        bytes_contains(&cmd, b"send-keys -t %0 -H 68 69 d\n"),
        "unexpected send-keys bytes: {:?}",
        String::from_utf8_lossy(&cmd)
    );
}

#[test]
fn send_keys_sends_bytes_and_not_characters() {
    let mut v = idle_viewer();
    let command = command_bytes(&v.send_keys(0, "\x1bé日".as_bytes())).unwrap();
    assert_eq!(command, b"send-keys -t %0 -H 1b c3 a9 e6 97 a5\n");
    v.next(block_end(""));
    let command = command_bytes(&v.send_keys(0, b"\xe9\0\xff")).unwrap();
    assert_eq!(command, b"send-keys -t %0 -H e9 0 ff\n");
    let queued = format!("{:?}", v.command_queue);
    assert!(queued.contains("Private(3 bytes)"), "{queued}");
}

#[test]
fn long_input_is_split_and_stays_in_order() {
    let mut v = idle_viewer();
    let input: Vec<u8> = (0..20_000u32).map(|i| (i % 251) as u8).collect();
    let mut next = command_bytes(&v.send_keys(0, &input));
    assert!(v.send_keys(0, b"!").is_empty());

    let mut sent = Vec::new();
    let mut commands = 0;
    while let Some(command) = next {
        commands += 1;
        let command = String::from_utf8(command).unwrap();
        let mut lines: Vec<_> = command.lines().collect();
        if lines.len() > 1 {
            assert_eq!(lines.pop(), Some("display-message -p all-sent"));
        }
        for line in &lines {
            let keys = line.strip_prefix("send-keys -t %0 -H ").unwrap().split(' ');
            let start = sent.len();
            sent.extend(keys.map(|key| u8::from_str_radix(key, 16).unwrap()));
            assert!(sent.len() - start <= 256);
        }
        // Whatever the responses say, the next command waits for the last one.
        for _ in 1..lines.len() {
            assert!(v.next(block_end("")).is_empty());
        }
        if lines.len() > 1 {
            let error = Notification::BlockErr(b"can't find pane".to_vec());
            assert!(v.next(error).is_empty());
            next = command_bytes(&v.next(block_end("all-sent")));
        } else {
            next = command_bytes(&v.next(block_end("")));
        }
    }
    assert_eq!(commands, 4);
    assert!(sent == [&input[..], b"!"].concat());
}

#[test]
fn send_keys_defers_while_a_command_is_in_flight() {
    // A capture command is in flight straight after startup (queue non-empty).
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    // The send-keys is queued behind it, so nothing is emitted right now.
    assert!(!has_command(&v.send_keys(0, b"x")));
    // Draining the capture queue eventually emits the deferred send-keys, and
    // its %begin/%end reply correlates (queue advances, no panic).
    let mut saw = false;
    for _ in 0..100 {
        let a = v.next(block_end(""));
        match command_bytes(&a) {
            Some(cmd) if bytes_contains(&cmd, b"send-keys -t %0 -H 78\n") => {
                saw = true;
                break;
            }
            Some(_) => continue,
            None => break,
        }
    }
    assert!(saw, "deferred send-keys was never emitted");
}

#[test]
fn send_keys_ignores_unknown_pane_pre_steady_and_empty_input() {
    // Not yet in steady state: no command.
    let mut fresh = Viewer::new(Colors::default());
    assert!(fresh.send_keys(0, b"x").is_empty());
    // Steady state, but an unknown pane id or empty input yields no command.
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    assert!(v.send_keys(999, b"x").is_empty());
    assert!(v.send_keys(0, b"").is_empty());
}

// ---- structural writes: split-window / new-window / kill-pane (slice 5e) ---

#[test]
fn split_window_emits_orientation_and_before_flags() {
    // Horizontal (left/right, `-h`), new pane after (no `-b`).
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    let cmd = command_bytes(&v.split_window(0, true, false)).expect("split command");
    assert!(
        bytes_contains(&cmd, b"split-window -t %0 -h\n"),
        "unexpected split bytes: {:?}",
        String::from_utf8_lossy(&cmd)
    );

    // Vertical (top/bottom, `-v`), new pane before (`-b`).
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    let cmd = command_bytes(&v.split_window(0, false, true)).expect("split command");
    assert!(
        bytes_contains(&cmd, b"split-window -t %0 -v -b\n"),
        "unexpected split bytes: {:?}",
        String::from_utf8_lossy(&cmd)
    );
}

#[test]
fn kill_pane_emits_targeted_kill() {
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    let cmd = command_bytes(&v.kill_pane(0)).expect("kill command");
    assert!(
        bytes_contains(&cmd, b"kill-pane -t %0\n"),
        "unexpected kill bytes: {:?}",
        String::from_utf8_lossy(&cmd)
    );
}

#[test]
fn kill_window_emits_targeted_kill_and_queues_a_list_windows_refresh() {
    // A tab close on a tmux-managed tab (gap 1) → `kill-window -t @<w>`.
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    let cmd = command_bytes(&v.kill_window(0)).expect("kill-window command");
    assert!(
        bytes_contains(&cmd, b"kill-window -t @0\n"),
        "unexpected kill-window bytes: {:?}",
        String::from_utf8_lossy(&cmd)
    );
    // tmux signals the window's removal with an undecoded
    // `%window-close`/`%unlinked-window-close`, so the write's %begin/%end reply
    // must queue a `list-windows` refresh to reconcile the tab away (I3).
    let refresh = command_bytes(&v.next(block_end(""))).expect("follow-up refresh");
    assert!(
        bytes_contains(&refresh, b"list-windows"),
        "kill-window must queue a list-windows refresh, got: {:?}",
        String::from_utf8_lossy(&refresh)
    );
}

#[test]
fn kill_pane_queues_a_list_windows_refresh_for_the_last_pane_collapse() {
    // kill-pane of a window's *last* pane closes the window (undecoded
    // `%window-close`), so kill-pane also queues a list-windows refresh so the
    // collapse-to-tab-close reconciles (gap 1 "collapse-to-tab-close").
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    command_bytes(&v.kill_pane(0)).expect("kill-pane command");
    let refresh = command_bytes(&v.next(block_end(""))).expect("follow-up refresh");
    assert!(
        bytes_contains(&refresh, b"list-windows"),
        "kill-pane must queue a list-windows refresh, got: {:?}",
        String::from_utf8_lossy(&refresh)
    );
}

#[test]
fn kill_window_guards_pre_steady_and_unknown_window() {
    // Not yet in steady state: no command.
    let mut fresh = Viewer::new(Colors::default());
    assert!(fresh.kill_window(0).is_empty());
    // Steady state, but an unknown window id yields no command.
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    assert!(v.kill_window(999).is_empty());
}

#[test]
fn pane_history_capture_builds_scrollback() {
    // Attaching to an existing session: the `capture-pane` history response must
    // be fed into the pane so its scrollback exists (else you can only scroll
    // into %output-fed lines). The pane is 44 rows; feed 60 history lines.
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    let history: String = (1..=60)
        .map(|i| format!("LINE-{i}"))
        .collect::<Vec<_>>()
        .join("\n");
    // The first queued capture is PaneHistory; feed it as the block response.
    v.next(block_end(&history));
    let t = v.pane(0).expect("pane 0").terminal();
    assert!(
        t.scrollback_len() > 0,
        "history capture must build pane scrollback, got scrollback_len=0"
    );
}

#[test]
fn resize_pane_emits_targeted_resize_and_guards() {
    // A divider drag on a tmux tab (I3) → `resize-pane -t %<id> -x/-y <cells>`.
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    let cmd = command_bytes(&v.resize_pane(0, Some(40), None)).expect("resize-pane command");
    assert!(
        bytes_contains(&cmd, b"resize-pane -t %0 -x 40\n"),
        "unexpected resize bytes: {:?}",
        String::from_utf8_lossy(&cmd)
    );
    // Height variant.
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    let cmd = command_bytes(&v.resize_pane(0, None, Some(20))).expect("resize-pane command");
    assert!(bytes_contains(&cmd, b"resize-pane -t %0 -y 20\n"));
    // Guards: no dimension, unknown pane, and pre-steady all yield nothing.
    assert!(v.resize_pane(0, None, None).is_empty());
    assert!(v.resize_pane(999, Some(10), None).is_empty());
    let mut fresh = Viewer::new(Colors::default());
    assert!(fresh.resize_pane(0, Some(10), None).is_empty());
}

#[test]
fn detach_client_emits_bare_detach_and_guards_pre_steady() {
    // Orphan teardown (I1): closing the last tmux tab detaches the -CC client.
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    let cmd = command_bytes(&v.detach_client()).expect("detach-client command");
    assert!(
        bytes_contains(&cmd, b"detach-client\n"),
        "unexpected detach-client bytes: {:?}",
        String::from_utf8_lossy(&cmd)
    );
    // Its %begin/%end reply carries nothing to apply and queues no follow-up
    // (unlike kill-*); tmux's own `%exit` drives teardown.
    assert!(
        v.next(block_end("")).is_empty(),
        "detach-client reply should queue nothing"
    );
    // Not yet in steady state: no command.
    let mut fresh = Viewer::new(Colors::default());
    assert!(fresh.detach_client().is_empty());
}

#[test]
fn new_window_emits_bare_new_window() {
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    let cmd = command_bytes(&v.new_window()).expect("new-window command");
    assert!(
        bytes_contains(&cmd, b"new-window\n"),
        "unexpected new-window bytes: {:?}",
        String::from_utf8_lossy(&cmd)
    );
}

#[test]
fn structural_writes_thread_through_the_command_queue() {
    // A capture command is in flight straight after startup (queue non-empty),
    // so a split enqueues behind it and emits nothing right now — proving the
    // write correlates through the same in-flight queue as reads.
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    assert!(!has_command(&v.split_window(0, true, false)));
    // Draining the capture queue eventually emits the deferred split.
    let mut saw = false;
    for _ in 0..100 {
        let a = v.next(block_end(""));
        match command_bytes(&a) {
            Some(cmd) if bytes_contains(&cmd, b"split-window -t %0 -h\n") => {
                saw = true;
                break;
            }
            Some(_) => continue,
            None => break,
        }
    }
    assert!(saw, "deferred split-window was never emitted");
}

#[test]
fn structural_writes_guard_pre_steady_and_unknown_pane() {
    // Not yet in steady state: no command from any structural write.
    let mut fresh = Viewer::new(Colors::default());
    assert!(fresh.split_window(0, true, false).is_empty());
    assert!(fresh.kill_pane(0).is_empty());
    assert!(fresh.new_window().is_empty());
    // Steady state, but an unknown pane id yields no split/kill command.
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    assert!(v.split_window(999, true, false).is_empty());
    assert!(v.kill_pane(999).is_empty());
}

// ---- focus sync: select-pane + active-pane tracking (slice 5e) -------------

#[test]
fn window_pane_changed_updates_active_pane() {
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    assert_eq!(
        v.active_pane(),
        None,
        "no active pane until tmux reports one"
    );
    v.next(window_pane_changed(0, 0));
    assert_eq!(v.active_pane(), Some(0), "tmux's active pane is tracked");
}

#[test]
fn select_pane_emits_targeted_select_and_sets_active_optimistically() {
    // A 1x2 split so panes 0 and 1 both exist.
    let mut v = viewer_with_window(&checksummed("83x44,0,0[83x20,0,0,0,83x23,0,21,1]"));
    drain_to_idle(&mut v);
    let cmd = command_bytes(&v.select_pane(1)).expect("select command");
    assert!(
        bytes_contains(&cmd, b"select-pane -t %1\n"),
        "unexpected select bytes: {:?}",
        String::from_utf8_lossy(&cmd)
    );
    // Active pane set optimistically so tmux's echoing %window-pane-changed is a
    // no-op (no focus bounce).
    assert_eq!(v.active_pane(), Some(1));
}

#[test]
fn select_pane_is_idempotent_and_guarded() {
    // Not in steady state: nothing.
    let mut fresh = Viewer::new(Colors::default());
    assert!(fresh.select_pane(0).is_empty());

    let mut v = viewer_with_window(&checksummed("83x44,0,0[83x20,0,0,0,83x23,0,21,1]"));
    drain_to_idle(&mut v);
    // Unknown pane → no command.
    assert!(v.select_pane(999).is_empty());
    // Selecting an already-active pane is a no-op (avoids redundant traffic).
    v.next(window_pane_changed(0, 1));
    assert_eq!(v.active_pane(), Some(1));
    assert!(
        v.select_pane(1).is_empty(),
        "selecting the already-active pane must emit nothing"
    );
}

// ---- tests from Ghostty 1.1.0 ----------------------------------------------

const TABS: &str = "8,16,24,32,40,48,56,64,72,80,88,96,104,112,120,128,136,144,152,160";

/// Answer the four captures of a pane, in the order they are sent.
fn capture(v: &mut Viewer, history: &str, visible: &str, saved: &str) {
    for content in [history, visible, "", saved] {
        v.next(block_end(content));
    }
}

fn term(v: &Viewer, id: usize) -> &Terminal {
    v.pane(id).unwrap().terminal()
}

fn text(v: &Viewer, id: usize, tag: Tag) -> String {
    term(v, id).screen().dump_string(tag, false)
}

fn assert_defunct(v: &mut Viewer, notification: Notification) {
    assert_eq!(v.next(notification), [Action::Exit]);
    assert!(v.is_defunct());
}

/// Port of "initial flow": what was captured as history isn't in the active area.
#[test]
fn history_goes_above_the_active_area() {
    let mut v = viewer_with_window("027b,83x44,0,0[83x20,0,0,0,83x23,0,21,1]");
    v.next(block_end("Hello, world!"));
    assert_eq!(text(&v, 0, Tag::History), "Hello, world!");
    assert_eq!(text(&v, 0, Tag::Active), "");
}

/// Port of "layout change with zero width pane becomes defunct".
#[test]
fn layout_change_with_zero_width_pane_becomes_defunct() {
    let mut v = viewer_with_window("b7dd,83x44,0,0,0");
    drain_to_idle(&mut v);
    let layout = "52aa,83x44,0,0[83x22,0,0,0,0x21,0,23,2]";
    assert_defunct(&mut v, layout_change(0, layout));
    assert!(v.pane(2).is_none());
}

/// Port of "layout change with oversized pane becomes defunct".
#[test]
fn layout_change_with_oversized_pane_becomes_defunct() {
    let mut v = viewer_with_window("b7dd,83x44,0,0,0");
    drain_to_idle(&mut v);
    let layout = "3afd,83x44,0,0[83x22,0,0,0,70000x21,0,23,2]";
    assert_defunct(&mut v, layout_change(0, layout));
    assert!(v.pane(2).is_none());
}

/// Port of "session_window_changed emits active_window for this session".
#[test]
fn session_window_changed_emits_active_window_for_this_session() {
    let mut v = Viewer::new(Colors::default());
    v.next(block_end(""));
    v.next(session_changed(1));
    let changed = |session_id, window_id| Notification::SessionWindowChanged {
        session_id,
        window_id,
    };
    assert_eq!(v.next(changed(1, 9)), [Action::ActiveWindow(9)]);
    assert_eq!(v.next(changed(2, 4)), []);
    assert_eq!(v.next(window_pane_changed(9, 1)), []);
}

/// Port of "window_close queues list_windows".
#[test]
fn window_close_queues_list_windows() {
    let mut v = Viewer::new(Colors::default());
    v.next(block_end(""));
    v.next(session_changed(1));
    assert_eq!(v.command_queue.len(), 2);
    assert_eq!(v.next(Notification::WindowClose { id: 3 }), []);
    assert_eq!(v.command_queue.len(), 3);
    let list_windows = |c: &&Command| matches!(c, Command::ListWindows);
    assert_eq!(v.command_queue.iter().filter(list_windows).count(), 2);
}

/// Port of "list-windows parse failure frees earlier windows".
#[test]
fn list_windows_parse_failure_becomes_defunct() {
    let mut v = Viewer::new(Colors::default());
    v.next(block_end(""));
    v.next(session_changed(1));
    v.next(block_end("3.5a"));
    assert_defunct(
        &mut v,
        block_end("$0 @0 83 44 b7dd,83x44,0,0,0\nnot a window"),
    );
    assert!(v.windows().is_empty());
}

/// Port of "two pane flow with pane state". Upstream gives pane 4 a single line of history, equal
/// to its first visible line, which we take for no history. Here it has two.
#[test]
fn two_pane_flow_with_pane_state() {
    let mut v = viewer_with_window("ca97,165x79,0,0[165x40,0,0,0,165x38,0,41,4]");
    for id in [0, 4] {
        capture(&mut v, "prompt %\nprompt %", "prompt %", "");
        assert_eq!(text(&v, id, Tag::History), "prompt %\nprompt %");
        assert_eq!(text(&v, id, Tag::Active), "prompt %");
    }
    v.next(block_end(&format!(
        "%0;42;0;1;;;;0;4294967295;4294967295;0;1;0;0;0;0;1;0;0;1;;;0;39;{TABS}\n\
         %4;10;5;1;;;;0;4294967295;4294967295;0;1;0;0;0;0;0;0;0;0;;;0;37;{TABS}"
    )));
    for (id, x, y, mouse) in [(0, 42, 0, true), (4, 10, 5, false)] {
        let t = term(&v, id);
        assert_eq!((t.screen().cursor.x, t.screen().cursor.y), (x, y));
        for (mode, expected) in [
            (Mode::CursorVisible, true),
            (Mode::Wraparound, true),
            (Mode::Insert, false),
            (Mode::Origin, false),
            (Mode::KeypadKeys, false),
            (Mode::CursorKeys, false),
            (Mode::MouseEventButton, mouse),
            (Mode::MouseEventNormal, false),
            (Mode::MouseFormatSgr, mouse),
        ] {
            assert_eq!(t.modes.get(mode), expected, "pane {id}: {mode:?}");
        }
        let expected = if mouse {
            (MouseEvent::Button, MouseFormat::Sgr)
        } else {
            (MouseEvent::None, MouseFormat::X10)
        };
        assert_eq!((t.flags.mouse_event, t.flags.mouse_format), expected);
        assert_eq!(text(&v, id, Tag::History), "prompt %\nprompt %");
        assert_eq!(text(&v, id, Tag::Active), "prompt %");
    }
}

/// Port of "tmux output state unsplit CSI" and "tmux output state split CSI".
#[test]
fn output_can_split_a_sequence() {
    for parts in [&["\x1b[32mX"][..], &["\x1b[32", "mX"]] {
        let mut v = viewer_with_window("b7dd,83x44,0,0,0");
        drain_to_idle(&mut v);
        for part in parts {
            v.next(output(0, part));
        }
        assert_eq!(text(&v, 0, Tag::Active), "X");
    }
}

/// The text of the copies among what programs asked, with their panes. Panics if there is a read.
fn copies(v: &mut Viewer) -> Vec<(usize, String)> {
    let requests = v.take_clipboard_requests().into_iter();
    requests
        .map(|(id, request)| match request {
            ClipboardRequest::Read(_) => panic!("a read in pane {id}"),
            ClipboardRequest::Write(write) => {
                let data = write.contents()[0].data.to_vec();
                (id, String::from_utf8(data).unwrap())
            }
        })
        .collect()
}

#[test]
fn programs_in_panes_can_copy() {
    let copy = |data: &str| output(0, &format!("\x1b]52;c;{data}\x07"));
    let copied = |text: &str| [(0, text.to_string())];

    // A new pane on its alternate screen handles its first output again once its state arrives.
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    capture(&mut v, "", "", "");
    v.next(copy("b25l"));
    assert_eq!(copies(&mut v), copied("one"));
    v.next(block_end(&format!(
        "%0;0;0;1;;;;1;0;0;0;1;0;0;0;0;0;0;0;0;;;0;43;{TABS}"
    )));
    assert!(v.pane(0).unwrap().state().unwrap().alternate_on);
    v.next(output(0, "more"));
    assert_eq!(copies(&mut v), [], "copied twice");

    // The last one counts.
    v.next(copy("b25l"));
    v.next(copy("dHdv"));
    assert_eq!(copies(&mut v), copied("two"));
    assert_eq!(copies(&mut v), []);
}

const READ: &str = "\x1b]52;c;?\x07";

fn idle_viewer() -> Viewer {
    let mut v = viewer_with_window(&checksummed("83x44,0,0,0"));
    drain_to_idle(&mut v);
    v
}

fn take_read(v: &mut Viewer) -> ReadRequest {
    let mut requests = v.take_clipboard_requests();
    assert_eq!(requests.len(), 1);
    match requests.remove(0) {
        (0, ClipboardRequest::Read(read)) => read,
        _ => panic!("no read in pane 0"),
    }
}

#[test]
fn a_read_is_only_answered_if_nothing_else_does() {
    for (clients, expected) in [
        ("1 external off", true),
        ("1 off both", true),
        ("1 on off", true),
        // An ordinary client doesn't answer by itself.
        ("0 external off\n1 external off", true),
        // Before tmux 3.7 there is no `get-clipboard`.
        ("1 external ", true),
        ("1 on ", false),
        ("1 on", false),
        ("1 on buffer", false),
        ("1 on request", false),
        ("1 on both", false),
        ("1 external off\n1 external off", false),
        ("0 external off", false),
        ("1  ", false),
        ("unknown command: list-clients", false),
        ("", false),
    ] {
        let mut v = idle_viewer();
        let command = command_bytes(&v.next(output(0, READ))).unwrap();
        assert!(bytes_contains(&command, b"list-clients"));
        assert!(v.take_clipboard_requests().is_empty(), "before the check");
        v.next(block_end(clients));
        let requests = v.take_clipboard_requests();
        assert_eq!(requests.len(), usize::from(expected), "{clients:?}");
    }
}

#[test]
fn a_reply_goes_to_the_pane_after_all_its_responses() {
    use crate::clipboard::Content;
    let mut v = idle_viewer();
    v.next(output(0, "\x1b]52;c;?\x1b\\"));
    v.next(block_end("1 external off"));
    let read = take_read(&mut v);
    let content = [Content {
        mime: b"text/plain",
        data: b"secret",
    }];
    let reply = ReadReply::Success {
        contents: &content,
        available: &[],
        remember: false,
    };
    let command = command_bytes(&v.answer_clipboard_read(0, read, reply)).unwrap();
    assert_eq!(
        String::from_utf8(command).unwrap(),
        "if-shell -F -t %0 '#{||:#{pane_in_mode},#{pane_synchronized}}' '' \
         'send-keys -t %0 -H 1b 5d ; send-keys -t %0 -l 52 ; send-keys -t %0 -H 3b ; \
         send-keys -t %0 -l c ; send-keys -t %0 -H 3b ; send-keys -t %0 -l c2VjcmV0 ; \
         send-keys -t %0 -H 1b 5c'\ndisplay-message -p all-sent\n"
    );
    let queued = format!("{:?}", v.command_queue);
    assert!(!queued.contains("c2VjcmV0"), "{queued}");

    // However many commands tmux runs, the next one waits for the last response.
    assert!(v.send_keys(0, b"x").is_empty());
    assert!(v.next(block_end("")).is_empty());
    assert!(
        v.next(Notification::BlockErr(b"can't find pane".to_vec()))
            .is_empty()
    );
    let next = command_bytes(&v.next(block_end("all-sent"))).unwrap();
    assert!(bytes_contains(&next, b"send-keys -t %0 -H 78"));
}

#[test]
fn a_reset_or_a_closed_pane_ends_a_read() {
    let mut v = idle_viewer();
    v.next(output(0, READ));
    v.next(block_end("1 external off"));
    let read = take_read(&mut v);
    let request = ClipboardRequest::Read(read);
    assert!(v.is_clipboard_request_current(0, &request));
    assert!(!v.is_clipboard_request_current(1, &request));
    v.next(output(0, "\x1bc"));
    assert!(!v.is_clipboard_request_current(0, &request));
    let ClipboardRequest::Read(read) = request else {
        unreachable!()
    };
    assert!(
        v.answer_clipboard_read(0, read, ReadReply::Denied)
            .is_empty()
    );

    v.next(output(0, READ));
    v.next(block_end("1 external off"));
    let read = take_read(&mut v);
    v.panes.clear();
    assert!(
        v.answer_clipboard_read(0, read, ReadReply::Denied)
            .is_empty()
    );
}

#[test]
fn clipboard_requests_are_limited() {
    let mut v = idle_viewer();
    v.next(output(0, &READ.repeat(10)));
    v.next(output(0, &READ.repeat(10)));
    assert_eq!(v.unchecked_reads.len(), MAX_CLIPBOARD_READS);
    for _ in 0..MAX_CLIPBOARD_READS {
        v.next(block_end("1 external off"));
    }
    assert!(v.command_queue.is_empty());
    assert_eq!(v.take_clipboard_requests().len(), MAX_CLIPBOARD_READS);

    // OSC 5522 isn't supported in panes.
    v.next(output(0, "\x1b]5522;type=read;dGV4dC9wbGFpbg==\x1b\\"));
    assert!(v.command_queue.is_empty());
    assert!(v.take_clipboard_requests().is_empty());
}

#[test]
fn pane_state_ignores_out_of_bounds_scroll_region() {
    let mut v = viewer_with_window("b25d,80x24,0,0,0");
    capture(&mut v, "", "", "");
    v.next(block_end(
        "%0;0;5;1;;;0;0;4294967295;4294967295;0;1;0;0;0;0;0;0;0;0;0;0;0;60000;",
    ));
    let region = &term(&v, 0).scrolling_region;
    assert_eq!(term(&v, 0).screen().cursor.y, 5);
    assert_eq!((region.top, region.bottom), (0, 23));

    // Vertical tabs act as linefeeds and must scroll within the screen.
    v.next(output(0, &"\x0b".repeat(30)));
    assert_eq!(term(&v, 0).screen().cursor.y, 23);
}

/// Port of "tmux raw startup selects primary screen" and "… alternate screen".
#[test]
fn raw_startup_selects_the_screen() {
    for (alternate_on, key) in [(0, ScreenKey::Primary), (1, ScreenKey::Alternate)] {
        let mut input = String::from("%begin 1 1 0\n%end 1 1 0\n%session-changed $42 main\n");
        let state = format!(
            "%42;0;0;1;block;default;0;{alternate_on};0;0;0;1;0;0;0;0;0;0;0;0;0;0;0;23;\
             8,16,24,32,40,48,56,64,72\n"
        );
        let window = "$42 @0 80 24 d962,80x24,0,0,42\n";
        for (i, body) in ["3.5a\n", window, "", "", "", "", &state]
            .iter()
            .enumerate()
        {
            let n = i + 2;
            input += &format!("%begin {n} {n} 0\n{body}%end {n} {n} 0\n");
        }
        input += "%output %42 hello\n";

        let mut parser = ControlParser::new();
        let mut v = Viewer::new(Colors::default());
        let mut commands = Vec::new();
        for byte in input.bytes() {
            if let Some(notification) = parser.put(byte).unwrap() {
                for action in v.next(notification) {
                    match action {
                        Action::Command(c) => commands.push(String::from_utf8(c).unwrap()),
                        Action::Exit => panic!("unexpected exit"),
                        Action::WindowsChanged | Action::ActiveWindow(_) => {}
                    }
                }
            }
        }
        let expected = [
            "display-message",
            "list-windows",
            "capture-pane -p -e -q -S - -E -1 -t %42\n",
            "capture-pane -p -e -q -t %42\n",
            "capture-pane -p -e -q -a -S - -E -1 -t %42\n",
            "capture-pane -p -e -q -a -t %42\n",
            "list-panes",
        ];
        assert_eq!(commands.len(), expected.len(), "{commands:?}");
        for (command, expected) in commands.iter().zip(expected) {
            assert!(command.starts_with(expected), "{command:?}");
        }
        assert_eq!(v.session_id(), 42);
        assert_eq!(v.tmux_version(), b"3.5a");
        assert_eq!((v.windows().len(), v.pane_count()), (1, 1));
        assert!(v.command_queue.is_empty());
        assert_eq!(term(&v, 42).screens.active_key(), key);
        assert_eq!(text(&v, 42, Tag::Active), "hello");
        // The other screen has nothing. Upstream also creates the alternate one if it isn't used.
        let other = match key {
            ScreenKey::Primary => ScreenKey::Alternate,
            ScreenKey::Alternate => ScreenKey::Primary,
        };
        if let Some(screen) = term(&v, 42).screens.get(other) {
            assert_eq!(screen.dump_string(Tag::Screen, false), "");
        }
    }
}

// ---- pane state beyond upstream --------------------------------------------

/// tmux returns the first visible line as the history of a pane that has none.
#[test]
fn a_pane_without_history_gets_none() {
    let mut v = viewer_with_window("b7dd,83x44,0,0,0");
    capture(&mut v, "$ ls", "$ ls\nfile", "");
    assert_eq!(term(&v, 0).scrollback_len(), 0);
    assert_eq!(text(&v, 0, Tag::Active), "$ ls\nfile");
}

/// A pane running a full screen program: the plain capture is the alternate screen, and `-a` is
/// the shell under it. Leaving the program must bring the shell back.
#[test]
fn an_alternate_screen_pane_restores_both_screens() {
    let mut v = viewer_with_window("b7dd,83x44,0,0,0");
    capture(&mut v, "old", "editor", "$ vim");
    // Output that arrives before the state belongs to the editor.
    v.next(output(0, "\\015\\012more"));
    v.next(block_end(
        "%0;4;1;1;;;;1;5;0;0;1;0;0;0;0;0;0;0;0;;;0;43;8,16",
    ));
    assert_eq!(term(&v, 0).screens.active_key(), ScreenKey::Alternate);
    assert_eq!(text(&v, 0, Tag::Active), "editor\nmore");

    v.next(output(0, "\\033[?1049l"));
    assert_eq!(term(&v, 0).screens.active_key(), ScreenKey::Primary);
    assert_eq!(text(&v, 0, Tag::History), "old");
    assert_eq!(text(&v, 0, Tag::Active), "$ vim");
    let cursor = &term(&v, 0).screen().cursor;
    assert_eq!((cursor.x, cursor.y), (5, 0));
}

/// tmux reports a cursor past the last column if the next character wraps.
#[test]
fn a_cursor_past_the_last_column_wraps_next() {
    let mut v = viewer_with_window("b25d,80x24,0,0,0");
    capture(&mut v, "", &"x".repeat(80), "");
    v.next(block_end(
        "%0;80;0;1;;;;0;4294967295;4294967295;0;1;0;0;0;0;0;0;0;0;;;0;23;8",
    ));
    v.next(output(0, "y"));
    assert_eq!(text(&v, 0, Tag::Active), format!("{}\ny", "x".repeat(80)));
}

/// The state of one pane that can't be parsed doesn't affect the others.
#[test]
fn a_malformed_pane_state_is_skipped() {
    let mut v = viewer_with_window("b25d,80x24,0,0,0");
    capture(&mut v, "", "text", "");
    v.next(block_end(
        "%9;what\n%0;2;3;0;bar;;;0;0;0;0;1;0;0;0;0;0;0;0;0;1;1;2;9;4,12",
    ));
    let t = term(&v, 0);
    assert_eq!((t.screen().cursor.x, t.screen().cursor.y), (2, 3));
    assert_eq!(t.screen().cursor.cursor_style, CursorStyle::Bar);
    assert!(!t.modes.get(Mode::CursorVisible));
    assert!(t.modes.get(Mode::FocusEvent) && t.modes.get(Mode::BracketedPaste));
    assert_eq!((t.scrolling_region.top, t.scrolling_region.bottom), (2, 9));
    let tabs: Vec<_> = (0..80).filter(|&c| t.tabstops.get(c)).collect();
    assert_eq!(tabs, [4, 12]);
    assert_eq!(text(&v, 0, Tag::Active), "text");
}

/// tmux answers the program's queries, so a pane must not collect replies.
#[test]
fn a_pane_does_not_answer_queries() {
    let mut v = viewer_with_window("b7dd,83x44,0,0,0");
    drain_to_idle(&mut v);
    v.next(output(0, "\\033[6n\\033[c"));
    let pane = v.pane_mut(0).unwrap();
    assert!(pane.stream.handler.output.is_empty());
}
