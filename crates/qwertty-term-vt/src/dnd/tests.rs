//! OSC 72 regression cases from kitty/dnd_test.zig and stream_terminal.zig.
use super::*;
use crate::stream::{EffectKind, Effects, Stream, TerminalHandler};
use crate::terminal::{Options, Terminal};
use std::sync::mpsc::{Receiver, Sender, channel};

#[derive(Debug, PartialEq)]
enum Seen {
    Drop(DropEvent),
    Drag(DragEvent),
}
struct Host {
    tx: Sender<Seen>,
    drop: bool,
    drag: bool,
    write: bool,
}
impl Effects for Host {
    fn supports(&self, k: EffectKind) -> bool {
        match k {
            EffectKind::Drop => self.drop,
            EffectKind::Drag => self.drag,
            EffectKind::WritePty => self.write,
            _ => false,
        }
    }
    fn write_pty(&mut self, ctx: &mut TerminalHandler, b: &[u8]) {
        ctx.output.extend_from_slice(b);
    }
    fn drop_event(&mut self, _: &mut TerminalHandler, e: &DropEvent) {
        self.tx.send(Seen::Drop(e.clone())).unwrap();
    }
    fn drag_event(&mut self, _: &mut TerminalHandler, e: &DragEvent) {
        self.tx.send(Seen::Drag(e.clone())).unwrap();
    }
}
struct Harness {
    stream: Stream<TerminalHandler>,
    rx: Receiver<Seen>,
}
impl Harness {
    fn new(drop: bool, drag: bool, write: bool) -> Self {
        let (tx, rx) = channel();
        let mut handler = TerminalHandler::new(Terminal::new(Options::default()).unwrap());
        handler.set_effects(Box::new(Host {
            tx,
            drop,
            drag,
            write,
        }));
        handler.set_write_pty_enabled(write);
        Self {
            stream: Stream::new(handler),
            rx,
        }
    }
    fn both() -> Self {
        Self::new(true, true, true)
    }
    fn cmd(&mut self, c: &str) {
        self.stream.feed(format!("\x1b]72;{c}\x1b\\").as_bytes());
    }
    fn output(&mut self) -> String {
        String::from_utf8(self.stream.handler.take_output().to_vec()).unwrap()
    }
    fn event(&self) -> Seen {
        self.rx.try_recv().expect("missing callback")
    }
    fn quiet(&mut self) {
        assert_eq!(self.output(), "");
        assert!(self.rx.try_recv().is_err());
    }
    fn drop(&mut self, d: DropInput) {
        self.stream.handler.drop_input(d).unwrap();
    }
    fn drag(&mut self, d: DragInput) {
        self.stream.handler.drag_input(d).unwrap();
    }
    fn register(&mut self) {
        self.cmd("t=a");
        assert_eq!(
            self.event(),
            Seen::Drop(DropEvent::Registration {
                accepting: true,
                mimes: vec![]
            })
        );
    }
    fn dropped(&mut self) {
        self.register();
        self.drop(DropInput::Drop(motion()));
        self.output();
    }
    fn enable(&mut self) {
        self.cmd("t=o:x=1");
        assert_eq!(self.event(), Seen::Drag(DragEvent::Offers(true)));
    }
    fn offer(&mut self) -> Offer {
        self.cmd("t=P:x=-1");
        let Seen::Drag(DragEvent::Start(o)) = self.event() else {
            panic!("expected start")
        };
        o
    }
    fn started(&mut self) {
        self.enable();
        self.cmd("t=o:o=3;text/plain");
        self.offer();
        self.drag(DragInput::StartResult(StartResult::Started));
        assert_eq!(self.output(), "\x1b]72;t=E:m=0;OK\x1b\\");
    }
    fn request(&mut self) -> u32 {
        self.cmd("t=r:x=1");
        let Seen::Drop(DropEvent::DataRequest {
            id,
            mime_index: 0,
            mime,
        }) = self.event()
        else {
            panic!("expected request")
        };
        assert_eq!(mime, b"text/plain");
        id
    }
}
fn motion() -> Motion {
    Motion {
        position: Position {
            cell_x: 2,
            cell_y: 1,
            pixel_x: 20,
            pixel_y: 18,
        },
        operations: Operations {
            copy: true,
            r#move: false,
        },
        mimes: vec![b"text/plain".to_vec()],
    }
}
#[test]
fn metadata() {
    assert_eq!(Meta::parse(""), Some(Meta::default()));
    for k in b"aAmMrRopPeEkq" {
        assert_eq!(Meta::parse(&format!("t={}", *k as char)).unwrap().kind, *k);
    }
    assert_eq!(
        Meta::parse("t=a:m=2:i=4294967295:o=3:x=-1:y=4:X=4294967295:Y=-2147483648:"),
        Some(Meta {
            kind: b'a',
            more: true,
            id: u32::MAX,
            op: 3,
            x: -1,
            y: 4,
            px: -1,
            py: i32::MIN
        })
    );
    for bad in [
        "t=z",
        "z=1",
        "x10",
        "x=notanumber",
        "x=-",
        "i=4294967296",
        "i=99999999999",
        "x=1z",
        "t=a: x=1",
        "t = a",
        "t",
        "t=",
        "x=",
        "t=r:x=",
        "x=1:t=",
        "x=+1",
        "x=00000000001",
        "m=-1",
        "t=m::",
    ] {
        assert_eq!(Meta::parse(bad), None, "{bad}");
    }
}
#[test]
fn query_and_capability_gates() {
    let mut h = Harness::new(false, false, true);
    for c in ["t=q", "t=a", "t=o:x=1", "t=o:o=1;mime", "t=r:x=1"] {
        h.cmd(c);
    }
    h.quiet();
    assert!(h.stream.handler.terminal.dnd.is_none());
    let mut h = Harness::new(true, false, true);
    h.cmd("t=q");
    h.stream.feed(b"\x1b]72;t=q:i=7\x07");
    assert_eq!(h.output(), "\x1b]72;t=q\x1b\\\x1b]72;t=q:i=7\x07");
    assert!(h.stream.handler.terminal.dnd.is_none());
    h.cmd("t=o:x=1");
    h.quiet();
    for cmd in ["t=o:o=1", "t=p", "t=P:x=-1"] {
        h.cmd(cmd);
        assert_eq!(
            h.output(),
            "\x1b]72;t=E:m=0;EPERM:drag out is not supported by this terminal\x1b\\"
        );
    }
    let mut h = Harness::new(false, true, true);
    h.cmd("t=a");
    h.cmd("t=r:x=1");
    h.quiet();
    assert!(h.stream.handler.terminal.dnd.is_none());
}
#[test]
fn kitten_047_drop() {
    let mut h = Harness::both();
    h.cmd("t=a:m=0;text/uri-list text/plain");
    h.cmd("t=a:x=1:m=0;1:5cff8247c477900a8727e2281fe890252f8848f87c224dd8dd7fb6303e94ddbd");
    assert_eq!(
        h.event(),
        Seen::Drop(DropEvent::Registration {
            accepting: true,
            mimes: vec![b"text/uri-list".to_vec(), b"text/plain".to_vec()]
        })
    );
    h.cmd("t=A");
    assert_eq!(
        h.event(),
        Seen::Drop(DropEvent::Registration {
            accepting: false,
            mimes: vec![]
        })
    );
    assert!(h.stream.handler.terminal.dnd.is_none());
    h.cmd("t=o:x=2");
    h.register();
    h.drop(DropInput::Move(motion()));
    assert_eq!(
        h.output(),
        "\x1b]72;t=m:x=2:y=1:X=20:Y=18:o=1:m=0;text/plain \x1b\\"
    );
    h.cmd("t=m:o=1:m=0;text/plain");
    assert_eq!(
        h.event(),
        Seen::Drop(DropEvent::Acceptance {
            operation: Operation::Copy,
            mimes: motion().mimes
        })
    );
    h.drop(DropInput::Drop(motion()));
    assert_eq!(
        h.output(),
        "\x1b]72;t=M:x=2:y=1:X=20:Y=18:o=1:m=0;text/plain \x1b\\"
    );
    h.drop(DropInput::Leave);
    h.quiet();
    let id = h.request();
    h.drop(DropInput::Data {
        id,
        bytes: b"hello from ghostty\n".to_vec(),
    });
    h.drop(DropInput::End(id));
    assert_eq!(
        h.output(),
        "\x1b]72;t=r:x=1:m=0;aGVsbG8gZnJvbSBnaG9zdHR5Cg==\x1b\\\x1b]72;t=r:x=1\x1b\\"
    );
    h.cmd("t=r:o=1");
    assert_eq!(h.event(), Seen::Drop(DropEvent::Concluded(Operation::Copy)));
    h.quiet();
}
#[test]
fn registration_acceptance_and_leave() {
    let mut h = Harness::both();
    h.cmd("t=a:i=5:m=1;text/");
    h.quiet();
    h.cmd("i=7;plain");
    assert_eq!(
        h.event(),
        Seen::Drop(DropEvent::Registration {
            accepting: true,
            mimes: motion().mimes
        })
    );
    h.drop(DropInput::Leave);
    h.quiet();
    for id in [5, 5, 9] {
        if id == 9 {
            h.cmd("t=a:i=9");
            h.event();
        }
        h.drop(DropInput::Move(motion()));
        assert_eq!(
            h.output(),
            format!("\x1b]72;t=m:x=2:y=1:X=20:Y=18:o=1:i={id}:m=0;text/plain \x1b\\")
        );
    }
    h.cmd("t=m:o=2:m=1; alpha  ");
    h.quiet();
    h.cmd("o=1;beta");
    assert_eq!(
        h.event(),
        Seen::Drop(DropEvent::Acceptance {
            operation: Operation::Move,
            mimes: vec![b"alpha".to_vec(), b"beta".to_vec()]
        })
    );
    h.drop(DropInput::Leave);
    assert_eq!(h.output(), "\x1b]72;t=m:x=-1:y=-1:i=9\x1b\\");
    h.drop(DropInput::Leave);
    h.quiet();
}
#[test]
fn access_requires_drop_and_only_offered_types() {
    let mut h = Harness::both();
    assert_eq!(
        h.stream.handler.drop_input(DropInput::Leave),
        Err(InputError::Inactive)
    );
    h.cmd("t=r:x=1");
    assert_eq!(
        h.output(),
        "\x1b]72;t=R:x=1:m=0;EPERM:drop data can only be requested after a drop\x1b\\"
    );
    h.register();
    h.drop(DropInput::Move(motion()));
    h.output();
    h.cmd("t=r:x=1");
    assert!(h.output().contains("EPERM"));
    h.drop(DropInput::Drop(motion()));
    h.output();
    for (keys, expected, err) in [
        ("x=-1", "x=-1", "ENOENT"),
        ("x=2", "x=2", "ENOENT"),
        ("x=1:y=2", "x=1:y=2", "EINVAL"),
        ("x=1:y=2:Y=3", "x=1:Y=3", "EINVAL"),
    ] {
        h.cmd(&format!("t=r:{keys}"));
        assert!(
            h.output()
                .starts_with(&format!("\x1b]72;t=R:{expected}:m=0;{err}:"))
        );
        h.quiet();
    }
    let id = h.request();
    h.cmd("t=r:x=");
    h.quiet();
    h.drop(DropInput::Data { id, bytes: vec![] });
    h.quiet();
    h.drop(DropInput::End(id));
    assert_eq!(h.output(), "\x1b]72;t=r:x=1\x1b\\");
}
#[test]
fn queue_keeps_errors_ordered_and_rejects_stale_ids() {
    let mut h = Harness::both();
    h.dropped();
    let id = h.request();
    h.cmd("t=r:x=9");
    h.stream.feed(b"\x1b]72;t=r:x=1\x07");
    h.quiet();
    h.drop(DropInput::Fail {
        id,
        reason: DropError::Denied,
    });
    assert_eq!(
        h.output(),
        "\x1b]72;t=R:x=1:m=0;EPERM:drop data request failed to read data\x1b\\\x1b]72;t=R:x=9:m=0;ENOENT:drop data request index out of bounds\x1b\\"
    );
    let Seen::Drop(DropEvent::DataRequest { id: next, .. }) = h.event() else {
        panic!()
    };
    assert_ne!(id, next);
    assert_eq!(
        h.stream.handler.drop_input(DropInput::End(id)),
        Err(InputError::Rejected)
    );
    h.drop(DropInput::End(next));
    assert_eq!(h.output(), "\x1b]72;t=r:x=1\x07");
    h.drop(DropInput::Move(motion()));
    assert_eq!(h.event(), Seen::Drop(DropEvent::Concluded(Operation::None)));
    h.drop(DropInput::Drop(motion()));
    h.cmd("t=A");
    assert_eq!(h.event(), Seen::Drop(DropEvent::Concluded(Operation::None)));
    assert!(matches!(
        h.event(),
        Seen::Drop(DropEvent::Registration {
            accepting: false,
            ..
        })
    ));
}
#[test]
fn queue_overflow_concludes() {
    let mut h = Harness::both();
    h.dropped();
    h.cmd("t=m:o=2");
    h.event();
    let id = h.request();
    for _ in 1..128 {
        h.cmd("t=r:x=1");
    }
    h.quiet();
    h.cmd("t=r:x=1");
    assert!(h.output().contains("EMFILE"));
    assert_eq!(h.event(), Seen::Drop(DropEvent::Concluded(Operation::Move)));
    assert_eq!(
        h.stream
            .handler
            .drop_input(DropInput::Data { id, bytes: vec![1] }),
        Err(InputError::Rejected)
    );
}
#[test]
fn wire_chunks() {
    let mut h = Harness::both();
    h.dropped();
    let id = h.request();
    h.drop(DropInput::Data {
        id,
        bytes: vec![0; 3073],
    });
    assert_eq!(
        h.output(),
        format!(
            "\x1b]72;t=r:x=1:m=1;{}\x1b\\\x1b]72;t=r:x=1:m=0;AA==\x1b\\",
            "A".repeat(4096)
        )
    );
    h.drop(DropInput::Data { id, bytes: vec![1] });
    assert_eq!(h.output(), "\x1b]72;t=r:x=1:m=0;AQ==\x1b\\");
    let mut out = vec![];
    reply(&mut out, "t=a", 7, &[b'a'; 4097], false, Terminator::Bel);
    assert_eq!(
        out,
        format!(
            "\x1b]72;t=a:i=7:m=1;{}\x07\x1b]72;t=a:i=7:m=0;a\x07",
            "a".repeat(4096)
        )
        .as_bytes()
    );
}

