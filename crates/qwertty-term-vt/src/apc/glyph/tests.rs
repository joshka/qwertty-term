//! Cases from request.zig, response.zig, execute.zig, Glossary.zig and stream_terminal.zig.
use super::*;
use crate::apc::{Handler, Protocol};
use crate::render::{Dirty, RenderState};
use crate::stream::{Stream, TerminalHandler};
use crate::terminal::Terminal;
use base64::{Engine, engine::general_purpose::STANDARD};

const EMPTY: &str = "AAAAAAAAAAAAAA==";
const TRIANGLE: &str = "AAEAZABkA4QDhAACAAABAQEB9P5wAyADhPzgAAA=";

fn request(text: &str) -> Request {
    Request::parse(text.as_bytes().to_vec()).unwrap()
}

fn frame(data: &str) -> String {
    format!("\x1b_25a1;{data}\x1b\\")
}

fn stream() -> Stream<TerminalHandler> {
    Stream::new(TerminalHandler::new(
        Terminal::new(Default::default()).unwrap(),
    ))
}

#[test]
fn framing_and_duplicate_options() {
    for raw in ["", "x", "query", "r", "r;cp=e0a0", "r;foo"] {
        assert_eq!(Request::parse(raw.as_bytes().to_vec()), None);
    }
    assert_eq!(request("q;cp=+e0a0"), Request::Query(Some(0xe0a0)));
    assert_eq!(request("q;cp=-0"), Request::Query(Some(0)));
    assert_eq!(request("q;cp=e__000"), Request::Query(Some(0xe000)));
    for cp in ["-1", "_41", "41_", "0x41", ""] {
        assert_eq!(request(&format!("q;cp={cp}")), Request::Query(None));
    }
    assert_eq!(request("s"), Request::Support);
    assert_eq!(request("q;cp=E0A0"), Request::Query(Some(0xe0a0)));
    assert_eq!(request("q;cp=41;cp=1fffff"), Request::Query(Some(0x1fffff)));
    assert_eq!(request("c;cp=e0a0"), Request::Clear(Clear::One(0xe0a0)));
    for raw in ["c;cp=zz", "c;cp=", "c;cp=200000"] {
        assert_eq!(request(raw), Request::Clear(Clear::Invalid));
    }
    let Request::Register(reg) = request("r;cp=E0A0;status=4;reason=out_of_namespace") else {
        panic!()
    };
    assert_eq!(reg.cp(), Some(0xe0a0));
    assert_eq!(reg.entry(), Err(Reason::MalformedPayload));
}

#[test]
fn requests_at_the_byte_limit_at_every_split() {
    let data = b"25a1;q;cp=E0A0";
    for max in [0, 8, 9, 10] {
        for i in 0..=data.len() {
            let mut handler = Handler::new();
            handler.set_max_bytes(Protocol::Glyph, max);
            handler.start();
            handler.feed_slice(&data[..i]);
            for &b in &data[i..] {
                handler.feed(b);
            }
            assert_eq!(
                handler.end(),
                (max >= 9).then_some(crate::apc::Command::Glyph(Request::Query(Some(0xe0a0))))
            );
        }
    }
}

#[test]
fn design_defaults_and_constraints() {
    let mut g = Glossary::default();
    let run = |opts: &str| {
        let Request::Register(reg) = request(&format!("r;cp=e000;{opts}{EMPTY}")) else {
            panic!()
        };
        reg.entry().unwrap()
    };
    let entry = run("");
    assert_eq!(
        (
            entry.units_per_em,
            entry.advance_width,
            entry.line_height,
            entry.width
        ),
        (1000, 1000, 1000, 1)
    );
    assert_eq!(
        (entry.size, entry.horizontal, entry.vertical, entry.padding),
        (Size::None, Align::Center, Align::Center, [0.; 4])
    );
    let entry = run("upm=2048;size=contain;align=end,baseline;pad=0.4,0.2,0.6,0.1;");
    assert_eq!((entry.advance_width, entry.line_height), (2048, 2048));
    assert_eq!(
        (entry.size, entry.horizontal, entry.vertical, entry.padding),
        (Size::Cover, Align::End, Align::Start, [0.; 4])
    );
    g.execute(&request(&format!("r;cp=e000;upm=2048;aw=1024;lh=1536;width=2;size=stretch;align=end,start;pad=0.1,0.2,0.3,0.4;{TRIANGLE}")));
    let entry = g.get(0xe000).unwrap();
    assert_eq!(
        (
            entry.units_per_em,
            entry.advance_width,
            entry.line_height,
            entry.width
        ),
        (2048, 1024, 1536, 2)
    );
    assert_eq!(entry.size, Size::Stretch);
    assert_eq!(entry.padding, [0.1, 0.2, 0.3, 0.4]);
    assert_eq!(entry.outline.contours, [2]);
    assert_eq!(
        entry
            .outline
            .points
            .iter()
            .map(|p| (p.x, p.y, p.on_curve))
            .collect::<Vec<_>>(),
        [(500, 900, true), (100, 100, true), (900, 100, true)]
    );
}

