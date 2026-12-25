use std::sync::{Arc, Mutex, MutexGuard};

use super::super::{Effects, Stream};
use super::*;
use crate::paste::ReadFailed;
use crate::terminal::{Options, Terminal};

type Owned = Vec<(String, Vec<u8>)>;

#[derive(Clone, Copy, PartialEq)]
enum Answer {
    Read(ReadReply<'static>),
    Write(WriteReply),
}

/// What the embedder supports and answers, and what it was asked.
#[derive(Default)]
struct State {
    supported: Vec<EffectKind>,
    answers: Vec<Answer>,
    pty: Vec<Vec<u8>>,
    reads: Vec<SeenRead>,
    writes: Vec<SeenWrite>,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct SeenRead {
    location: Location,
    mimes: Vec<String>,
    list: bool,
    name: String,
    granted: bool,
    can_remember: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
struct SeenWrite {
    location: Location,
    contents: Owned,
    name: String,
    granted: bool,
    can_remember: bool,
}

#[derive(Clone)]
struct Host(Arc<Mutex<State>>);

impl Host {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap()
    }

    /// The replies since the last call.
    fn pty(&self) -> String {
        String::from_utf8(std::mem::take(&mut self.lock().pty).concat()).unwrap()
    }

    fn last_read(&self) -> SeenRead {
        self.lock().reads.last().unwrap().clone()
    }

    fn last_write(&self) -> SeenWrite {
        self.lock().writes.last().unwrap().clone()
    }

    /// Answer every request like this, in order. No answers is no reply.
    fn answer(&self, answers: &[Answer]) {
        self.lock().answers = answers.to_vec();
    }
}

impl Effects for Host {
    fn supports(&self, kind: EffectKind) -> bool {
        self.lock().supported.contains(&kind)
    }

    fn write_pty(&mut self, _: &mut TerminalHandler, bytes: &[u8]) {
        self.lock().pty.push(bytes.to_vec());
    }

    fn clipboard_write(
        &mut self,
        _: &mut TerminalHandler,
        write: &ClipboardWrite<'_>,
    ) -> Option<WriteReply> {
        let mut state = self.lock();
        let owned =
            |c: &Content<'_>| (String::from_utf8(c.mime.to_vec()).unwrap(), c.data.to_vec());
        state.writes.push(SeenWrite {
            location: write.location,
            contents: write.contents.iter().map(owned).collect(),
            name: write.name.to_owned(),
            granted: write.granted,
            can_remember: write.can_remember,
        });
        state.answers.iter().find_map(|answer| match answer {
            Answer::Write(reply) => Some(*reply),
            Answer::Read(_) => None,
        })
    }

