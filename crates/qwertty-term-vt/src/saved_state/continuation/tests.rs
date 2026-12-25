use super::*;
use crate::saved_state::fixture;
#[test]
fn continuation_golden_records() {
    let cases: &[(&[u8], &str)] = &[
        (b"", include_str!("../testdata/continuation-ground-v1.hex")),
        (b"\x1b", include_str!("../testdata/continuation-esc-v1.hex")),
        (
            b"\x1b[31",
            include_str!("../testdata/continuation-csi-v1.hex"),
        ),
        (
            b"\x1b]2;title",
            include_str!("../testdata/continuation-osc-v1.hex"),
        ),
        (
            b"\x1bPqdata",
            include_str!("../testdata/continuation-dcs-v1.hex"),
        ),
        (
            b"\x1b_Gdata",
            include_str!("../testdata/continuation-apc-v1.hex"),
        ),
        (
            b"\xf0\x9f\x98",
            include_str!("../testdata/continuation-utf8-v1.hex"),
        ),
    ];
    for &(bytes, hex) in cases {
        let mut encoded = Vec::new();
        encode(&mut encoded, bytes).unwrap();
        assert_eq!(encoded, fixture(hex));
        assert_eq!(decode(&mut &encoded[..], bytes.len()).unwrap(), bytes);
        if !bytes.is_empty() {
            assert_eq!(
                decode(&mut &encoded[..10], bytes.len() - 1),
                Err(Error::ContinuationTooLong)
            );
        }
    }
}

#[test]
fn continuation_bad_framing() {
    let mut wire = fixture(include_str!("../testdata/continuation-csi-v1.hex"));
    for end in 0..wire.len() {
        assert_eq!(decode(&mut &wire[..end], 1024), Err(Error::Truncated));
    }
    wire[6] ^= 1;
    assert_eq!(decode(&mut &wire[..], 1024), Err(Error::Checksum));
    wire[0] = 5;
    assert_eq!(
        decode(&mut &wire[..], 1024),
        Err(Error::UnexpectedTag {
            expected: TAG,
            actual: 5
        })
    );
}

#[test]
fn invalid_continuations_never_replay() {
    let cases: &[&[u8]] = &[
        b"\x1b[31m",
        b"\x1b[31\x07",
        b"prefix\x1b[31",
        b"\x1b[31\x1b[4",
        b"\x1b_G\x9b1",
        b"\x1b[3\x071",
        b"\x9b",
        b"\x1b_hello\x9b",
        b"\x1b[1\x9b2",
        b"\x1b\x1b",
        b"\xe0\xa0\xf0",
    ];
    for &bytes in cases {
        assert!(validate(bytes).is_err(), "{bytes:?}");

        let mut wire = vec![];
        assert!(encode(&mut wire, bytes).is_err());
        assert!(wire.is_empty());
        record::write(&mut wire, TAG, bytes).unwrap();
        assert!(decode(&mut &wire[..], 1024).is_err());
    }
}

#[test]
fn scanner_effects() {
    let mut s = Scanner::default();
    assert_eq!(s.step(b'A'), Effect::Committed);
    for &b in b"\x1b[1" {
        assert_eq!(s.step(b), Effect::Pending);
    }
    assert_eq!(s.step(7), Effect::Omit);
    assert_eq!(s.step(b'm'), Effect::Committed);
    assert_eq!(s.parser.state(), State::Ground);
    for bytes in [b"\x1b_G".as_slice(), b"\x1bPqx", b"\x1b]2;t"] {
        let mut s = Scanner::default();
        for &b in bytes {
            assert_eq!(s.step(b), Effect::Pending);
        }
        assert_eq!(s.step(0x1b), Effect::Committed);
    }
    for &b in b"\xf0\x9f\x98" {
        assert_eq!(s.step(b), Effect::Pending);
    }
    assert_eq!(s.step(0x84), Effect::Committed);
    assert!(!s.utf8.is_partial());
    assert_eq!(s.step(0xe0), Effect::Pending);
    assert_eq!(s.step(0xa0), Effect::Pending);
    assert_eq!(s.step(0xf0), Effect::Committed);
    assert!(s.utf8.is_partial());
}

#[test]
fn replay_start_boundaries() {
    let mut buf = [b'a'; 193];
    assert_eq!(vt_start(&buf), None);
    for i in 0..buf.len() {
        buf[i] = 0x1b;
        assert_eq!(vt_start(&buf), Some(i));
    }
    for n in 1..=3 {
        assert_eq!(utf8_start(&b"text\xf0\x9f\x98"[..4 + n]), Some(4));
    }
    assert_eq!(utf8_start(b"\xe0\xa0"), Some(0));
    assert_eq!(utf8_start(b"\xe0\xa0\xf0"), Some(2));
    assert_eq!(utf8_start(b"\x9f\x98"), None);
    assert_eq!(utf8_start(b""), None);
}