#[test]
fn invalid_options_do_not_replace_a_registration() {
    let mut g = Glossary::default();
    g.execute(&request(&format!("r;cp=e000;{EMPTY}")));
    for opt in [
        "upm=0",
        "lh=0",
        "aw=0",
        "aw=-1",
        "lh=x",
        "width=3",
        "size=invalid",
        "align=center,middle",
        "align=baseline,end",
        "pad=0,1.2,0,0",
        "pad=0,0,0",
        "pad=0,0,0,0,0",
        "fmt=colrv0",
        "fmt=colrv1",
        "fmt=other",
    ] {
        let result = g.execute(&request(&format!("r;cp=e000;{opt};{TRIANGLE}")));
        assert_eq!(
            result,
            Some(Response::Register {
                cp: 0xe000,
                status: 1,
                reason: Some(Reason::MalformedPayload)
            }),
            "{opt}"
        );
    }
    assert_eq!(g.generation(), 1);
    assert!(g.get(0xe000).unwrap().outline.points.is_empty());
}

#[test]
fn wire_responses_and_coverage() {
    assert_eq!(
        Response::Support(Formats::default()).to_string(),
        frame("s;fmt=")
    );
    assert_eq!(
        Response::Support(Formats {
            glyf: true,
            colrv0: true,
            colrv1: false
        })
        .to_string(),
        frame("s;fmt=glyf,colrv0")
    );
    let status = Coverage::parse("glossary,unknown,system,glossary");
    assert_eq!(
        Response::Query { cp: 0xe0a0, status }.to_string(),
        frame("q;cp=e0a0;status=system,glossary")
    );
    assert_eq!(Coverage::parse("unknown"), Coverage::default());
    assert_eq!(
        Response::Register {
            cp: 0xe0a0,
            status: 37,
            reason: Some(Reason::PayloadTooLarge)
        }
        .to_string(),
        frame("r;cp=e0a0;status=37;reason=payload_too_large")
    );
    assert_eq!(Reason::Other("future_reason").name(), "future_reason");
    assert_eq!(Reason::CompositeUnsupported.name(), "composite_unsupported");
    assert_eq!(Reason::HintingUnsupported.name(), "hinting_unsupported");
}

#[test]
fn execute_and_reply_modes() {
    let mut s = stream();
    s.set_glyph_protocol(true);
    for (input, expected) in [
        ("s", "s;fmt=glyf"),
        ("q", ""),
        ("q;cp=E0A0", "q;cp=e0a0;status="),
        ("r;cp=e0a0;reply=9;AAAAAAAAAAAAAA==", "r;cp=e0a0;status=0"),
        ("r;cp=e0a1;reply=1;reply=2;AAAAAAAAAAAAAA==", ""),
        ("r;cp=41;reply=0;%%%not-base64%%%", ""),
        (
            "r;cp=41;reply=2;AAAAAAAAAAAAAA==",
            "r;cp=41;status=1;reason=out_of_namespace",
        ),
        (
            "r;cp=41;%%%not-base64%%%",
            "r;cp=41;status=1;reason=malformed_payload",
        ),
        (
            "r;cp=e0a0;%%%",
            "r;cp=e0a0;status=1;reason=malformed_payload",
        ),
        ("r;cp=zz;AA==", "r;cp=0;status=1;reason=malformed_payload"),
        ("c;cp=41", "c;status=1;reason=out_of_namespace"),
        ("c;cp=zz", "c;status=1;reason=malformed_payload"),
        ("q;cp=e0a0", "q;cp=e0a0;status=glossary"),
        ("c;cp=e0a0", "c;status=0"),
        ("c;cp=e0a0", "c;status=0"),
        ("q;cp=e0a0", "q;cp=e0a0;status="),
        ("q;cp=e0a1", "q;cp=e0a1;status=glossary"),
        ("c", "c;status=0"),
        ("q;cp=e0a1", "q;cp=e0a1;status="),
    ] {
        s.feed(frame(input).as_bytes());
        let reply = if expected.is_empty() {
            String::new()
        } else {
            frame(expected)
        };
        assert_eq!(s.handler.take_output(), reply.as_bytes(), "{input}");
    }
}

#[test]
fn fifo_replacement_namespace_and_clear() {
    let mut g = Glossary::default();
    for cp in (0xe000..0xe400).chain([0xe000, 0xe400]) {
        g.execute(&request(&format!("r;cp={cp:x};{EMPTY}")));
    }
    assert_eq!(g.entries.len(), 1024);
    assert!(g.get(0xe000).is_some());
    assert!(g.get(0xe001).is_none());
    assert_eq!(g.order[0], 0xe002);
    assert_eq!(g.generation(), 1026);
    g.clear();
    assert!(g.entries.is_empty() && g.order.is_empty());
    for cp in [0xe000, 0xf8ff, 0xf0000, 0xffffd, 0x100000, 0x10fffd] {
        g.execute(&request(&format!("r;cp={cp:x};{EMPTY}")));
        assert!(g.get(cp).is_some());
    }
    for cp in [0xdfff, 0xf900, 0xeffff, 0xffffe, 0xfffff, 0x10fffe] {
        assert_eq!(private_use(cp), Err(Reason::OutOfNamespace));
    }
}