#[test]
fn kitten_049_drag() {
    let mut h = Harness::both();
    h.register();
    h.enable();
    h.drag(DragInput::Gesture(Position {
        pixel_x: 25,
        pixel_y: 30,
        ..motion().position
    }));
    assert_eq!(h.output(), "\x1b]72;t=o:x=2:y=1:X=25:Y=30\x1b\\");
    h.cmd("t=o:o=3:m=0;text/plain");
    h.cmd("t=p:x=-1:X=6:Y=1:m=0;74Wc");
    h.cmd("t=p:x=-1:X=6:Y=1");
    let o = h.offer();
    assert_eq!(
        o.items,
        [Item {
            mime: b"text/plain".to_vec(),
            pre_sent: None
        }]
    );
    assert_eq!(o.images[0].data, "\u{f15c}".as_bytes());
    assert_eq!(o.images[0].format, ImageFormat::Text);
    assert_eq!(o.image, Some(0));
    for input in [
        DragInput::StartResult(StartResult::Started),
        DragInput::Accepted(Some(0)),
        DragInput::Operation(Operation::Copy),
        DragInput::Dropped,
        DragInput::RequestData(0),
        DragInput::RequestData(0),
    ] {
        h.drag(input);
    }
    assert_eq!(
        h.output(),
        "\x1b]72;t=E:m=0;OK\x1b\\\x1b]72;t=e:x=1:y=0\x1b\\\x1b]72;t=e:x=2:o=1\x1b\\\x1b]72;t=e:x=3\x1b\\\x1b]72;t=e:x=5:y=0\x1b\\"
    );
    h.cmd("t=e:m=0;ZHJhZ2dlZCBmcm9tIGtpdHRl");
    h.cmd("t=e:m=0;bgo");
    h.cmd("t=e");
    let mut data = vec![];
    for expected in [Status::Pending, Status::Complete] {
        let Seen::Drag(DragEvent::Data {
            index: 0,
            bytes,
            status,
        }) = h.event()
        else {
            panic!()
        };
        assert_eq!(status, expected);
        data.extend(bytes);
    }
    assert_eq!(data, b"dragged from kitten\n");
    h.drag(DragInput::Finished(false));
    assert_eq!(h.output(), "\x1b]72;t=e:x=4:y=0\x1b\\");
    h.cmd("t=o:x=2");
    assert_eq!(h.event(), Seen::Drag(DragEvent::Offers(false)));
    assert!(h.stream.handler.terminal.dnd.is_some());
    h.cmd("t=A");
    assert!(h.stream.handler.terminal.dnd.is_none());
}

