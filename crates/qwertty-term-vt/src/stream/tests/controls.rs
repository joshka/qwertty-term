//! Differential checks for the bulk and scalar paths in stream.zig.
use super::*;

#[derive(Debug, Default, PartialEq)]
struct Capture {
    printed: Vec<u32>,
    bells: usize,
    apc: Vec<u8>,
    ended: usize,
    cancelled: usize,
    titles: Vec<String>,
    clipboard: Vec<(u8, String)>,
    special_reset: bool,
}

impl Handler for Capture {
    fn print(&mut self, cp: u32) {
        self.printed.push(cp);
    }

    fn bell(&mut self) {
        self.bells += 1;
    }

    fn apc_put(&mut self, byte: u8) {
        self.apc.push(byte);
    }

    fn apc_end(&mut self) {
        self.ended += 1;
    }

    fn apc_cancel(&mut self) {
        self.cancelled += 1;
    }

    fn window_title(&mut self, title: &str) {
        self.titles.push(title.to_owned());
    }

    fn clipboard(&mut self, kind: u8, data: &str, _: osc::Terminator) {
        self.clipboard.push((kind, data.to_owned()));
    }

    fn color_operation(&mut self, requests: &osc::ColorList, _: osc::Terminator) {
        self.special_reset = requests == &[osc::ColorRequest::ResetSpecial];
    }
}

fn compare_paths(bytes: &[u8]) -> Capture {
    let mut scalar = Stream::new(Capture::default());
    for &byte in bytes {
        scalar.next(byte);
    }
    for chunk in [1, 7, 16, bytes.len()] {
        let mut bulk = Stream::new(Capture::default());
        for part in bytes.chunks(chunk) {
            bulk.feed(part);
        }
        assert_eq!(bulk.handler, scalar.handler, "chunk size {chunk}");
        assert_eq!(bulk.parser.state(), scalar.parser.state());
        assert_eq!(bulk.utf8.is_partial(), scalar.utf8.is_partial());
    }
    scalar.handler
}

#[test]
fn ground_controls_and_utf8() {
    let mut input = b"before".to_vec();
    input.extend((0..=0x1f).filter(|&b| b != 0x1b));
    for byte in 0x80..=0x9f {
        input.extend([0xc2, byte]);
    }
    input.extend_from_slice(" \u{7f}\u{a0}🦀after".as_bytes());
    let capture = compare_paths(&input);
    assert_eq!(capture.bells, 1);
    assert_eq!(
        capture.printed,
        "before \u{7f}\u{a0}🦀after"
            .chars()
            .map(u32::from)
            .collect::<Vec<_>>()
    );
}

#[test]
fn osc_105_empty() {
    assert!(compare_paths(b"\x1b]105\x07").special_reset);
}

#[test]
fn osc_bulk_and_cancel() {
    let input = "\x1b]2;🦀\x07\x1b]2;cancel\x18\x1b]2;ignore\x1a\x1b]2;ok\x08!\x1b\\";
    assert_eq!(compare_paths(input.as_bytes()).titles, ["🦀", "ok!"]);
    for pos in 0..=33 {
        for byte in 0..=255 {
            let mut input = [0x9c; 40];
            input[pos] = byte;
            let mut ascii = [b'0'; 40];
            ascii[pos] = byte;
            assert_eq!(
                payload_len::<true>(&ascii),
                if (0x20..=0x7f).contains(&byte) {
                    ascii.len()
                } else {
                    pos
                }
            );
            assert_eq!(
                payload_len::<false>(&input),
                if byte < 0x20 { pos } else { input.len() }
            );
        }
    }
}

#[test]
fn osc_52_large_in_chunks() {
    let payload = "YWFh".repeat(37_500);
    let mut stream = Stream::new(Capture::default());
    for chunk in format!("\x1b]52;c;{payload}\x07").as_bytes().chunks(257) {
        stream.feed(chunk);
    }
    assert_eq!(stream.handler.clipboard, [(b'c', payload)]);
}

#[test]
fn apc_interrupts_and_payload() {
    let mut input = b"\x1b_".to_vec();
    let data = (0..=0x7f)
        .filter(|b| !matches!(b, 0x18 | 0x1a | 0x1b))
        .collect::<Vec<_>>();
    input.extend_from_slice(&data);
    input.extend_from_slice(b"\x9c\x1b_\x18\x1b_\x1a\x1b_\x9b0m");
    let capture = compare_paths(&input);
    assert_eq!(capture.apc, data);
    assert_eq!(capture.ended, 1);
    assert_eq!(capture.cancelled, 3);
}