fn repeated(n: usize) -> Vec<u8> {
    let mut data = vec![0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];
    data.extend(((n - 1) as u16).to_be_bytes());
    data.extend([0, 0]);
    for i in (0..n).step_by(256) {
        data.extend([0x39, ((n - i).min(256) - 1) as u8]);
    }
    STANDARD.encode(data).into_bytes()
}

#[test]
fn allocation_limits_and_invalid_outlines() {
    use Reason::*;
    assert_eq!(outline::decode(&repeated(5461)).unwrap().points.len(), 5461);
    assert_eq!(outline::decode(&repeated(5462)), Err(PayloadTooLarge));
    assert!(outline::decode(STANDARD.encode(vec![0; 65536]).as_bytes()).is_ok());
    assert_eq!(
        outline::decode(STANDARD.encode(vec![0; 65537]).as_bytes()),
        Err(PayloadTooLarge)
    );
    for (bytes, reason) in [
        (vec![0; 9], MalformedPayload),
        (vec![255; 10], CompositeUnsupported),
        (vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1], HintingUnsupported),
        (
            vec![0, 2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 1],
            MalformedPayload,
        ),
        (
            vec![0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0x39, 1],
            MalformedPayload,
        ),
    ] {
        assert_eq!(
            outline::decode(STANDARD.encode(bytes).as_bytes()),
            Err(reason)
        );
    }
    let short = [
        0, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 1, 0, 0, 0x17, 0x26, 5, 7, 8, 9,
    ];
    assert_eq!(
        outline::decode(STANDARD.encode(short).as_bytes())
            .unwrap()
            .points,
        [
            Point {
                x: 5,
                y: -8,
                on_curve: true
            },
            Point {
                x: -2,
                y: 1,
                on_curve: false
            }
        ]
    );
}

#[test]
fn opt_in_reset_disable_and_full_redraw() {
    let mut s = stream();
    let register = frame(&format!("r;cp=e0a0;{EMPTY}"));
    s.feed(register.as_bytes());
    assert!(s.handler.output.is_empty());
    assert!(s.handler.terminal.glyph_glossary.get(0xe0a0).is_none());
    s.set_glyph_protocol(true);
    let mut state = RenderState::new();
    state.update(&mut s.handler.terminal);
    state.clean();
    s.feed(frame("q;cp=e0a0").as_bytes());
    state.update(&mut s.handler.terminal);
    assert_eq!(state.dirty, Dirty::False);
    s.handler.set_write_pty_enabled(false);
    s.handler.take_output();
    for b in register.as_bytes() {
        s.feed(&[*b]);
    }
    assert!(s.handler.output.is_empty());
    assert!(s.handler.terminal.glyph_glossary.get(0xe0a0).is_some());
    state.update(&mut s.handler.terminal);
    assert_eq!(state.dirty, Dirty::Full);
    state.clean();
    s.feed(frame("c;cp=oops").as_bytes());
    state.update(&mut s.handler.terminal);
    assert_eq!(state.dirty, Dirty::Full);
    s.feed(b"\x1b[?1049h");
    assert!(s.handler.terminal.glyph_glossary.get(0xe0a0).is_some());
    state.update(&mut s.handler.terminal);
    state.clean();
    s.feed(b"\x1bc");
    state.update(&mut s.handler.terminal);
    assert_eq!(state.dirty, Dirty::Full);
    assert!(s.handler.terminal.glyph_glossary.get(0xe0a0).is_none());
    s.feed(register.as_bytes());
    assert!(s.handler.terminal.glyph_glossary.get(0xe0a0).is_some());
    s.set_glyph_protocol(false);
    s.feed(register.as_bytes());
    assert!(s.handler.terminal.glyph_glossary.get(0xe0a0).is_none());
    assert_eq!(s.handler.terminal.glyph_glossary.generation(), 4);
}

#[test]
fn disable_applies_to_the_next_apc() {
    // apc.zig checks enablement when the identifier completes.
    let mut s = stream();
    s.set_glyph_protocol(true);
    s.feed(b"\x1b_25a1;r;cp=e000;");
    s.set_glyph_protocol(false);
    s.feed(b"AAAAAAAAAAAAAA==\x1b\\");
    assert_eq!(
        s.handler.take_output(),
        frame("r;cp=e000;status=0").as_bytes()
    );
    s.feed(frame("q;cp=e000").as_bytes());
    assert!(s.handler.output.is_empty());
    s.set_glyph_protocol(true);
    s.feed(frame("q;cp=e000").as_bytes());
    assert_eq!(
        s.handler.take_output(),
        frame("q;cp=e000;status=glossary").as_bytes()
    );
}