    fn clipboard_read(
        &mut self,
        _: &mut TerminalHandler,
        read: &ClipboardRead<'_>,
        reply: &mut dyn FnMut(ReadReply<'_>),
    ) {
        let mut state = self.lock();
        state.reads.push(SeenRead {
            location: read.location,
            mimes: read.mimes.iter().map(|m| m.to_string()).collect(),
            list: read.list,
            name: read.name.to_owned(),
            granted: read.granted,
            can_remember: read.can_remember,
        });
        for answer in &state.answers {
            if let Answer::Read(answer) = answer {
                reply(*answer);
            }
        }
    }
}

const WRITTEN: Answer = Answer::Write(WriteReply::Success { remember: false });
const EMPTY: Answer = read_reply(&[]);

const fn read_reply(contents: &'static [Content<'static>]) -> Answer {
    Answer::Read(ReadReply::Success {
        contents,
        available: &[],
        remember: false,
    })
}

const fn content(mime: &'static str, data: &'static [u8]) -> Content<'static> {
    Content {
        mime: mime.as_bytes(),
        data,
    }
}

const TEXT: &str = "text/plain";
const GHOSTTY: Answer = read_reply(&[content(TEXT, b"Ghostty")]);

fn start(supported: &[EffectKind]) -> (Stream<TerminalHandler>, Host) {
    let host = Host(Arc::default());
    host.lock().supported = supported.to_vec();
    let mut handler = TerminalHandler::new(Terminal::new(Options::default()).unwrap());
    handler.set_effects(Box::new(host.clone()));
    (Stream::new(handler), host)
}

use EffectKind::{ClipboardRead as Reads, ClipboardWrite as Writes, WritePty};

fn owned(contents: &[(&str, &[u8])]) -> Owned {
    contents
        .iter()
        .map(|(mime, data)| (mime.to_string(), data.to_vec()))
        .collect()
}

/// An OSC 5522 packet.
fn packet(body: &str) -> Vec<u8> {
    format!("\x1b]5522;{body}\x1b\\").into_bytes()
}

fn send(s: &mut Stream<TerminalHandler>, packets: &[&str]) {
    for body in packets {
        s.feed(&packet(body));
    }
}

fn joined(packets: &[&str]) -> String {
    packets
        .iter()
        .map(|p| String::from_utf8(packet(p)).unwrap())
        .collect()
}

// base64: "text/plain" is dGV4dC9wbGFpbg==, "text/html" is dGV4dC9odG1s.
const GHOST: &str = "type=wdata:mime=dGV4dC9wbGFpbg==;R2hvc3Q=";
const COMMIT: &str = "type=wdata";

// Zig: "clipboard_write effect callback".
#[test]
fn osc_52_writes() {
    let (mut s, host) = start(&[]);
    s.feed(b"\x1b]52;c;aGVsbG8=\x1b\\After");
    assert_eq!(s.terminal().plain_string(), "After");
    assert!(host.lock().writes.is_empty());
    assert_eq!(s.handler.take_clipboard(), None);

    host.lock().supported = vec![Writes];
    host.answer(&[Answer::Write(WriteReply::Denied)]);
    for (sequence, location, data) in [
        ("\x1b]52;c;aGVsbG8=\x1b\\", Location::Standard, "hello"),
        ("\x1b]52;s;d29ybGQ=\x07", Location::Selection, "world"),
        ("\x1b]52;p;cHJpbWFyeQ==\x1b\\", Location::Primary, "primary"),
        ("\x1b]52;0;Y3V0\x1b\\", Location::Standard, "cut"),
        (
            "\x1b]52;x;ZmFsbGJhY2s=\x1b\\",
            Location::Standard,
            "fallback",
        ),
        ("\x1b]52;c;YQBi\x1b\\", Location::Standard, "a\0b"),
        (
            "\x1b]52;c;dW5wYWRkZWQ\x1b\\",
            Location::Standard,
            "unpadded",
        ),
        (
            "\x1b]1337;Copy=:aVRlcm0y\x1b\\",
            Location::Standard,
            "iTerm2",
        ),
    ] {
        s.feed(sequence.as_bytes());
        let expected = SeenWrite {
            location,
            contents: owned(&[(TEXT, data.as_bytes())]),
            ..Default::default()
        };
        assert_eq!(host.lock().writes.pop(), Some(expected), "{sequence:?}");
    }

    // No data clears the clipboard.
    s.feed(b"\x1b]52;s;\x1b\\");
    let cleared = SeenWrite {
        location: Location::Selection,
        ..Default::default()
    };
    assert_eq!(host.lock().writes.pop(), Some(cleared));

    // Reads aren't writes, and data that isn't base64 is ignored completely.
    for data in ["?", "***", "SGVs!!!bG8=", "aGVs bG8="] {
        s.feed(format!("\x1b]52;c;{data}\x1b\\").as_bytes());
        assert!(host.lock().writes.is_empty(), "{data:?}");
    }

    for part in ["\x1b]52;p;ZnJh", "Z21lbnRlZA==\x1b", "\\"] {
        s.feed(part.as_bytes());
    }
    assert_eq!(host.last_write().contents, owned(&[(TEXT, b"fragmented")]));
    assert_eq!(host.lock().writes.len(), 1);
}

// Zig: "clipboard_read effect callback".
#[test]
fn osc_52_reads() {
    let (mut s, host) = start(&[WritePty]);
    s.feed(b"\x1b]52;c;?\x1b\\");
    assert_eq!(host.pty(), "");

    host.lock().supported.push(Reads);
    const HELLO: &[Content<'static>] = &[content(TEXT, b"hello")];
    host.answer(&[read_reply(HELLO)]);
    s.feed(b"\x1b]52;c;?\x1b\\");
    assert_eq!(host.pty(), "\x1b]52;c;aGVsbG8=\x1b\\");
    let mut expected = SeenRead {
        mimes: vec![TEXT.to_owned()],
        ..Default::default()
    };
    assert_eq!(host.last_read(), expected);
    s.feed(b"\x1b]52;p;?\x07");
    assert_eq!(host.pty(), "\x1b]52;p;aGVsbG8=\x07");
    expected.location = Location::Primary;
    assert_eq!(host.last_read(), expected);

    // The first text is used, and only the first reply counts.
    const MIXED: &[Content<'static>] = &[
        content("image/png", b"\x89PNG"),
        content("UTF8_STRING", b"hi"),
        content(TEXT, b"no"),
    ];
    host.answer(&[read_reply(MIXED), GHOSTTY]);
    s.feed(b"\x1b]52;s;?\x1b\\");
    assert_eq!(host.pty(), "\x1b]52;s;aGk=\x1b\\");

    for answers in [
        &[][..],
        &[EMPTY],
        &[Answer::Read(ReadReply::Denied)],
        &[Answer::Read(ReadReply::Unsupported)],
        &[Answer::Read(ReadReply::Busy)],
        &[Answer::Read(ReadReply::IoError)],
    ] {
        host.answer(answers);
        s.feed(b"\x1b]52;c;?\x1b\\");
        assert_eq!(host.pty(), "\x1b]52;c;\x1b\\");
    }
}

// Zig: "kitty clipboard write transaction round trip".
#[test]
fn kitty_write() {
    let (mut s, host) = start(&[WritePty, Writes]);
    host.answer(&[WRITTEN]);
    send(
        &mut s,
        &[
            "type=write:id=42",
            GHOST,
            "type=wdata:mime=dGV4dC9wbGFpbg==;dHk=",
            "type=wdata:mime=dGV4dC9odG1s;PGI+aGk8L2I+",
            "type=walias:mime=dGV4dC9wbGFpbg==;VEVYVCBVVEY4X1NUUklORw==",
        ],
    );
    assert!(host.lock().writes.is_empty());
    assert_eq!(host.pty(), "");

    // A commit without a write in progress is ignored.
    send(&mut s, &[COMMIT, COMMIT]);
    assert_eq!(host.pty(), joined(&["type=write:status=DONE:id=42"]));
    assert_eq!(
        host.lock().writes,
        [SeenWrite {
            contents: owned(&[
                (TEXT, b"Ghostty"),
                ("text/html", b"<b>hi</b>"),
                ("TEXT", b"Ghostty"),
                ("UTF8_STRING", b"Ghostty"),
            ]),
            ..Default::default()
        }]
    );
}

// Zig: "kitty clipboard write result maps to response status".
#[test]
fn kitty_write_statuses() {
    use WriteReply as R;
    let (mut s, host) = start(&[WritePty, Writes]);
    for (reply, status) in [
        (Some(R::Success { remember: false }), "DONE"),
        (Some(R::Denied), "EPERM"),
        (Some(R::Unsupported), "ENOSYS"),
        (Some(R::Busy), "EBUSY"),
        (Some(R::InvalidData), "EINVAL"),
        (Some(R::IoError), "EIO"),
        (None, "EPERM"),
    ] {
        host.answer(&reply.map(Answer::Write).into_iter().collect::<Vec<_>>());
        send(&mut s, &["type=write", COMMIT]);
        assert_eq!(host.last_write(), SeenWrite::default());
        assert_eq!(
            host.pty(),
            joined(&[&format!("type=write:status={status}")])
        );
    }

    // The reply ends like the packet it answers.
    host.answer(&[WRITTEN]);
    s.feed(b"\x1b]5522;type=write:loc=primary\x1b\\\x1b]5522;type=wdata\x07");
    assert_eq!(host.last_write().location, Location::Primary);
    assert_eq!(host.pty(), "\x1b]5522;type=write:status=DONE\x07");
}

// Zig: "kitty clipboard write without clipboard effect responds ENOSYS",
// "kitty clipboard read without effect is denied with EPERM".
#[test]
fn kitty_requests_are_refused_without_callbacks() {
    let (mut with_effects, host) = start(&[WritePty]);
    let mut queued = Stream::new(TerminalHandler::new(
        Terminal::new(Options::default()).unwrap(),
    ));
    for (request, reply) in [
        ("type=write:id=x", "type=write:status=ENOSYS:id=x"),
        (GHOST, ""),
        (COMMIT, ""),
        (
            "type=read:loc=primary:id=*4 2*;dGV4dC9wbGFpbg==",
            "type=read:status=EPERM:id=42",
        ),
        ("type=read", "type=read:status=EPERM"),
        ("type=read;!!!", ""),
        ("type=read;/w==", ""),
        ("type=read:mime=!!!", ""),
    ] {
        let reply = match reply {
            "" => String::new(),
            reply => joined(&[reply]),
        };
        send(&mut with_effects, &[request]);
        assert_eq!(host.pty(), reply, "{request}");
        // The app, which has no callbacks at all, refuses in the same way.
        send(&mut queued, &[request]);
        assert_eq!(queued.handler.take_output(), reply.as_bytes(), "{request}");
    }
}

// The callback can be removed while a write is in progress.
#[test]
fn kitty_write_fails_if_the_callback_is_removed() {
    let (mut s, host) = start(&[WritePty, Writes]);
    send(&mut s, &["type=write:id=x", GHOST]);
    host.lock().supported = vec![WritePty];
    send(&mut s, &[COMMIT]);
    assert_eq!(host.pty(), joined(&["type=write:status=ENOSYS:id=x"]));
    assert!(host.lock().writes.is_empty());
}

// Zig: "kitty clipboard read round trip".
#[test]
fn kitty_read() {
    let (mut s, host) = start(&[WritePty, Reads]);
    const CONTENTS: &[Content<'static>] = &[
        content("image/png", b"\x89PNG"),
        content("text/html", b"<b>hi</b>"),
        content(TEXT, b"Ghostty"),
    ];
    host.answer(&[Answer::Read(ReadReply::Success {
        contents: CONTENTS,
        available: &[b"text/plain", b"text/html"],
        remember: false,
    })]);

    // ". text/plain text/html": served in the order of the request.
    send(
        &mut s,
        &["type=read:loc=primary:id=r1;LiB0ZXh0L3BsYWluIHRleHQvaHRtbA=="],
    );
    assert_eq!(
        host.last_read(),
        SeenRead {
            location: Location::Primary,
            mimes: vec![TEXT.to_owned(), "text/html".to_owned()],
            list: true,
            ..Default::default()
        }
    );
    assert_eq!(
        host.pty(),
        joined(&[
            "type=read:status=OK:loc=primary:id=r1",
            "type=read:status=DATA:id=r1:mime=Lg==;dGV4dC9wbGFpbiB0ZXh0L2h0bWwK",
            "type=read:status=DATA:id=r1:mime=dGV4dC9wbGFpbg==;R2hvc3R0eQ==",
            "type=read:status=DATA:id=r1:mime=dGV4dC9odG1s;PGI+aGk8L2I+",
            "type=read:status=DONE:id=r1",
        ])
    );

    // The list isn't sent unless it is asked for.
    s.feed(b"\x1b]5522;type=read:id=r2;dGV4dC9wbGFpbg==\x07");
    assert!(!host.last_read().list);
    assert_eq!(
        host.pty(),
        "\x1b]5522;type=read:status=OK:id=r2\x07\
         \x1b]5522;type=read:status=DATA:id=r2:mime=dGV4dC9wbGFpbg==;R2hvc3R0eQ==\x07\
         \x1b]5522;type=read:status=DONE:id=r2\x07"
    );

    send(&mut s, &["type=read;Lg=="]);
    let expected = SeenRead {
        list: true,
        ..Default::default()
    };
    assert_eq!(host.last_read(), expected);
    assert_eq!(
        host.pty(),
        joined(&[
            "type=read:status=OK",
            "type=read:status=DATA:mime=Lg==;dGV4dC9wbGFpbiB0ZXh0L2h0bWwK",
            "type=read:status=DONE",
        ])
    );
}

// Zig: "kitty clipboard read result maps to response status".
#[test]
fn kitty_read_statuses() {
    use ReadReply as R;
    let (mut s, host) = start(&[WritePty, Reads]);
    for (answers, status) in [
        (&[Answer::Read(R::Denied)][..], "EPERM"),
        (&[Answer::Read(R::Unsupported)], "ENOSYS"),
        (&[Answer::Read(R::Busy)], "EBUSY"),
        (&[Answer::Read(R::IoError)], "EIO"),
        (&[], "EPERM"),
        // Only the first reply counts.
        (&[Answer::Read(R::Busy), GHOSTTY], "EBUSY"),
    ] {
        host.answer(answers);
        send(&mut s, &["type=read:id=x;dGV4dC9wbGFpbg=="]);
        let reply = format!("type=read:status={status}:id=x");
        assert_eq!(host.pty(), joined(&[&reply]));
    }
    host.answer(&[EMPTY]);
    send(&mut s, &["type=read;dGV4dC9wbGFpbg=="]);
    assert_eq!(
        host.pty(),
        joined(&["type=read:status=OK", "type=read:status=DONE"])
    );
}

// Zig: "kitty clipboard read caps requested types".
#[test]
fn kitty_read_limits_the_number_of_types() {
    let (mut s, host) = start(&[WritePty, Reads]);
    // "a/0 a/1 a/2 a/3 a/4 a/5 ."
    send(&mut s, &["type=read;YS8wIGEvMSBhLzIgYS8zIGEvNCBhLzUgLg=="]);
    let read = host.last_read();
    assert_eq!(read.mimes, ["a/0", "a/1", "a/2", "a/3"]);
    assert!(read.list);
}

// base64: "secret" is c2VjcmV0, "other" is b3RoZXI=, "app" is YXBw.
const SECRET: &str = "type=read:pw=c2VjcmV0:name=YXBw;dGV4dC9wbGFpbg==";
const OTHER: &str = "type=read:pw=b3RoZXI=:name=YXBw;dGV4dC9wbGFpbg==";

// Zig: "kitty clipboard read password grants".
#[test]
fn kitty_read_passwords() {
    let (mut s, host) = start(&[WritePty, Reads]);
    let remember = Answer::Read(ReadReply::Success {
        contents: &[],
        available: &[],
        remember: true,
    });
    let mut read = |answer, request| {
        host.answer(&[answer]);
        send(&mut s, &[request]);
        let read = host.last_read();
        (read.name, read.granted, read.can_remember)
    };
    let app = || "app".to_owned();
    assert_eq!(read(remember, SECRET), (app(), false, true));
    assert_eq!(read(EMPTY, SECRET), (app(), true, true));
    assert_eq!(read(EMPTY, OTHER), (app(), false, true));

    // Without a name, a password doesn't count and isn't remembered.
    let nameless = (String::new(), false, false);
    let request = "type=read:pw=c2VjcmV0;dGV4dC9wbGFpbg==";
    assert_eq!(read(remember, request), nameless);
    let request = "type=read:pw=b3RoZXI=;dGV4dC9wbGFpbg==";
    assert_eq!(read(remember, request), nameless);
    assert_eq!(read(EMPTY, OTHER), (app(), false, true));

    // The embedder can still say no.
    host.pty();
    let denied = Answer::Read(ReadReply::Denied);
    assert_eq!(read(denied, SECRET), (app(), true, true));
    assert_eq!(host.pty(), joined(&["type=read:status=EPERM"]));
}

// Zig: "kitty clipboard read targets-only never consumes a one-time grant".
#[test]
fn listing_types_keeps_a_one_time_password() {
    let (mut s, host) = start(&[WritePty, Reads]);
    let grants = &mut s.handler.clipboard.grants;
    grants.grant("secret", Direction::Read, true);
    send(&mut s, &["type=read:pw=c2VjcmV0:name=YXBw;Lg=="]);
    assert!(!host.last_read().granted);
    send(&mut s, &[SECRET]);
    assert!(host.last_read().granted);
    send(&mut s, &[SECRET]);
    assert!(!host.last_read().granted);
}

// Zig: "kitty clipboard write password grants".
#[test]
fn kitty_write_passwords() {
    let (mut s, host) = start(&[WritePty, Writes, Reads]);
    let mut write = |answer, request| {
        host.answer(&[Answer::Write(answer)]);
        send(&mut s, &[request, COMMIT]);
        let write = host.last_write();
        (write.name, write.granted, write.can_remember)
    };
    let secret = "type=write:id=d:pw=c2VjcmV0:name=YXBw";
    let remember = WriteReply::Success { remember: true };
    let plain = WriteReply::Success { remember: false };
    let app = || "app".to_owned();
    assert_eq!(write(remember, secret), (app(), false, true));
    assert_eq!(write(plain, secret), (app(), true, true));
    let other = "type=write:pw=b3RoZXI=:name=YXBw";
    assert_eq!(write(plain, other), (app(), false, true));
    let nameless = write(remember, "type=write:pw=c2VjcmV0");
    assert_eq!(nameless, (String::new(), false, false));
    host.pty();
    assert_eq!(write(WriteReply::Denied, secret), (app(), true, true));
    assert_eq!(host.pty(), joined(&["type=write:status=EPERM:id=d"]));

    // Permission to write isn't permission to read.
    send(&mut s, &[SECRET]);
    assert!(!host.last_read().granted);
}

// Zig: "kitty clipboard malformed packets are silently dropped".
#[test]
fn malformed_packets_are_ignored() {
    let (mut s, host) = start(&[WritePty, Writes, Reads]);
    send(
        &mut s,
        &[
            "loc=primary",
            "type=bobr",
            "type=read:bare",
            "type=wdata:mime=!!!;R2hvc3Q=",
            GHOST,
            "type=walias:mime=dGV4dC9wbGFpbg==;VEVYVA==",
        ],
    );
    s.feed(b"ok");
    assert_eq!(host.pty(), "");
    assert!(host.lock().writes.is_empty() && host.lock().reads.is_empty());
    assert_eq!(s.terminal().plain_string(), "ok");
    assert!(!s.handler.semantic_failure);
}

// Zig: "kitty clipboard new write replaces in-flight transaction".
#[test]
fn new_write_replaces_an_unfinished_one() {
    let (mut s, host) = start(&[WritePty, Writes]);
    host.answer(&[WRITTEN]);
    send(
        &mut s,
        &[
            "type=write:id=old",
            GHOST,
            "type=write:id=new",
            "type=wdata:mime=dGV4dC9wbGFpbg==;bmV3",
            COMMIT,
        ],
    );
    assert_eq!(host.lock().writes.len(), 1);
    assert_eq!(host.last_write().contents, owned(&[(TEXT, b"new")]));
    assert_eq!(host.pty(), joined(&["type=write:status=DONE:id=new"]));
}

// Zig: "kitty clipboard invalid write packets abort with EINVAL", "...
// oversized text write aborts with EFBIG", "... invalid wdata chunk aborts with
// EINVAL".
#[test]
fn failed_write_is_reported_once() {
    let (mut s, host) = start(&[WritePty, Writes]);
    assert_eq!(s.handler.clipboard_write_max_bytes(), 64 * 1024 * 1024);
    s.handler.set_clipboard_write_max_bytes(Some(5));
    assert_eq!(s.handler.clipboard_write_max_bytes(), 5);
    for (bad, status) in [
        ("type=walias:mime=dGV4dC9wbGFpbg==;/w==", "EINVAL"),
        ("type=walias;VEVYVA==", "EINVAL"),
        ("type=walias:mime=//4=;VEVYVA==", "EINVAL"),
        ("type=wdata:mime=//4=;R2hvc3Q=", "EINVAL"),
        ("type=wdata:mime=dGV4dC9wbGFpbg==;!!!bad!!!", "EINVAL"),
        ("type=wdata:mime=dGV4dC9wbGFpbg==;dA==", "EFBIG"),
    ] {
        // These five bytes are just within the limit.
        send(&mut s, &["type=write:id=w", GHOST]);
        assert_eq!(host.pty(), "");
        send(&mut s, &[bad]);
        let reply = joined(&[&format!("type=write:status={status}:id=w")]);
        assert_eq!(host.pty(), reply, "{bad}");
        send(&mut s, &[GHOST, COMMIT]);
        assert_eq!(host.pty(), "", "{bad}");
        assert!(host.lock().writes.is_empty(), "{bad}");
    }
    assert!(!s.handler.semantic_failure);
}

// Zig: "kitty clipboard invalid read text does not abort a write".
#[test]
fn reads_do_not_disturb_a_write() {
    let (mut s, host) = start(&[WritePty, Writes, Reads]);
    host.answer(&[WRITTEN]);
    send(&mut s, &["type=write:id=w", GHOST]);
    send(&mut s, &["type=read;/w==", "type=read:mime=//4=;Lg=="]);
    assert!(host.lock().reads.is_empty());
    assert_eq!(host.pty(), "");
    send(&mut s, &[COMMIT]);
    assert_eq!(host.pty(), joined(&["type=write:status=DONE:id=w"]));
}

// Zig: "kitty clipboard wdata chunks split one base64 stream", "... unpadded
// wdata stream aborts at commit".
#[test]
fn write_data_is_one_base64_stream() {
    let (mut s, host) = start(&[WritePty, Writes]);
    host.answer(&[WRITTEN]);
    let chunk = |data| format!("type=wdata:mime=dGV4dC9wbGFpbg==;{data}");
    send(
        &mut s,
        &[
            "type=write",
            &chunk("c29"),
            &chunk("tZSBk"),
            &chunk("YXRh"),
            COMMIT,
        ],
    );
    assert_eq!(host.last_write().contents, owned(&[(TEXT, b"some data")]));
    assert_eq!(host.pty(), joined(&["type=write:status=DONE"]));

    send(&mut s, &["type=write", &chunk("SGVsbG8"), COMMIT]);
    assert_eq!(host.lock().writes.len(), 1);
    assert_eq!(host.pty(), joined(&["type=write:status=EINVAL"]));
}

// Zig: "kitty clipboard without write_pty still commits writes".
#[test]
fn writes_work_without_a_way_to_reply() {
    let (mut s, host) = start(&[Writes]);
    send(&mut s, &["type=write", GHOST, COMMIT, "type=read"]);
    assert_eq!(host.last_write().contents, owned(&[(TEXT, b"Ghost")]));
    assert!(host.lock().pty.is_empty());
}

// Zig: "full reset drops kitty clipboard grants".
#[test]
fn full_reset_forgets_passwords() {
    let (mut s, host) = start(&[WritePty, Reads]);
    let grants = &mut s.handler.clipboard.grants;
    grants.grant("secret", Direction::Read, false);
    send(&mut s, &[SECRET]);
    assert!(host.last_read().granted);
    s.feed(b"\x1bc");
    send(&mut s, &[SECRET]);
    assert!(!host.last_read().granted);
}

fn request<'a>(contents: &'a [Content<'a>], allow_unsafe: bool) -> PasteRequest<'a> {
    PasteRequest {
        source: PasteSource::Clipboard(Location::Standard),
        contents: PasteContents::Memory(contents),
        allow_unsafe,
    }
}

fn paste_text(
    s: &mut Stream<TerminalHandler>,
    text: &str,
    allow_unsafe: bool,
) -> Result<bool, PasteError> {
    let contents = [Content {
        mime: TEXT.as_bytes(),
        data: text.as_bytes(),
    }];
    s.handler.paste(request(&contents, allow_unsafe))
}

// Zig: "paste: no write_pty effect is an error". Here a host says so with
// `set_write_pty_enabled`, and the output queue stands in for a missing callback.
#[test]
fn paste_needs_write_pty() {
    let (mut s, host) = start(&[]);
    assert_eq!(paste_text(&mut s, "queued", false), Ok(true));
    assert_eq!(s.handler.take_output(), b"queued");
    host.lock().supported = vec![WritePty];
    assert_eq!(paste_text(&mut s, "hi", false), Ok(true));
    s.handler.set_write_pty_enabled(false);
    assert_eq!(paste_text(&mut s, "hi", false), Err(PasteError::NoWritePty));

    // Without callbacks, the text joins the other replies.
    let mut s = Stream::new(TerminalHandler::new(
        Terminal::new(Options::default()).unwrap(),
    ));
    assert_eq!(paste_text(&mut s, "hi", false), Ok(true));
    assert_eq!(s.handler.take_output(), b"hi");
}

// Zig: "paste: plain text converts newlines and strips unsafe bytes", "paste:
// unsafe text is refused unless allowed", "paste: bracketed paste frames the
// text".
#[test]
fn paste_unsafe_text() {
    use PasteError::Unsafe;
    let (mut s, host) = start(&[WritePty]);
    for (bracketed, text, refused, written) in [
        (false, "hel\x1blo wor\0ld", false, "hel lo wor ld"),
        (false, "rm -rf /\n", true, "rm -rf /\r"),
        (false, "rm -rf /\r", true, "rm -rf /\r"),
        (true, "a\nb", false, "\x1b[200~a\nb\x1b[201~"),
        (true, "a\r\nb", false, "\x1b[200~a\r\nb\x1b[201~"),
        (true, "a\x1b[201~b", true, "\x1b[200~a [201~b\x1b[201~"),
    ] {
        s.feed(if bracketed {
            b"\x1b[?2004h"
        } else {
            b"\x1b[?2004l"
        });
        let result = paste_text(&mut s, text, false);
        let expected = if refused { Err(Unsafe) } else { Ok(true) };
        assert_eq!(result, expected, "{text:?}");
        assert_eq!(host.pty().is_empty(), refused, "{text:?}");
        assert_eq!(paste_text(&mut s, text, true), Ok(true));
        assert_eq!(host.pty(), written, "{text:?}");
    }
}

// Zig: "paste: plain text ..." (the choice of type), "paste: no text
// representation writes nothing".
#[test]
fn paste_uses_the_first_text() {
    let (mut s, host) = start(&[WritePty]);
    let png = content("image/png", b"\x89PNG");
    let contents = [png, content("UTF8_STRING", b"hi"), content(TEXT, b"no")];
    assert_eq!(s.handler.paste(request(&contents, false)), Ok(true));
    assert_eq!(host.pty(), "hi");
    for contents in [&[][..], &[png], &[content(TEXT, b"")]] {
        assert_eq!(s.handler.paste(request(contents, false)), Ok(false));
        assert!(host.lock().pty.is_empty());
    }
}

// Zig: "paste: large text streams to the pty in chunks".
#[test]
fn large_paste_is_written_in_chunks() {
    let (mut s, host) = start(&[WritePty]);
    s.feed(b"\x1b[?2004h");
    let text = "x".repeat(10_000);
    assert_eq!(paste_text(&mut s, &text, false), Ok(true));
    let sizes: Vec<_> = host.lock().pty.iter().map(Vec::len).collect();
    assert_eq!(sizes, [4096, 4096, 1820]);
    assert_eq!(host.pty(), format!("\x1b[200~{text}\x1b[201~"));
}

/// Paste through a reader that yields `data`. Returns the types it read too.
fn paste_reader(
    s: &mut Stream<TerminalHandler>,
    data: Result<&str, ReadFailed>,
    allow_unsafe: bool,
) -> (Result<bool, PasteError>, Vec<Vec<u8>>) {
    let mimes: [&[u8]; 2] = [b"image/png", b"text/plain"];
    let mut reads = Vec::new();
    let result = s.handler.paste(PasteRequest {
        source: PasteSource::Clipboard(Location::Standard),
        contents: PasteContents::Reader {
            mimes: &mimes,
            read: &mut |handler, mime, out| {
                assert_eq!(handler.terminal.cols, 80);
                // The reader gets the caller's slice, not a copy.
                assert!(std::ptr::eq(mime, mimes[1]));
                reads.push(mime.to_vec());
                if data.is_err() {
                    out.extend_from_slice(b"partial");
                }
                out.extend_from_slice(data?.as_bytes());
                Ok(())
            },
        },
        allow_unsafe,
    });
    (result, reads)
}

// Zig: "paste: reader contents are read on demand", "paste: reader failure
// writes nothing".
#[test]
fn paste_reads_once_on_demand() {
    let (mut s, host) = start(&[WritePty, Reads]);
    let once = || vec![TEXT.as_bytes().to_vec()];
    let unsafe_text = "echo hi\nrm -rf /\n";
    assert_eq!(
        paste_reader(&mut s, Ok(unsafe_text), false),
        (Err(PasteError::Unsafe), once())
    );
    assert_eq!(paste_reader(&mut s, Ok(""), false), (Ok(false), once()));
    for allow_unsafe in [false, true] {
        assert_eq!(
            paste_reader(&mut s, Err(ReadFailed), allow_unsafe),
            (Err(PasteError::ReadFailed), once())
        );
    }
    assert!(host.lock().pty.is_empty());
    let pasted = paste_reader(&mut s, Ok(unsafe_text), true);
    assert_eq!(pasted, (Ok(true), once()));
    assert_eq!(host.pty(), "echo hi\rrm -rf /\r");

    // A paste event reads nothing, so the text can't be unsafe.
    s.feed(b"\x1b[?5522h");
    let pasted = paste_reader(&mut s, Ok(unsafe_text), false);
    assert_eq!(pasted, (Ok(true), vec![]));
    assert!(host.pty().contains(";aW1hZ2UvcG5nIHRleHQvcGxhaW4K\x1b\\"));
}

/// The password in a paste event, still in base64.
fn event_password(event: &str) -> String {
    let (_, rest) = event.split_once(":pw=").unwrap();
    rest.split('\x1b').next().unwrap().to_owned()
}

// Zig: "paste: mode 5522 sends an event the program can read with".
#[test]
fn paste_event_allows_one_read() {
    let (mut s, host) = start(&[WritePty, Reads]);
    host.answer(&[GHOSTTY]);
    s.feed(b"\x1b[?5522h\x1b[?2004h");
    let contents = [content(TEXT, b"secret"), content("image/png", b"")];
    assert_eq!(s.handler.paste(request(&contents, false)), Ok(true));
    assert_eq!(host.lock().pty.len(), 1);
    let event = host.pty();
    let pw = event_password(&event);
    assert_eq!(
        event,
        joined(&[
            &format!("type=read:status=OK:pw={pw}"),
            &format!("type=read:status=DATA:mime=Lg==:pw={pw};dGV4dC9wbGFpbiBpbWFnZS9wbmcK"),
            &format!("type=read:status=DONE:pw={pw}"),
        ])
    );

    let read = format!("type=read:pw={pw}:name=UGFzdGUgZXZlbnQ=;dGV4dC9wbGFpbg==");
    send(&mut s, &[&read]);
    assert!(host.last_read().granted);
    assert_eq!(host.last_read().name, "Paste event");
    assert_eq!(
        host.pty(),
        joined(&[
            "type=read:status=OK",
            "type=read:status=DATA:mime=dGV4dC9wbGFpbg==;R2hvc3R0eQ==",
            "type=read:status=DONE",
        ])
    );
    send(&mut s, &[&read]);
    assert!(!host.last_read().granted);

    host.pty();
    assert_eq!(s.handler.paste(request(&contents, false)), Ok(true));
    assert_ne!(event_password(&host.pty()), pw);
}

// Zig: "paste: mode 5522 reports the selection as primary", "paste: text source
// never becomes an event", "paste: mode 5522 without clipboard_read pastes text".
#[test]
fn paste_event_depends_on_source_and_callback() {
    let (mut s, host) = start(&[WritePty, Reads]);
    s.feed(b"\x1b[?5522h");
    let contents = [content(TEXT, b"hi")];
    let mut paste = |source| {
        let request = PasteRequest {
            source,
            ..request(&contents, false)
        };
        assert_eq!(s.handler.paste(request), Ok(true));
        (host.pty(), s.handler.clipboard.grants.len())
    };
    use PasteSource::{Clipboard, Text};
    assert_eq!(paste(Text), ("hi".to_owned(), 0));
    let (event, grants) = paste(Clipboard(Location::Standard));
    assert!(!event.contains("loc=") && grants == 1);
    for location in [Location::Primary, Location::Selection] {
        let (event, _) = paste(Clipboard(location));
        assert!(event.starts_with("\x1b]5522;type=read:status=OK:loc=primary:pw="));
        assert_eq!(event.matches("loc=").count(), 1);
    }
    host.lock().supported = vec![WritePty];
    assert_eq!(paste(Clipboard(Location::Standard)).0, "hi");
}

/// Requests that wait for an answer. None of this is in upstream's library.
mod queue {
    use super::*;
    use crate::paste::{PasteContents, PasteRequest, PasteSource};

    const ALL: ClipboardAccess = ClipboardAccess {
        read: true,
        write: true,
    };
    const SECRET: &[Content<'static>] = &[content(TEXT, b"secret")];
    // "secret" in base64.
    const ENCODED: &str = "c2VjcmV0";
    // The password "pw" of the program "app", asking for text/plain.
    const READ: &str = "type=read:id=7:pw=cHc=:name=YXBw;dGV4dC9wbGFpbg==";

    fn start(access: ClipboardAccess) -> Stream<TerminalHandler> {
        let mut handler = TerminalHandler::new(Terminal::new(Options::default()).unwrap());
        handler.set_clipboard_queue(Some(access));
        Stream::new(handler)
    }

    fn output(s: &mut Stream<TerminalHandler>) -> String {
        String::from_utf8(s.handler.take_output()).unwrap()
    }

    fn take_read(s: &mut Stream<TerminalHandler>) -> ReadRequest {
        match s.handler.take_clipboard_requests().pop() {
            Some(ClipboardRequest::Read(read)) => read,
            other => panic!("expected a read, got {other:?}"),
        }
    }

    fn take_write(s: &mut Stream<TerminalHandler>) -> WriteRequest {
        match s.handler.take_clipboard_requests().pop() {
            Some(ClipboardRequest::Write(write)) => write,
            other => panic!("expected a write, got {other:?}"),
        }
    }

    fn success(remember: bool) -> ReadReply<'static> {
        ReadReply::Success {
            contents: SECRET,
            available: &[b"text/plain"],
            remember,
        }
    }

    #[test]
    fn reads_send_nothing_until_they_are_answered() {
        let mut s = start(ALL);
        s.feed(b"\x1b]52;p;?\x07");
        send(&mut s, &[READ]);
        s.feed(b"more output");
        assert_eq!(output(&mut s), "");

        let mut requests = s.handler.take_clipboard_requests();
        assert_eq!(requests.len(), 2);
        assert!(s.handler.take_clipboard_requests().is_empty());
        let (Some(ClipboardRequest::Read(kitty)), Some(ClipboardRequest::Read(osc_52))) =
            (requests.pop(), requests.pop())
        else {
            panic!()
        };
        assert_eq!(osc_52.location(), Location::Primary);
        assert_eq!(
            (osc_52.mimes(), osc_52.name()),
            (&[TEXT.to_owned()][..], "")
        );
        assert!(osc_52.needs_permission() && !osc_52.can_remember());
        assert_eq!((kitty.name(), kitty.list()), ("app", false));
        assert!(kitty.needs_permission() && kitty.can_remember());

        // In any order, with the terminator and id of each.
        assert!(s.handler.answer_clipboard_read(kitty, success(false)));
        assert_eq!(
            output(&mut s),
            joined(&[
                "type=read:status=OK:id=7",
                &format!("type=read:status=DATA:id=7:mime=dGV4dC9wbGFpbg==;{ENCODED}"),
                "type=read:status=DONE:id=7",
            ])
        );
        assert!(s.handler.answer_clipboard_read(osc_52, success(true)));
        assert_eq!(output(&mut s), format!("\x1b]52;p;{ENCODED}\x07"));
        // OSC 52 has no way to remember a program.
        s.feed(b"\x1b]52;p;?\x07");
        assert!(take_read(&mut s).needs_permission());
    }

    #[test]
    fn refused_reads_hold_no_data() {
        for (reply, status) in [
            (ReadReply::Denied, "EPERM"),
            (ReadReply::Unsupported, "ENOSYS"),
            (ReadReply::Busy, "EBUSY"),
            (ReadReply::IoError, "EIO"),
        ] {
            let mut s = start(ALL);
            send(&mut s, &[READ]);
            let read = take_read(&mut s);
            assert!(s.handler.answer_clipboard_read(read, reply));
            let expected = joined(&[&format!("type=read:status={status}:id=7")]);
            assert_eq!(output(&mut s), expected);
            s.feed(b"\x1b]52;c;?\x07");
            let read = take_read(&mut s);
            assert!(s.handler.answer_clipboard_read(read, reply));
            assert_eq!(output(&mut s), "\x1b]52;c;\x07");
            // Being refused is not remembered as permission.
            send(&mut s, &[READ]);
            assert!(take_read(&mut s).needs_permission());
        }
        // Without an answer there is no reply.
        let mut s = start(ALL);
        send(&mut s, &[READ]);
        drop(take_read(&mut s));
        assert_eq!(output(&mut s), "");
    }

    #[test]
    fn permission_is_remembered_only_when_asked_and_until_a_reset() {
        let mut s = start(ALL);
        for remember in [false, true] {
            send(&mut s, &[READ]);
            let read = take_read(&mut s);
            assert!(read.needs_permission());
            s.handler.answer_clipboard_read(read, success(remember));
        }
        send(&mut s, &[READ]);
        assert!(!take_read(&mut s).needs_permission());
        // Another password, no name, or the other direction.
        for other in [
            "type=read:pw=b3RoZXI=:name=YXBw;dGV4dC9wbGFpbg==",
            "type=read:pw=cHc=;dGV4dC9wbGFpbg==",
        ] {
            send(&mut s, &[other]);
            assert!(take_read(&mut s).needs_permission(), "{other}");
        }
        send(&mut s, &["type=write:pw=cHc=:name=YXBw", COMMIT]);
        assert!(take_write(&mut s).needs_permission());

        s.feed(b"\x1bc");
        send(&mut s, &[READ]);
        assert!(take_read(&mut s).needs_permission());

        // A list of types is free.
        send(&mut s, &["type=read;Lg=="]);
        let read = take_read(&mut s);
        assert!(read.list() && !read.needs_permission());
    }

    #[test]
    fn answers_reach_only_the_terminal_that_asked_and_not_after_a_reset() {
        let (mut s, mut other) = (start(ALL), start(ALL));
        send(&mut s, &[READ]);
        let request = ClipboardRequest::Read(take_read(&mut s));
        assert!(s.handler.is_clipboard_request_current(&request));
        assert!(!other.handler.is_clipboard_request_current(&request));
        let ClipboardRequest::Read(read) = request else {
            panic!()
        };
        assert!(!other.handler.answer_clipboard_read(read, success(true)));
        assert_eq!(output(&mut other), "");

        send(
            &mut s,
            &[READ, "type=write:pw=cHc=:name=YXBw", COMMIT, READ],
        );
        let requests = s.handler.take_clipboard_requests();
        send(&mut s, &[READ]);
        s.feed(b"\x1bc");
        assert!(s.handler.take_clipboard_requests().is_empty());
        for request in requests {
            assert!(!s.handler.is_clipboard_request_current(&request));
            assert!(!match request {
                ClipboardRequest::Read(read) =>
                    s.handler.answer_clipboard_read(read, success(true)),
                ClipboardRequest::Write(write) => s
                    .handler
                    .answer_clipboard_write(write, WriteReply::Success { remember: true }),
            });
        }
        assert_eq!(output(&mut s), "");
        // A late "remember" must not count either.
        send(&mut s, &[READ]);
        assert!(take_read(&mut s).needs_permission());
    }

    #[test]
    fn writes_are_decoded_and_reported() {
        let mut s = start(ALL);
        send(
            &mut s,
            &[
                "type=write:id=9:loc=primary",
                GHOST,
                "type=walias:mime=dGV4dC9wbGFpbg==;VEVYVA==",
                COMMIT,
            ],
        );
        assert_eq!(output(&mut s), "");
        let write = take_write(&mut s);
        assert_eq!(write.location(), Location::Primary);
        assert_eq!(
            write.contents(),
            [content(TEXT, b"Ghost"), content("TEXT", b"Ghost")]
        );
        assert!(write.needs_permission() && !write.can_remember());
        s.handler
            .answer_clipboard_write(write, WriteReply::Success { remember: false });
        assert_eq!(output(&mut s), joined(&["type=write:status=DONE:id=9"]));

        // OSC 52 writes keep their order, and only the last of a run is left.
        s.feed(b"\x1b]52;c;YQ==\x07\x1b]52;c;Yg==\x07\x1b]52;c;?\x07\x1b]52;c;\x07\x1b]52;c;!\x07");
        assert_eq!(s.handler.take_clipboard(), None);
        let requests = s.handler.take_clipboard_requests();
        let [
            ClipboardRequest::Write(b),
            ClipboardRequest::Read(_),
            ClipboardRequest::Write(clear),
        ] = &requests[..]
        else {
            panic!("{requests:?}")
        };
        assert_eq!(b.contents(), [content(TEXT, b"b")]);
        assert!(clear.contents().is_empty());
    }

    #[test]
    fn denied_access_is_refused_without_a_request() {
        let mut s = start(ClipboardAccess::default());
        s.feed(b"\x1b]52;c;?\x07\x1b]52;c;YQ==\x07");
        send(&mut s, &[READ, "type=write:id=9", GHOST, COMMIT]);
        assert_eq!(
            output(&mut s),
            joined(&[
                "type=read:status=EPERM:id=7",
                "type=write:status=EPERM:id=9"
            ])
        );
        assert!(s.handler.take_clipboard_requests().is_empty());
        assert_eq!(s.handler.take_clipboard(), None);

        // Access that ends during a write refuses it at its end.
        s.handler.set_clipboard_queue(Some(ALL));
        send(&mut s, &["type=write:id=9", GHOST]);
        s.handler.set_clipboard_queue(Some(ClipboardAccess {
            read: true,
            write: false,
        }));
        send(&mut s, &[COMMIT]);
        assert_eq!(output(&mut s), joined(&["type=write:status=EPERM:id=9"]));
        // A change keeps the requests that wait, and turning it off ends them.
        send(&mut s, &[READ]);
        let request = ClipboardRequest::Read(take_read(&mut s));
        s.handler.set_clipboard_queue(Some(ALL));
        assert!(s.handler.is_clipboard_request_current(&request));
        s.handler.set_clipboard_queue(None);
        assert!(!s.handler.is_clipboard_request_current(&request));
    }

    #[test]
    fn waiting_requests_are_bounded() {
        let mut s = start(ALL);
        for _ in 0..MAX_QUEUED + 2 {
            send(&mut s, &[READ]);
        }
        send(&mut s, &["type=write:id=9", COMMIT]);
        s.feed(b"\x1b]52;c;?\x07");
        let denied = "type=read:status=EPERM:id=7";
        assert_eq!(
            output(&mut s),
            joined(&[denied, denied, "type=write:status=EPERM:id=9"]) + "\x1b]52;c;\x07"
        );
        assert_eq!(s.handler.take_clipboard_requests().len(), MAX_QUEUED);

        // The data that waits has the same limit as one write.
        s.handler.set_clipboard_write_max_bytes(Some(8));
        for _ in 0..2 {
            send(&mut s, &["type=write:id=9", GHOST, COMMIT]);
        }
        assert_eq!(output(&mut s), joined(&["type=write:status=EPERM:id=9"]));
        assert_eq!(s.handler.take_clipboard_requests().len(), 1);
    }

    #[test]
    fn aliases_count_towards_the_limit() {
        let mut s = start(ALL);
        let alias = "type=walias:mime=dGV4dC9wbGFpbg==;VEVYVA==";
        // "Ghost" and one alias are 10 bytes.
        for (max, status) in [(9, Some("EFBIG")), (10, None)] {
            s.handler.set_clipboard_write_max_bytes(Some(max));
            send(&mut s, &["type=write:id=9", GHOST, alias, COMMIT]);
            let refusal = status.map(|s| joined(&[&format!("type=write:status={s}:id=9")]));
            assert_eq!(output(&mut s), refusal.unwrap_or_default());
            let taken = s.handler.take_clipboard_requests().len();
            assert_eq!(taken, usize::from(status.is_none()));
        }
    }

    #[test]
    fn a_refused_copy_keeps_the_one_before() {
        let mut s = start(ALL);
        s.handler.set_clipboard_write_max_bytes(Some(8));
        send(&mut s, &["type=write", GHOST, COMMIT]);
        // "old" still fits beside "Ghost", "too long" does not.
        s.feed(b"\x1b]52;c;b2xk\x07\x1b]52;c;dG9vIGxvbmc=\x07");
        let write = take_write(&mut s);
        assert_eq!(write.contents(), [content(TEXT, b"old")]);
    }

    #[test]
    fn debug_output_of_packets_hides_passwords_and_data() {
        let raw = "type=wdata:pw=aHVudGVyMg==:name=YXBw";
        let shown = format!("{:?}", Metadata::parse(raw).unwrap());
        assert!(shown.contains("has_password: true"));
        assert!(!shown.contains("hunter2"), "{shown}");
        let command = KittyClipboardProtocol {
            metadata: raw.to_owned(),
            payload: Some("R2hvc3Q=".to_owned()),
            terminator: Terminator::St,
        };
        let shown = format!("{command:?}");
        assert!(!shown.contains("aHVudGVyMg"), "{shown}");
        assert!(!shown.contains("R2hvc3Q"), "{shown}");
        let mut parser = crate::osc::Parser::with_allocator();
        parser.next_slice(b"52;c;R2hvc3Q=");
        let shown = format!("{:?}", parser.end(None).unwrap());
        assert!(
            shown.contains("8 bytes") && !shown.contains("R2hvc3Q"),
            "{shown}"
        );
    }

    #[test]
    fn a_paste_event_allows_one_read_without_asking() {
        let mut s = start(ALL);
        let paste = |s: &mut Stream<TerminalHandler>| {
            s.handler.paste(PasteRequest {
                source: PasteSource::Clipboard(Location::Standard),
                contents: PasteContents::Reader {
                    mimes: &[b"text/plain"],
                    read: &mut |_, _, buffer| {
                        buffer.extend_from_slice(b"secret");
                        Ok(())
                    },
                },
                allow_unsafe: false,
            })
        };
        s.feed(b"\x1b[?5522h");
        assert_eq!(paste(&mut s), Ok(true));
        let event = output(&mut s);
        assert!(!event.contains(ENCODED) && !event.contains("secret"));
        let (_, rest) = event.split_once(":pw=").unwrap();
        let password = rest.split([':', ';', '\x1b']).next().unwrap();
        let read = format!("type=read:pw={password}:name=YXBw;dGV4dC9wbGFpbg==");
        send(&mut s, &[&read, &read]);
        let granted: Vec<_> = s
            .handler
            .take_clipboard_requests()
            .iter()
            .map(|request| match request {
                ClipboardRequest::Read(read) => !read.needs_permission(),
                ClipboardRequest::Write(_) => panic!(),
            })
            .collect();
        assert_eq!(granted, [true, false]);

        // If reads are refused, the text is pasted instead.
        s.handler
            .set_clipboard_queue(Some(ClipboardAccess::default()));
        assert_eq!(paste(&mut s), Ok(true));
        assert_eq!(output(&mut s), "secret");
    }

    #[test]
    fn debug_output_hides_contents_and_passwords() {
        let mut s = start(ALL);
        // The password is "hunter2".
        send(
            &mut s,
            &[
                "type=write:pw=aHVudGVyMg==:name=YXBw",
                GHOST,
                COMMIT,
                "type=read:pw=aHVudGVyMg==:name=YXBw;dGV4dC9wbGFpbg==",
            ],
        );
        s.feed(b"\x1b]52;c;R2hvc3Q=\x07");
        let shown = format!("{:?}", s.handler.take_clipboard_requests());
        assert!(shown.contains("5 bytes") && shown.contains("app"));
        assert!(
            !shown.contains("Ghost") && !shown.contains("hunter2"),
            "{shown}"
        );
    }

    #[test]
    fn callbacks_take_precedence_over_the_queue() {
        let (mut s, host) = super::start(&[WritePty, Reads]);
        s.handler.set_clipboard_queue(Some(ALL));
        host.answer(&[GHOSTTY]);
        s.feed(b"\x1b]52;c;?\x07");
        assert_eq!(host.pty(), "\x1b]52;c;R2hvc3R0eQ==\x07");
        assert!(s.handler.take_clipboard_requests().is_empty());
    }
}