#[test]
fn kitty_graphics_cancelled_apc() {
    for exit in [0x18, 0x1a, 0x9b] {
        let mut s = term(10, 10);
        s.feed(b"\x1b_Ga=t,f=24,s=1,v=1,i=7;AAAA");
        s.feed(&[exit]);
        assert!(
            s.handler
                .terminal
                .screen()
                .kitty_images
                .image_by_id(7)
                .is_none()
        );
        assert!(s.handler.take_output().is_empty());
    }
}

#[test]
fn feed_until_ground() {
    let mut s = Stream::new(Capture::default());
    let ground = Boundaries::GROUND;
    assert_eq!(s.feed_until(b"", ground), Some(Stop::ground(0)));
    assert_eq!(s.feed_until(b"x", ground), Some(Stop::ground(0)));
    s.feed(b"\x1b[");
    assert_eq!(s.feed_until(b"123", ground), None);
    assert_eq!(s.feed_until(b"mX", ground), Some(Stop::ground(1)));
    s.feed(b"\x1b[1:2");
    assert_eq!(s.feed_until(b"AX", ground), Some(Stop::ground(1)));
    s.feed(b"\xf0");
    assert_eq!(
        s.feed_until(b"\x9f\x98\x84X", ground),
        Some(Stop::ground(3))
    );
    s.feed(b"\xe0\xa0");
    assert_eq!(s.feed_until(b"A!", ground), Some(Stop::ground(1)));
    s.feed(b"\xe0\xa0");
    assert_eq!(s.feed_until(b"\x1b[mX", ground), Some(Stop::ground(3)));
    assert_eq!(s.handler.printed, [0x1f604, 0xfffd, 65, 0xfffd]);
    s.feed(b"\x1b[");
    assert_eq!(s.feed_until(b"\x18X", ground), Some(Stop::ground(1)));
    s.feed(b"\x1b_");
    assert_eq!(s.feed_until(b"abc\x1b\\X", ground), Some(Stop::ground(5)));
    assert_eq!(s.handler.apc, b"abc");
}

#[test]
fn feed_until_exits() {
    use Boundaries as B;
    use EndReason::*;
    use StringKind::*;
    let prefixes: &[(&[u8], _, _)] = &[
        (b"\x1b_G", Apc, B::APC_END),
        (b"\x1b]2;", Osc, B::OSC_END),
        (b"\x1bP", Dcs, B::DCS_END),
        (b"\x1bP1", Dcs, B::DCS_END),
        (b"\x1bP$", Dcs, B::DCS_END),
        (b"\x1bP:", Dcs, B::DCS_END),
        (b"\x1bPq", Dcs, B::DCS_END),
    ];
    for &(prefix, kind, boundary) in prefixes {
        for byte in 0..=255 {
            let reason = match byte {
                0x18 | 0x1a => Some(Cancelled),
                0x1b => Some(StEsc),
                7 if kind == Osc => Some(Bel),
                _ if matches!(prefix, b"\x1bP:" | b"\x1bPq") || kind == Osc => None,
                0x9c => Some(StC1),
                0x98 | 0x9e | 0x9f if kind == Apc => None,
                0x90 if kind == Dcs => None,
                0x80..=0x9f => Some(Aborted),
                _ => None,
            };
            for scalar in [false, true] {
                let mut s = Stream::new(Capture::default());
                if scalar {
                    for &b in prefix {
                        s.next(b);
                    }
                } else {
                    s.feed(prefix);
                }
                let stop = s.feed_until(&[byte], boundary);
                assert_eq!(
                    stop.map(|stop| stop.end.unwrap()),
                    reason.map(|reason| StringEnd { kind, reason, byte }),
                    "prefix={prefix:?}, byte={byte:x}"
                );
                if let Some(stop) = stop {
                    assert_eq!(stop.reached, boundary);
                    assert_eq!(stop.consumed, 1);
                }
            }
        }
    }
}