#[test]
fn split_input_tracks_only_consumed_bytes() {
    use crate::stream::{Boundaries, Stream, TerminalHandler};
    let mut s = Stream::new(TerminalHandler::new(
        crate::terminal::Terminal::new(Default::default()).unwrap(),
    ));
    assert_eq!(s.continuation(), Err(ContinuationError::Disabled));
    s.set_continuation_max_bytes(6);
    s.feed(b"hello\x1b[");
    s.next(b'3');
    assert_eq!(s.continuation().unwrap(), b"\x1b[3");
    let stop = s.feed_until(b"1m\x1b[", Boundaries::GROUND).unwrap();
    assert_eq!(stop.consumed, 2);
    assert!(s.continuation().unwrap().is_empty());
    s.feed(b"\x1b]2;long");
    assert_eq!(s.continuation(), Err(ContinuationError::Unavailable));
    s.feed(b"\x07\xf0\x9f");
    assert_eq!(s.continuation().unwrap(), b"\xf0\x9f");
}

use crate::saved_state::State as Snapshot;
use crate::terminal::{Options, Terminal};
use crate::tmux::Notification;

fn handler() -> TerminalHandler {
    TerminalHandler::new(
        Terminal::new(Options {
            cols: 20,
            rows: 4,
            ..Default::default()
        })
        .unwrap(),
    )
}

use crate::stream::{Stream, TerminalHandler};
fn tracked(h: TerminalHandler, limit: usize) -> Stream<TerminalHandler> {
    let mut stream = Stream::new(h);
    stream.set_continuation_max_bytes(limit);
    stream
}
fn resumed(h: TerminalHandler, suffix: &[u8], limit: usize) -> Result<Stream<TerminalHandler>> {
    let mut snapshot = Snapshot::capture(&h.terminal);
    snapshot.continuation = suffix.to_vec();
    snapshot.resume(limit)
}

#[test]
fn change_tracking_limit() {
    let mut stream = tracked(handler(), 4);
    stream.feed(b"\x1b[12");
    stream.set_continuation_max_bytes(16);
    assert_eq!(stream.continuation().unwrap(), b"\x1b[12");
    stream.set_continuation_max_bytes(2);
    assert_eq!(stream.continuation(), Err(ContinuationError::Unavailable));
    stream.set_continuation_max_bytes(0);
    stream.set_continuation_max_bytes(16);
    assert_eq!(stream.continuation(), Err(ContinuationError::Unavailable));
    stream.feed(b"m");
    assert!(stream.continuation().unwrap().is_empty());
}
#[test]
fn tracking_limit_and_recovery() {
    let mut stream = tracked(handler(), 4);
    stream.feed(b"\x1b[123");
    assert!(stream.continuation().is_err());
    assert!(Snapshot::capture_stream(&stream).is_err());
    stream.feed(b"4");
    assert!(stream.continuation().is_err());
    stream.feed(b"\x1b[1");
    assert_eq!(
        Snapshot::capture_stream(&stream).unwrap().continuation,
        b"\x1b[1"
    );
    stream.feed(b"23");
    assert!(stream.continuation().is_err());
    stream.feed(b"m");
    assert!(stream.continuation().unwrap().is_empty());
    assert!(resumed(handler(), b"\x1b[123", 4).is_err());
}

#[test]
fn normalized_replay_suffix() {
    let mut stream = tracked(handler(), 64);
    stream.feed(b"committed\x1b[1\x07");
    assert!(stream.handler.take_bell());
    stream.feed(b";2");
    let bytes = stream.continuation().unwrap();
    assert_eq!(bytes, b"\x1b[1;2");
    let mut resumed = resumed(handler(), &bytes, 64).unwrap();
    assert!(!resumed.handler.take_bell());
    stream.feed(b"mcommitted\x1b]0;t");
    assert_eq!(stream.continuation().unwrap(), b"\x1b]0;t");
    stream.feed(b"\x07committed\xf0");
    stream.feed(b"\x9f");
    assert_eq!(stream.continuation().unwrap(), b"\xf0\x9f");
}

#[test]
fn c1_restarts_and_string_data() {
    let cases: &[(&[u8], &[u8])] = &[
        (b"\x1b_hello\x9b", b"\x1b["),
        (b"\x1b_hello\x9b1;2", b"\x1b[1;2"),
        (b"\x1b_hello\x90q", b"\x1bPq"),
        (b"\x1b_hello\x9d2;t", b"\x1b]2;t"),
        (b"\x1b[1\x9fx", b"\x1b_x"),
        (b"\x1b[1\x9b2", b"\x1b[2"),
        (b"\x1b\x98", b"\x1bX"),
        (b"\x1b[1\x9e", b"\x1b^"),
        (b"\x1b]2;\x9b", b"\x1b]2;\x9b"),
        (b"\x1bPq\x9b", b"\x1bPq\x9b"),
        (b"\x1b_a\x9fb", b"\x1b_a\x9fb"),
    ];
    for &(input, expected) in cases {
        let mut stream = tracked(handler(), 64);
        for byte in input.chunks(1) {
            stream.feed(byte);
        }
        let bytes = stream.continuation().unwrap();
        assert_eq!(bytes, expected);
        validate(&bytes).unwrap();
    }
}

