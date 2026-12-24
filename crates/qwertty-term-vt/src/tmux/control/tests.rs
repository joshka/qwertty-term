//! Ported inline tests from `tmux/control.zig`, plus edge cases for the
//! idle/broken/overflow paths the Zig tests exercise implicitly.

use super::*;

/// Feed every byte of `s`, asserting each yields no notification.
#[track_caller]
fn put_all_none(p: &mut ControlParser, s: &str) {
    for &b in s.as_bytes() {
        assert_eq!(p.put(b), Ok(None), "unexpected notification at byte {b:#x}");
    }
}

/// Feed a trailing newline and return the notification it completes.
#[track_caller]
fn put_newline(p: &mut ControlParser) -> Notification {
    p.put(b'\n').unwrap().expect("expected a notification")
}

#[test]
fn begin_end_empty() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%begin 1578922740 269 1\n");
    put_all_none(&mut c, "%end 1578922740 269 1");
    assert_eq!(put_newline(&mut c), Notification::BlockEnd(b"".to_vec()));
}

#[test]
fn begin_error_empty() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%begin 1578922740 269 1\n");
    put_all_none(&mut c, "%error 1578922740 269 1");
    assert_eq!(put_newline(&mut c), Notification::BlockErr(b"".to_vec()));
}

#[test]
fn begin_end_data() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%begin 1578922740 269 1\n");
    put_all_none(&mut c, "hello\nworld\n");
    put_all_none(&mut c, "%end 1578922740 269 1");
    assert_eq!(
        put_newline(&mut c),
        Notification::BlockEnd(b"hello\nworld".to_vec())
    );
}

#[test]
fn block_payload_may_start_with_end() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%begin 1 1 1\n");
    put_all_none(&mut c, "%end not really\n");
    put_all_none(&mut c, "hello\n");
    put_all_none(&mut c, "%end 1 1 1");
    assert_eq!(
        put_newline(&mut c),
        Notification::BlockEnd(b"%end not really\nhello".to_vec())
    );
}

#[test]
fn block_payload_may_start_with_error() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%begin 1 1 1\n");
    put_all_none(&mut c, "%error not really\n");
    put_all_none(&mut c, "hello\n");
    put_all_none(&mut c, "%end 1 1 1");
    assert_eq!(
        put_newline(&mut c),
        Notification::BlockEnd(b"%error not really\nhello".to_vec())
    );
}

#[test]
fn block_terminates_with_real_error_after_misleading_payload() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%begin 1 1 1\n");
    put_all_none(&mut c, "%error not really\n");
    put_all_none(&mut c, "hello\n");
    put_all_none(&mut c, "%error 1 1 1");
    assert_eq!(
        put_newline(&mut c),
        Notification::BlockErr(b"%error not really\nhello".to_vec())
    );
}

#[test]
fn block_terminator_requires_exact_token_count() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%begin 1 1 1\n");
    put_all_none(&mut c, "%end 1 1 1 trailing\n");
    put_all_none(&mut c, "hello\n");
    put_all_none(&mut c, "%end 1 1 1");
    assert_eq!(
        put_newline(&mut c),
        Notification::BlockEnd(b"%end 1 1 1 trailing\nhello".to_vec())
    );
}

#[test]
fn block_terminator_requires_numeric_metadata() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%begin 1 1 1\n");
    put_all_none(&mut c, "%end foo bar baz\n");
    put_all_none(&mut c, "hello\n");
    put_all_none(&mut c, "%end 1 1 1");
    assert_eq!(
        put_newline(&mut c),
        Notification::BlockEnd(b"%end foo bar baz\nhello".to_vec())
    );
}

#[test]
fn output() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%output %42 foo bar baz");
    assert_eq!(
        put_newline(&mut c),
        Notification::Output {
            pane_id: 42,
            data: b"foo bar baz".to_vec()
        }
    );
}

#[test]
fn session_changed() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%session-changed $42 foo");
    assert_eq!(
        put_newline(&mut c),
        Notification::SessionChanged {
            id: 42,
            name: b"foo".to_vec()
        }
    );
}

#[test]
fn sessions_changed() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%sessions-changed");
    assert_eq!(put_newline(&mut c), Notification::SessionsChanged);
}

#[test]
fn sessions_changed_carriage_return() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%sessions-changed\r");
    assert_eq!(put_newline(&mut c), Notification::SessionsChanged);
}