#[test]
fn feed_until_introducers() {
    use Boundaries as B;
    assert_eq!(B::from_bits(128), None);
    assert_eq!(B::from_bits(127), Some(B::all()));
    for (byte, c1, kind, boundary) in [
        (b'X', 0x98, StringKind::Apc, B::APC_START),
        (b'^', 0x9e, StringKind::Apc, B::APC_START),
        (b'_', 0x9f, StringKind::Apc, B::APC_START),
        (b'P', 0x90, StringKind::Dcs, B::DCS_START),
        (b']', 0x9d, StringKind::Osc, B::OSC_START),
    ] {
        for (byte, introducer) in [(byte, Introducer::Esc), (c1, Introducer::C1)] {
            let mut s = Stream::new(Capture::default());
            s.feed(b"\x1b");
            let stop = s.feed_until(&[byte, b'z'], B::all()).unwrap();
            assert_eq!(
                stop.start,
                Some(StringStart {
                    kind,
                    introducer,
                    byte
                })
            );
            assert_eq!(stop.reached, boundary);
            assert_eq!(stop.consumed, 1);
        }
    }
}

#[test]
fn feed_until_combined() {
    use Boundaries as B;
    let mut s = Stream::new(Capture::default());
    s.feed(b"\x1b_");
    let stop = s.feed_until(b"\x9f\x98\x9e\x9d", B::all()).unwrap();
    assert_eq!(stop.consumed, 4);
    assert_eq!(stop.reached, B::APC_END | B::OSC_START);
    assert_eq!(stop.end.unwrap().reason, EndReason::Aborted);
    assert_eq!(stop.start.unwrap().kind, StringKind::Osc);
    let stop = s.feed_until(b"9999;ab\x07X", B::all()).unwrap();
    assert_eq!(stop.reached, B::OSC_END | B::GROUND);
    assert_eq!(stop.end.unwrap().reason, EndReason::Bel);
    assert_eq!(stop.consumed, 8);
    s.feed(b"\x1b_");
    let stop = s.feed_until(b"\x18X", B::all()).unwrap();
    assert_eq!(stop.reached, B::APC_END | B::GROUND);
    s.feed(b"\x1bP1");
    assert_eq!(s.feed_until(b"\x90", B::all()), None);
    assert_eq!(s.parser_state(), State::DcsEntry);
    let stop = s.feed_until(b"1\x9d", B::all()).unwrap();
    assert_eq!(stop.reached, B::DCS_END | B::OSC_START);
    assert_eq!(stop.end.unwrap().kind, StringKind::Dcs);
    assert_eq!(stop.start.unwrap().kind, StringKind::Osc);
    assert_eq!(stop.start.unwrap().introducer, Introducer::C1);
    assert_eq!(stop.end.unwrap().reason, EndReason::Aborted);

    for prefix in [b"\x1b_".as_slice(), b"\x1b]2;t", b"\x1bPq"] {
        let mut s = Stream::new(Capture::default());
        s.feed(prefix);
        let stop = s.feed_until(b"\x1b[mX", B::all()).unwrap();
        assert_eq!(stop.end.unwrap().reason, EndReason::StEsc);
        assert_eq!(stop.consumed, 1);
        assert_eq!(s.parser_state(), State::Escape);
        assert_eq!(s.feed_until(b"[mX", B::all()), Some(Stop::ground(2)));
        assert!(s.handler.printed.is_empty());
    }
}

fn boundary_trace(input: &[u8], chunk: usize) -> (Vec<Stop>, Capture) {
    let mut stream = Stream::new(Capture::default());
    let mut reference = Stream::new(Capture::default());
    let mut stops = Vec::new();
    let mut offset = 0;
    for mut part in input.chunks(chunk) {
        while !part.is_empty() {
            let set = if stream.is_ground() {
                Boundaries::from_bits(126).unwrap()
            } else {
                Boundaries::all()
            };
            let stop = stream.feed_until(part, set);
            let consumed = stop.map_or(part.len(), |s| s.consumed);
            assert!(consumed > 0);
            reference.feed(&part[..consumed]);
            part = &part[consumed..];
            offset += consumed;
            assert_eq!(stream.parser_state(), reference.parser_state());
            assert_eq!(stream.has_partial_utf8(), reference.has_partial_utf8());
            if let Some(mut stop) = stop {
                if stop.reached.contains(Boundaries::GROUND) {
                    assert!(stream.is_ground());
                }
                let family = StringKind::family(stream.parser_state());
                if let Some(start) = stop.start {
                    assert_eq!(family, Some(start.kind));
                }
                if let Some(end) = stop.end {
                    assert_ne!(family, Some(end.kind));
                    assert_ne!(stop.start.map(|start| start.kind), Some(end.kind));
                }
                stop.consumed = offset;
                stops.push(stop);
            }
        }
    }
    assert_eq!(stream.handler, reference.handler);
    let mut plain = Stream::new(Capture::default());
    plain.feed(input);
    assert_eq!(stream.parser_state(), plain.parser_state());
    assert_eq!(stream.has_partial_utf8(), plain.has_partial_utf8());
    assert_eq!(stream.handler, plain.handler);
    (stops, stream.handler)
}

