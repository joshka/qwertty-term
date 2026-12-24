use super::*;
use crate::snapshot_format::fixture;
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
    let mut s = Stream::new(TerminalHandler::new(crate::terminal::Terminal::new(
        Default::default(),
    )));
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