#[test]
fn resume_tmux_does_not_repeat_notifications() {
    let mut stream = resumed(handler(), b"\x1bP1000p%output %1 hi\n%output %2 ", 64).unwrap();
    assert!(stream.handler.take_tmux_notifications().is_empty());
    stream.feed(b"world\n");
    assert_eq!(
        stream.handler.take_tmux_notifications(),
        vec![Notification::Output {
            pane_id: 2,
            data: b"world".to_vec()
        }]
    );
}

#[test]
fn every_continuation_cut() {
    let corpora: &[&[u8]] = &[
        b"plain \xf0\x9f\x98\x84 utf8",
        b"bad \xe0\xa0\xf0\x9f\x98\x84 utf8",
        b"\x1b[1\x07;2mstyled\x1b[0m",
        b"\x1b]2;window title\x1b\\text",
        b"\x1bP$qm\x1b\\text",
        b"\x1b_Ga=q;payload\x1b\\text",
        b"\x1b_25a1;s\x1b\\text",
        b"\x1b]2;first\x1b\\\x1b_Gsecond",
        b"\x1b[12\x9d2;title\x1b\\text",
        b"\x1b_hello\x9b31mtext",
        b"\x1b_Ga=q\x90$qm\x1b\\text",
        b"\x1b_hello\x9d2;title\x07text",
        b"\x1b[12\x18text\x1b[1\x1atext",
    ];
    for &corpus in corpora {
        for cut in 0..=corpus.len() {
            let mut source = tracked(handler(), 4096);
            source.feed(&corpus[..cut]);
            source.handler.take_output();
            source.handler.take_bell();
            let at_cut = Snapshot::capture_stream(&source).unwrap();
            let wire = at_cut.encode().unwrap();
            let decoded = Snapshot::decode(&wire).unwrap();
            let mut restored = decoded.resume(4096).unwrap();
            assert_eq!(restored.continuation().unwrap(), at_cut.continuation);
            source.feed(&corpus[cut..]);
            for &byte in &corpus[cut..] {
                restored.next(byte);
            }
            let expected = Snapshot::capture_stream(&source).unwrap();
            let actual = Snapshot::capture_stream(&restored).unwrap();
            assert_eq!(expected, actual, "{corpus:?} at {cut}");
            assert_eq!(expected.encode().unwrap(), actual.encode().unwrap());
            assert_eq!(source.handler.output, restored.handler.output);
            assert_eq!(source.handler.take_bell(), restored.handler.take_bell());
        }
    }
}

#[test]
fn continuation_writer_and_retention_failure() {
    let mut tracker = Tracker {
        max_bytes: usize::MAX,
        ..Default::default()
    };
    assert!(!tracker.reserve(usize::MAX));
    assert!(tracker.continuation().is_err());
    tracker.track(b"ok\x1b[", (true, false));
    assert!(tracker.write_continuation(&mut [0u8; 1][..]).is_err());
    assert_eq!(tracker.continuation().unwrap(), b"\x1b[");
}

#[test]
fn disabled_and_exact_tracking_limits() {
    let mut disabled = tracked(handler(), 0);
    assert!(disabled.continuation().is_err());
    disabled.feed(b"ok\x1b[");
    assert_eq!(disabled.handler.terminal.plain_string(), "ok");
    assert!(disabled.continuation().is_err());
    let mut exact = tracked(handler(), 5);
    exact.feed(b"\x1b[123");
    assert_eq!(exact.continuation().unwrap(), b"\x1b[123");
    let mut input = [b'A'; 12 * 1024];
    input[..3].copy_from_slice(b"\x1b_G");
    let mut large = tracked(handler(), input.len());
    large.feed(&input);
    assert_eq!(large.continuation().unwrap(), input);
}