#[test]
fn layout_change() {
    let mut c = ControlParser::new();
    put_all_none(
        &mut c,
        "%layout-change @2 1234x791,0,0{617x791,0,0,0,617x791,618,0,1} \
         1234x791,0,0{617x791,0,0,0,617x791,618,0,1} *-",
    );
    assert_eq!(
        put_newline(&mut c),
        Notification::LayoutChange {
            window_id: 2,
            layout: b"1234x791,0,0{617x791,0,0,0,617x791,618,0,1}".to_vec(),
            visible_layout: b"1234x791,0,0{617x791,0,0,0,617x791,618,0,1}".to_vec(),
            raw_flags: b"*-".to_vec(),
        }
    );
}

#[test]
fn window_add() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%window-add @14");
    assert_eq!(put_newline(&mut c), Notification::WindowAdd { id: 14 });
}

#[test]
fn window_close_and_unlinked_window_close_decoded() {
    // Both forms tmux emits for a closed window map to WindowClose (gap 3).
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%window-close @7");
    assert_eq!(put_newline(&mut c), Notification::WindowClose { id: 7 });

    let mut c = ControlParser::new();
    put_all_none(&mut c, "%unlinked-window-close @3");
    assert_eq!(put_newline(&mut c), Notification::WindowClose { id: 3 });

    // Trailing garbage after the id is not a match.
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%window-close @7 extra");
    assert_eq!(c.put(b'\n'), Ok(None));
}

#[test]
fn exit_notification_decoded() {
    // Bare `%exit` (session destroyed / client detached) ends control mode.
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%exit");
    assert_eq!(put_newline(&mut c), Notification::Exit);

    // `%exit <reason>` — the reason is informational; still an exit.
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%exit server-exited");
    assert_eq!(put_newline(&mut c), Notification::Exit);
}

#[test]
fn window_renamed() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%window-renamed @42 bar");
    assert_eq!(
        put_newline(&mut c),
        Notification::WindowRenamed {
            id: 42,
            name: b"bar".to_vec()
        }
    );
}

#[test]
fn window_pane_changed() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%window-pane-changed @42 %2");
    assert_eq!(
        put_newline(&mut c),
        Notification::WindowPaneChanged {
            window_id: 42,
            pane_id: 2
        }
    );
}

#[test]
fn client_detached() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%client-detached /dev/pts/1");
    assert_eq!(
        put_newline(&mut c),
        Notification::ClientDetached {
            client: b"/dev/pts/1".to_vec()
        }
    );
}

#[test]
fn client_session_changed() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%client-session-changed /dev/pts/1 $2 mysession");
    assert_eq!(
        put_newline(&mut c),
        Notification::ClientSessionChanged {
            client: b"/dev/pts/1".to_vec(),
            session_id: 2,
            name: b"mysession".to_vec(),
        }
    );
}

// ---- edge cases the Zig tests exercise via the state machine --------------

#[test]
fn idle_non_percent_breaks_and_exits() {
    // Control-mode output must be wrapped in notifications; a bare byte in idle
    // means we've lost sync -> exit + broken.
    let mut c = ControlParser::new();
    assert_eq!(c.put(b'x'), Ok(Some(Notification::Exit)));
    // Broken: all further input is dropped silently.
    assert_eq!(c.put(b'%'), Ok(None));
    assert_eq!(c.put(b'\n'), Ok(None));
}

#[test]
fn unknown_notification_is_dropped_and_parsing_continues() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%totally-unknown 1 2 3");
    assert_eq!(c.put(b'\n'), Ok(None)); // unknown -> None, back to idle
    // A subsequent valid notification still parses.
    put_all_none(&mut c, "%window-add @7");
    assert_eq!(put_newline(&mut c), Notification::WindowAdd { id: 7 });
}

#[test]
fn malformed_known_command_is_dropped_but_not_broken() {
    let mut c = ControlParser::new();
    // %window-add with a non-numeric id doesn't match -> None, idle (not broken).
    put_all_none(&mut c, "%window-add @notanumber");
    assert_eq!(c.put(b'\n'), Ok(None));
    put_all_none(&mut c, "%window-add @9");
    assert_eq!(put_newline(&mut c), Notification::WindowAdd { id: 9 });
}

// "tmux output with empty data"
#[test]
fn output_with_empty_data() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%output %42 ");
    let (pane_id, data) = (42, Vec::new());
    assert_eq!(put_newline(&mut c), Notification::Output { pane_id, data });
}

// "tmux output with invalid UTF-8"
#[test]
fn output_with_invalid_utf8() {
    let mut c = ControlParser::new();
    for &b in b"%output %42 a\xff\xc3b" {
        assert_eq!(c.put(b), Ok(None));
    }
    let (pane_id, data) = (42, b"a\xff\xc3b".to_vec());
    assert_eq!(put_newline(&mut c), Notification::Output { pane_id, data });
}