#[test]
fn feed_until_splits() {
    let input = b"x\x1b_abc\x9d2;title\x07\x1bP$qm\x1b\\\x1b_abc\x9c\x1b]2;cancel\x18";
    let reference = boundary_trace(input, input.len());
    for split in 1..input.len() {
        assert_eq!(boundary_trace(input, split), reference);
    }
}

#[test]
fn feed_until_generated() {
    let mut seed = 0x5eed_u32;
    let pieces: &[&[u8]] = &[
        b"abc",
        b"\x1b]",
        b"\x1bP",
        b"\x1b_",
        b"\x1b[1;2m",
        b"\x18",
        b"\x1a",
        b"\x07",
        b"\x9c",
        b"\x9d",
        b"\x9f",
        b"\x1b\\",
        b"2;title",
        b"\xf0\x9f\x98\x84",
        b"\x90",
        b"\x1b[m",
        b"\x85",
        b"\x9b",
        b"\xc2",
        b"\xff",
        &[b'A'; 4100],
    ];
    for _ in 0..64 {
        let mut input = Vec::new();
        for _ in 0..48 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            input.extend_from_slice(pieces[seed as usize % pieces.len()]);
        }
        boundary_trace(&input, input.len());
    }
}

#[test]
#[ignore = "requires GHOSTTY_FUZZ_CORPUS_DIR pointing to test/fuzz-libghostty/corpus"]
fn feed_until_fuzz_corpus() {
    let root = std::path::PathBuf::from(std::env::var_os("GHOSTTY_FUZZ_CORPUS_DIR").unwrap());
    let mut files = 0;
    for file in std::fs::read_dir(root.join("stream-cmin")).unwrap() {
        let path = file.unwrap().path();
        if path.is_file() {
            let bytes = std::fs::read(path).unwrap();
            boundary_trace(&bytes, bytes.len().max(1));
            files += 1;
        }
    }
    assert!(files > 1000);
}

#[test]
fn ascii_runs_stop_at_controls_and_high_bytes() {
    /// Everything printed in order, and how much of it came as bytes.
    #[derive(Default)]
    struct Runs(Vec<u32>, usize);
    impl Handler for Runs {
        fn print_ascii(&mut self, bytes: &[u8]) {
            self.0.extend(bytes.iter().map(|b| u32::from(*b)));
            self.1 += bytes.len();
        }
        fn print(&mut self, cp: u32) {
            self.0.push(cp);
        }
    }

    for size in [
        0, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 640, 4097,
    ] {
        let prefix = vec![b'x'; size];
        for suffix in [b"".as_slice(), b"\x1b[m", b"\x80", b"\x07", b"\xc2\xa0"] {
            let mut s = Stream::new(Runs::default());
            s.feed(&[prefix.as_slice(), suffix].concat());
            let after: &[u32] = match suffix {
                b"\x80" => &[0xfffd],
                b"\xc2\xa0" => &[0xa0],
                _ => &[],
            };
            let mut expected = vec![u32::from(b'x'); size];
            expected.extend(after);
            assert_eq!(s.handler.0, expected);
            // Short runs are decoded with the text after them.
            let as_bytes = after.is_empty() || size >= ASCII_RUN_MIN;
            assert_eq!(s.handler.1, if as_bytes { size } else { 0 });
        }
    }
}

#[test]
fn bulk_decode_matches_scalar() {
    let mut seed = 0xf00dface_u32;
    let mut bytes = [0; 257];
    for i in 0..if cfg!(miri) { 10 } else { 10_000 } {
        let input = &mut bytes[..i % 257];
        for b in input.iter_mut() {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let byte = (seed >> 24) as u8;
            *b = match i % 3 {
                0 if byte < 230 => 0x20 + byte % 95,
                1 if byte < 180 => byte | 0x80,
                _ => byte,
            };
        }
        let mut scalar = Stream::new(Capture::default());
        let mut bulk = Stream::new(Capture::default());
        for &byte in input.iter() {
            scalar.next(byte);
        }
        bulk.feed(input);
        assert_eq!(bulk.handler, scalar.handler, "{input:?}");
        assert_eq!(bulk.parser_state(), scalar.parser_state());
        assert_eq!(bulk.has_partial_utf8(), scalar.has_partial_utf8());
    }
}