#[test]
fn every_unfinished_state() {
    let cases: &[(&[u8], State)] = &[
        (b"\x1b", State::Escape),
        (b"\x1b(", State::EscapeIntermediate),
        (b"\x1b[", State::CsiEntry),
        (b"\x1b[1", State::CsiParam),
        (b"\x1b[1$", State::CsiIntermediate),
        (b"\x1b[:", State::CsiIgnore),
        (b"\x1bP", State::DcsEntry),
        (b"\x1bP1", State::DcsParam),
        (b"\x1bP1$", State::DcsIntermediate),
        (b"\x1bP1q", State::DcsPassthrough),
        (b"\x1bP:", State::DcsIgnore),
        (b"\x1b]2;title", State::OscString),
        (b"\x1b_Gpayload", State::SosPmApcString),
    ];
    for &(bytes, expected) in cases {
        let mut stream = tracked(handler(), 1024);
        stream.feed(bytes);
        let tail = stream.continuation().unwrap();
        let restored = resumed(handler(), &tail, 1024).unwrap();
        assert_eq!(restored.continuation().unwrap(), bytes);
        let mut scanner = Scanner::default();
        for &b in &tail {
            assert_eq!(scanner.step(b), Effect::Pending);
        }
        assert_eq!(scanner.parser.state(), expected);
    }
}

#[test]
fn replay_is_chunk_independent() {
    let cases: &[(&[u8], &[u8])] = &[
        (b"text\x1b", b"\x1b"),
        (b"text\x1b[12;", b"\x1b[12;"),
        (b"text\x1b[1\x07;2", b"\x1b[1;2"),
        (b"text\x1b]2;hello", b"\x1b]2;hello"),
        (b"text\x1b_Gabc", b"\x1b_Gabc"),
        (b"text\x1bP+qabc", b"\x1bP+qabc"),
        (b"text\xe0\xa0\xf0", b"\xf0"),
        (b"text\x1b[12\x1b", b"\x1b"),
        (b"text\x1b[12\x9d2;title", b"\x1b]2;title"),
        (b"text\x1b_Gabc\x9b1", b"\x1b[1"),
    ];
    for &(input, tail) in cases {
        let mut bulk = tracked(handler(), 1024);
        bulk.feed(input);
        let mut scalar = tracked(handler(), 1024);
        for &b in input {
            scalar.next(b);
        }
        assert_eq!(bulk.continuation().unwrap(), tail);
        assert_eq!(scalar.continuation().unwrap(), tail);
        assert_eq!(
            resumed(handler(), tail, 1024)
                .unwrap()
                .continuation()
                .unwrap(),
            tail
        );
    }
}

#[test]
fn resume_apc_across_bulk_feeds() {
    let mut original = tracked(handler(), 1024);
    original.feed(b"text\x1b_Ga=t,t=d,f=24,i=1,");
    original.feed(b"s=1,v=2,c=10,r=1;");
    original.feed(b"////");
    let tail = original.continuation().unwrap();
    let mut restored = resumed(handler(), &tail, 1024).unwrap();
    for stream in [&mut original, &mut restored] {
        assert!(stream.handler.output.is_empty());
        stream.feed(b"////\x1b\\");
        assert_eq!(stream.handler.output, b"\x1b_Gi=1;OK\x1b\\");
        assert!(
            stream
                .handler
                .terminal
                .screen()
                .kitty_images
                .image_by_id(1)
                .is_some()
        );
    }
}

#[test]
fn resume_does_not_duplicate_effects() {
    let mut stream = tracked(handler(), 1024);
    stream.feed(b"A\n\x07\x1b]2;title\x1b\\\x1b[5n\x1b]9;body\x1b\\\x1b]52;c;aA==\x1b\\\x1b[31");
    let h = &mut stream.handler;
    assert!(h.take_bell());
    assert_eq!(h.terminal.title, b"title");
    assert!(!h.take_output().is_empty());
    assert!(h.take_notification().is_some());
    assert!(h.take_clipboard().is_some());
    let before = Snapshot::capture_stream(&stream).unwrap();
    assert_eq!(before.continuation, b"\x1b[31");
    let mut resumed = Snapshot::decode(&before.encode().unwrap())
        .unwrap()
        .resume(1024)
        .unwrap();
    assert_eq!(before, Snapshot::capture_stream(&resumed).unwrap());
    let h = &mut resumed.handler;
    assert!(!h.take_bell());
    assert!(h.take_output().is_empty());
    assert!(h.take_notification().is_none());
    assert!(h.take_clipboard().is_none());
    resumed.feed(b"mB");
    assert!(resumed.handler.terminal.plain_string().ends_with('B'));
}

#[test]
fn validate_before_snapshot_write() {
    let mut state = Snapshot::capture(&handler().terminal);
    state.continuation = b"\x1b[31m".to_vec();
    let mut out = b"prefix".to_vec();
    assert!(state.append_to(&mut out).is_err());
    assert_eq!(out, b"prefix");
    state.continuation.pop();
    state.append_to(&mut out).unwrap();
    state.continuation[2] = b'4';
    let decoded = Snapshot::decode(&out[6..]).unwrap();
    assert_eq!(decoded.continuation, b"\x1b[31");
}