// "tmux output rejects an oversized id", "tmux output rejects malformed lines", and the same tests
// for "window-close" and "session-window-changed"
#[test]
fn malformed_ids_are_dropped() {
    let mut c = ControlParser::new();
    for line in [
        "%output %1111111111111111111111 foo",
        "%output",
        "%output %42",
        "%output 42 foo",
        "%output % foo",
        "%output %4x2 foo",
        "%window-close @1111111111111111111111",
        "%window-close @7 extra",
        "%session-window-changed $1 @1111111111111111111111",
        "%session-window-changed $1 @2 extra",
    ] {
        put_all_none(&mut c, line);
        assert_eq!(c.put(b'\n'), Ok(None), "{line}");
        assert_eq!(c.state, State::Idle, "{line}");
    }
}

// "tmux session-window-changed"
#[test]
fn session_window_changed() {
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%session-window-changed $0 @3");
    let (session_id, window_id) = (0, 3);
    assert_eq!(
        put_newline(&mut c),
        Notification::SessionWindowChanged {
            session_id,
            window_id
        }
    );
}

// "tmux notification exactly max_bytes"
#[test]
fn notification_exactly_max_bytes() {
    let line = "%sessions-changed";
    let mut c = ControlParser::with_max_bytes(line.len());
    // The second '%' arrives while the buffer still holds the first line upstream.
    for _ in 0..2 {
        put_all_none(&mut c, line);
        assert_eq!(put_newline(&mut c), Notification::SessionsChanged);
    }
}

// "tmux block terminator exactly max_bytes"
#[test]
fn block_terminator_exactly_max_bytes() {
    let block = "hello\n%end 1578922740 269 1";
    let mut c = ControlParser::with_max_bytes(block.len());
    put_all_none(&mut c, "%begin 1578922740 269 1\n");
    put_all_none(&mut c, block);
    assert_eq!(
        put_newline(&mut c),
        Notification::BlockEnd(b"hello".to_vec())
    );
}

// "tmux exceeding max_bytes"
#[test]
fn exceeding_max_bytes() {
    let (last, line) = b"%sessions-changed".split_last().unwrap();
    let mut c = ControlParser::with_max_bytes(line.len());
    for &b in line {
        assert_eq!(c.put(b), Ok(None));
    }
    assert_eq!(c.put(*last), Err(BufferOverflow));
    assert_eq!(c.put(b'\n'), Ok(None));
}

#[test]
fn overflow_returns_error_once_then_drops() {
    let mut c = ControlParser::with_max_bytes(8);
    // Start a notification and accumulate up to the limit.
    let mut hit = false;
    for &b in b"%output %123456789" {
        match c.put(b) {
            Ok(_) => {}
            Err(BufferOverflow) => {
                hit = true;
                break;
            }
        }
    }
    assert!(
        hit,
        "expected a BufferOverflow once the budget was exceeded"
    );
    // Broken now: everything drops, no further error.
    assert_eq!(c.put(b'a'), Ok(None));
    assert_eq!(c.put(b'\n'), Ok(None));
}

#[test]
fn layout_change_empty_flags() {
    // raw_flags is `.*` and may be empty (line ends in a space).
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%layout-change @1 aaa bbb ");
    assert_eq!(
        put_newline(&mut c),
        Notification::LayoutChange {
            window_id: 1,
            layout: b"aaa".to_vec(),
            visible_layout: b"bbb".to_vec(),
            raw_flags: b"".to_vec(),
        }
    );
}

#[test]
fn carriage_return_stripped_before_parse() {
    // A trailing CR before the LF must not defeat an exact match.
    let mut c = ControlParser::new();
    put_all_none(&mut c, "%window-add @3\r");
    assert_eq!(put_newline(&mut c), Notification::WindowAdd { id: 3 });
}

/// Not upstream: the parser keeps the escapes, and `unescape_output` decodes them.
#[test]
fn output_is_unescaped_separately() {
    let mut c = ControlParser::new();
    let escaped = r"\033[1mhi\033[0m\134\007\377";
    put_all_none(&mut c, &format!("%output %1 {escaped}"));
    let Notification::Output { data, .. } = put_newline(&mut c) else {
        panic!("expected output");
    };
    assert_eq!(data, escaped.as_bytes());
    assert_eq!(*unescape_output(&data), *b"\x1b[1mhi\x1b[0m\\\x07\xff");

    // tmux never sends any of these.
    for literal in ["foo bar", r"a\9b\12", r"\400", r"\", r"\08"] {
        assert_eq!(*unescape_output(literal.as_bytes()), *literal.as_bytes());
    }
}