#[test]
fn offers_replaced_and_metadata_inherited() {
    let mut h = Harness::both();
    h.cmd("t=o:o=1;text");
    assert!(h.output().contains("not offerring drag"));
    h.enable();
    h.cmd("t=o:x=1");
    h.quiet();
    h.cmd("t=o;mime");
    assert!(h.output().contains("allowed operations are not set"));
    h.cmd("t=o:o=1;old");
    h.cmd("t=p;QQ==");
    h.cmd("t=o:o=3:i=45:m=1;text/");
    h.cmd("o=1:i=9;plain  text/html");
    h.cmd("t=p:x=1;m");
    h.quiet(); // An incomplete base64 group is valid until the offer ends.
    h.cmd("t=P:x=-1");
    assert!(h.output().contains("EINVAL"));
    h.cmd("t=o:o=3:i=45:m=1;text/");
    h.cmd("o=1:i=9;plain  text/html");
    h.cmd("t=p:x=1;");
    let o = h.offer();
    assert!(o.operations.copy && o.operations.r#move);
    assert_eq!(o.image, None);
    assert_eq!(
        o.items,
        [
            Item {
                mime: b"text/plain".to_vec(),
                pre_sent: None
            },
            Item {
                mime: b"text/html".to_vec(),
                pre_sent: Some(vec![])
            }
        ]
    );
    h.drag(DragInput::StartResult(StartResult::Started));
    assert_eq!(h.output(), "\x1b]72;t=E:i=45:m=0;OK\x1b\\");
}
#[test]
fn thumbnails_and_pre_sent_data() {
    let mut h = Harness::both();
    h.enable();
    h.cmd("t=o:o=1;text/plain");
    h.cmd("t=p:x=0:m=1;aG");
    h.cmd(";VsbG8gd29ybA");
    h.cmd("t=p:x=-1:y=32:X=1:Y=1;AAAM/w");
    h.cmd("t=p:x=-2:y=24:X=1:Y=1:o=75;AQID");
    h.cmd("t=p:x=-3;yA==");
    h.cmd("t=p:x=-4:y=100:X=1:Y=2;AQI=");
    h.cmd("t=p:x=-5;");
    h.cmd("t=P:x=1");
    let o = h.offer();
    assert_eq!(
        o.items[0].pre_sent.as_deref(),
        Some(b"hello worl".as_slice())
    );
    assert_eq!(o.image, Some(1));
    assert_eq!(o.images.len(), 4);
    assert_eq!(o.images[0].data, [0, 0, 12, 255]);
    assert_eq!(
        o.images[1],
        Image {
            format: ImageFormat::Rgba,
            width: 1,
            height: 1,
            opacity: 75,
            data: vec![1, 2, 3, 255]
        }
    );
    assert_eq!(o.images[2].format, ImageFormat::Text);
    assert_eq!(o.images[3].format, ImageFormat::Png);
    h.drag(DragInput::StartResult(StartResult::Started));
    h.cmd("t=P:x=4");
    assert_eq!(h.event(), Seen::Drag(DragEvent::Image(Some(4))));
    h.cmd("t=E:y=-1");
    assert_eq!(h.event(), Seen::Drag(DragEvent::Cancel));
}
#[test]
fn invalid_offer_parts_abort_without_start() {
    let mut h = Harness::both();
    h.enable();
    for (packet, reason) in [
        ("t=p:x=-15;AQID", "too many drag thumbnails"),
        ("t=p:x=-2147483648;AQID", "too many drag thumbnails"),
        ("t=p:x=-1:y=1;AQID", "unknown drag thumbnail format"),
        (
            "t=p:x=-1:y=32;AQID",
            "invalid drag thumbnail image dimensions",
        ),
        ("t=p:x=-1;!!!!", "could not base64 decode"),
        ("t=p:x=-1;A", "could not base64 decode"),
        ("t=p:x=-1:y=24:X=1:Y=1;AA==", "RGB data not correct size"),
        (
            "t=p:x=-1:y=32:X=2147483647:Y=2147483647;AA==",
            "thumbnail size incorrect",
        ),
        ("t=p:x=1;AA==", "idx too large"),
        ("t=p;!!!!", "error while decoding"),
        ("t=p;aGVsb", "error while decoding"),
    ] {
        h.cmd("t=o:o=3;text");
        h.cmd(packet);
        if h.stream.handler.output.is_empty() {
            h.cmd("t=P:x=-1");
        }
        assert!(h.output().contains(reason), "{packet}");
        h.quiet();
    }
}
#[test]
fn budgets_and_chunked_mime_limit() {
    let mut h = Harness::both();
    h.enable();
    h.stream.handler.terminal.dnd_limits = Limits {
        present_bytes: 3,
        buffered_bytes: 2,
    };
    for (cmd, msg) in [
        ("t=p;AAAA", "too much pre-sent data"),
        ("t=p:x=-1;AAAA", "drag thumbnails too large"),
    ] {
        h.cmd("t=o:o=1;mime");
        h.cmd(cmd);
        assert!(h.output().contains(msg));
    }
    h.cmd("t=o:o=1;mime");
    h.offer();
    h.drag(DragInput::StartResult(StartResult::Started));
    h.output();
    h.cmd("t=e;AQID");
    assert!(h.output().contains("EFBIG:too much drag source item data"));
    assert_eq!(h.event(), Seen::Drag(DragEvent::Cancel));
    for cmd in ["t=a:m=1;", "t=o:o=1:m=1;"] {
        let chunk = "a".repeat(2048);
        h.cmd(cmd);
        for _ in 0..512 {
            h.cmd(&format!("m=1;{chunk}"));
        }
        h.cmd(";a");
        if cmd.starts_with("t=o") {
            assert!(
                h.output()
                    .contains("EFBIG:drag source mimes size too large")
            );
        }
        h.quiet();
    }
}
#[test]
fn start_outcomes_and_input_phases() {
    let mut h = Harness::both();
    assert_eq!(
        h.stream.handler.drag_input(DragInput::RequestData(0)),
        Err(InputError::Inactive)
    );
    h.enable();
    assert_eq!(
        h.stream
            .handler
            .drag_input(DragInput::StartResult(StartResult::Started)),
        Err(InputError::Rejected)
    );
    h.cmd("t=e;AAAA");
    assert!(h.output().contains("has not been started"));
    for (result, code) in [(StartResult::Denied, "EPERM"), (StartResult::Failed, "EIO")] {
        h.cmd("t=o:o=1;mime");
        h.offer();
        h.drag(DragInput::StartResult(result));
        assert!(h.output().contains(code));
        h.quiet();
    }
    h.cmd("t=P:x=-1");
    assert!(h.output().contains("cannot start drag"));
}
#[test]
fn drag_cancel_and_errors() {
    for cmd in ["t=o:x=2", "t=E:y=-1", "t=e:y=2", "t=e;!!!", "t=o:o=1;new"] {
        let mut h = Harness::both();
        h.started();
        h.cmd(cmd);
        assert_eq!(h.event(), Seen::Drag(DragEvent::Cancel));
        if cmd == "t=o:x=2" {
            assert_eq!(h.event(), Seen::Drag(DragEvent::Offers(false)));
        } else if cmd != "t=E:y=-1" {
            assert!(h.output().contains("EINVAL"));
        }
        assert_eq!(
            h.stream.handler.drag_input(DragInput::RequestData(0)),
            Err(InputError::Inactive)
        );
        h.quiet();
    }
}
#[test]
fn data_error_allows_another_request() {
    let mut h = Harness::both();
    h.started();
    h.drag(DragInput::RequestData(0));
    h.output();
    h.cmd("t=E:y=0;EIO");
    assert_eq!(
        h.event(),
        Seen::Drag(DragEvent::Data {
            index: 0,
            bytes: vec![],
            status: Status::Failed
        })
    );
    h.drag(DragInput::RequestData(0));
    assert_eq!(h.output(), "\x1b]72;t=e:x=5:y=0\x1b\\");
    h.drag(DragInput::Accepted(None));
    h.drag(DragInput::Operation(Operation::Move));
    h.drag(DragInput::Finished(true));
    assert_eq!(
        h.output(),
        "\x1b]72;t=e:x=1\x1b\\\x1b]72;t=e:x=2:o=2\x1b\\\x1b]72;t=e:x=4:y=1\x1b\\"
    );
}
#[test]
fn registration_survives_reset_without_write_callback() {
    let mut h = Harness::new(true, true, false);
    h.register();
    h.cmd("t=a:m=1;part");
    h.stream.feed(b"\x1bc");
    h.cmd("t=q");
    h.drop(DropInput::Drop(motion()));
    h.request();
    h.quiet();
}
#[test]
fn serve_synchronously_from_callback() {
    struct Immediate;
    impl Effects for Immediate {
        fn supports(&self, k: EffectKind) -> bool {
            matches!(k, EffectKind::Drop | EffectKind::WritePty)
        }
        fn write_pty(&mut self, ctx: &mut TerminalHandler, b: &[u8]) {
            ctx.output.extend_from_slice(b);
        }
        fn drop_event(&mut self, ctx: &mut TerminalHandler, e: &DropEvent) {
            if let DropEvent::DataRequest { id, .. } = *e {
                ctx.drop_input(DropInput::Data {
                    id,
                    bytes: b"ok".to_vec(),
                })
                .unwrap();
                ctx.drop_input(DropInput::End(id)).unwrap();
            }
        }
    }
    let mut h = Harness::both();
    h.stream.handler.set_effects(Box::new(Immediate));
    h.cmd("t=a");
    h.drop(DropInput::Drop(motion()));
    h.output();
    h.cmd("t=r:x=1");
    assert_eq!(
        h.output(),
        "\x1b]72;t=r:x=1:m=0;b2s=\x1b\\\x1b]72;t=r:x=1\x1b\\"
    );
}

#[test]
fn serving_from_bell_delivers_queued_request_after_callback() {
    struct Host {
        first: Option<u32>,
    }
    impl Effects for Host {
        fn supports(&self, k: EffectKind) -> bool {
            matches!(
                k,
                EffectKind::Drop | EffectKind::WritePty | EffectKind::Bell
            )
        }
        fn write_pty(&mut self, ctx: &mut TerminalHandler, b: &[u8]) {
            ctx.output.push(b'W');
            ctx.output.extend_from_slice(b);
        }
        fn drop_event(&mut self, ctx: &mut TerminalHandler, e: &DropEvent) {
            if let DropEvent::DataRequest { id, .. } = *e {
                if self.first.is_none() {
                    self.first = Some(id);
                } else {
                    ctx.output.push(b'N');
                }
            }
        }
        fn bell(&mut self, ctx: &mut TerminalHandler) {
            ctx.drop_input(DropInput::End(self.first.unwrap())).unwrap();
        }
    }
    let mut h = Harness::both();
    h.stream.handler.set_effects(Box::new(Host { first: None }));
    h.cmd("t=a");
    h.drop(DropInput::Drop(motion()));
    h.output();
    h.cmd("t=r:x=1");
    h.cmd("t=r:x=1");
    h.stream.feed(b"\x07");
    assert_eq!(h.output(), "W\x1b]72;t=r:x=1\x1b\\N");
}

#[test]
fn lowering_thumbnail_budget_before_start_checks_decoded_total() {
    let mut h = Harness::both();
    h.enable();
    h.cmd("t=o:o=1;text/plain");
    h.cmd("t=p:x=-1:y=24:X=1:Y=1;AQID");
    h.cmd("t=p:x=-2:y=24:X=1:Y=1;AQID");
    h.stream.handler.terminal.dnd_limits.present_bytes = 3;
    h.cmd("t=P:x=-1");
    assert_eq!(
        h.output(),
        "\x1b]72;t=E:m=0;EFBIG:too large a drag thumbnail\x1b\\"
    );
    h.quiet();
}

#[test]
fn ignores_remote_data_and_terminal_only_packets() {
    let mut h = Harness::both();
    h.enable();
    h.dropped();
    for cmd in ["t=k;remote", "t=M:x=1", "t=R:x=1;EIO"] {
        h.cmd(cmd);
    }
    h.quiet();
    h.request();
}

#[test]
fn reset_interrupts_acceptance_without_losing_registration() {
    let mut h = Harness::new(true, false, true);
    h.cmd("t=a:i=5");
    assert!(matches!(
        h.event(),
        Seen::Drop(DropEvent::Registration {
            accepting: true,
            ..
        })
    ));
    h.cmd("t=m:o=1:m=1;text/pl");
    h.stream.feed(b"\x1bc");
    h.cmd("t=q");
    assert_eq!(h.output(), "\x1b]72;t=q\x1b\\");
    h.drop(DropInput::Move(motion()));
    assert_eq!(
        h.output(),
        "\x1b]72;t=m:x=2:y=1:X=20:Y=18:o=1:i=5:m=0;text/plain \x1b\\"
    );
    h.quiet();
}

#[test]
fn drag_effect_streams_second_item_without_write_callback() {
    let mut h = Harness::new(false, true, false);
    h.enable();
    h.cmd("t=o:o=1;text/plain text/html");
    h.cmd("t=p:x=0;aGVsbG8=");
    let offer = h.offer();
    assert_eq!(
        offer.items,
        [
            Item {
                mime: b"text/plain".to_vec(),
                pre_sent: Some(b"hello".to_vec())
            },
            Item {
                mime: b"text/html".to_vec(),
                pre_sent: None
            },
        ]
    );
    h.drag(DragInput::StartResult(StartResult::Started));
    h.drag(DragInput::RequestData(1));
    for (packet, data, status) in [
        ("t=e:y=1:m=1;PGh0", b"<ht".as_slice(), Status::Pending),
        ("t=e:y=1:m=1;bWw+", b"ml>", Status::Pending),
        ("t=e:y=1:m=0", b"", Status::Complete),
    ] {
        h.cmd(packet);
        assert_eq!(
            h.event(),
            Seen::Drag(DragEvent::Data {
                index: 1,
                bytes: data.to_vec(),
                status
            })
        );
    }
    h.cmd("t=E:y=-1");
    assert_eq!(h.event(), Seen::Drag(DragEvent::Cancel));
    h.quiet();
}

#[test]
fn mime_lists_preserve_raw_bytes_across_packets() {
    let mut h = Harness::both();
    h.stream
        .feed(b"\x1b]72;t=a:m=1;text/\xc3\x07\x1b]72;m=0;\xa9 raw/\xff\x07");
    let names = vec![b"text/\xc3\xa9".to_vec(), b"raw/\xff".to_vec()];
    assert_eq!(
        h.event(),
        Seen::Drop(DropEvent::Registration {
            accepting: true,
            mimes: names.clone(),
        })
    );
    h.stream.feed(b"\x1b]72;t=m:o=1;text/\xc3\xa9 raw/\xff\x07");
    assert_eq!(
        h.event(),
        Seen::Drop(DropEvent::Acceptance {
            operation: Operation::Copy,
            mimes: names.clone(),
        })
    );
    h.enable();
    h.stream.feed(b"\x1b]72;t=o:o=1;text/\xc3\xa9 raw/\xff\x07");
    assert_eq!(
        h.offer()
            .items
            .into_iter()
            .map(|i| i.mime)
            .collect::<Vec<_>>(),
        names
    );
    h.stream.feed(b"\x1b]72;t=q:i=\xff\x07");
    h.quiet();
}
