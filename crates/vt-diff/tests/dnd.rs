//! Compare drag and drop (OSC 72) with libghostty-vt 1.1.0.
//!
//! The C API leaves drag and drop out, so `dnd-reference/` is a small Zig program that runs these
//! scripts on 1.1.0's own code. 1.1.0 never changes, so what it did is recorded, as hashes, in
//! `baseline/dnd.tsv`, and the test needs neither Zig nor the library. To see how a script
//! differs, or to record after changing the scripts:
//!
//! ```text
//! DND_REFERENCE=$(scripts/build-dnd-reference.sh) cargo test -p vt-diff --release --test dnd
//! DND_RECORD=1 DND_REFERENCE=… cargo test …
//! ```
//!
//! A script has one command per line, with bytes as hex. `feed` is output from the program, and
//! the rest is what the app reports about the pointer and the data. The log has every event with
//! all its fields, every byte sent to the program, and whether each input was accepted.

use std::fmt::Write as _;
use std::io::Write as _;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use qwertty_term_vt::dnd::{
    DragEvent, DragInput, DropError, DropEvent, DropInput, InputError, Limits, Motion, Operation,
    Operations, Position, StartResult,
};
use qwertty_term_vt::stream::{EffectKind, Effects, Stream, TerminalHandler};
use qwertty_term_vt::terminal::{Options, Terminal};
use vt_diff::ratchet::{FNV_START, fnv};
use vt_diff::suites::in_parallel;

const RECORDED: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/baseline/dnd.tsv");
const GENERATED: usize = 10_000;
/// Generated scripts per recorded hash.
const BATCH: usize = 100;

// --- the Rust engine ---

fn hex(bytes: &[u8]) -> String {
    if bytes.is_empty() {
        return "-".into();
    }
    bytes.iter().fold(String::new(), |mut out, byte| {
        write!(out, "{byte:02x}").unwrap();
        out
    })
}

fn unhex(word: &str) -> Vec<u8> {
    if word == "-" {
        return Vec::new();
    }
    (0..word.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&word[i..i + 2], 16).expect("hex"))
        .collect()
}

fn list(mimes: &[Vec<u8>]) -> String {
    mimes.iter().map(|mime| format!(" {}", hex(mime))).collect()
}

fn index(value: Option<u32>) -> String {
    value.map_or("-".into(), |i| i.to_string())
}

#[derive(Default)]
struct Log {
    text: String,
    pty: Vec<u8>,
    last_id: u32,
}

impl Log {
    /// Record what was sent to the program since the last event, as one write.
    fn flush(&mut self) {
        if !self.pty.is_empty() {
            let bytes = std::mem::take(&mut self.pty);
            writeln!(self.text, "write {}", hex(&bytes)).unwrap();
        }
    }

    fn line(&mut self, line: &str) {
        self.flush();
        self.text.push_str(line);
        self.text.push('\n');
    }
}

struct Host {
    log: Arc<Mutex<Log>>,
    drop: bool,
    drag: bool,
    pty: bool,
}

impl Effects for Host {
    fn supports(&self, kind: EffectKind) -> bool {
        match kind {
            EffectKind::Drop => self.drop,
            EffectKind::Drag => self.drag,
            EffectKind::WritePty => self.pty,
            _ => false,
        }
    }

    fn write_pty(&mut self, _: &mut TerminalHandler, bytes: &[u8]) {
        self.log.lock().unwrap().pty.extend_from_slice(bytes);
    }

    fn drop_event(&mut self, _: &mut TerminalHandler, event: &DropEvent) {
        let mut log = self.log.lock().unwrap();
        let line = match event {
            DropEvent::Registration { accepting, mimes } => {
                format!("registration {}{}", u8::from(*accepting), list(mimes))
            }
            DropEvent::Acceptance { operation, mimes } => {
                format!("acceptance {}{}", *operation as u32, list(mimes))
            }
            DropEvent::DataRequest {
                id,
                mime_index,
                mime,
            } => {
                log.last_id = *id;
                format!("data-request {id} {mime_index} {}", hex(mime))
            }
            DropEvent::Concluded(operation) => format!("concluded {}", *operation as u32),
        };
        log.line(&line);
    }

    fn drag_event(&mut self, _: &mut TerminalHandler, event: &DragEvent) {
        let line = match event {
            DragEvent::Offers(on) => format!("offers {}", u8::from(*on)),
            DragEvent::Image(i) => format!("image {}", index(*i)),
            DragEvent::Data {
                index,
                bytes,
                status,
            } => format!("data {index} {} {}", *status as u32, hex(bytes)),
            DragEvent::Cancel => "cancel".into(),
            DragEvent::Start(offer) => {
                let mut line = format!(
                    "start {} {} {}",
                    u8::from(offer.operations.copy),
                    u8::from(offer.operations.r#move),
                    index(offer.image)
                );
                for item in &offer.items {
                    let bytes = item.pre_sent.as_deref().map_or("none".into(), hex);
                    write!(line, " item {} {bytes}", hex(&item.mime)).unwrap();
                }
                for i in &offer.images {
                    write!(
                        line,
                        " image {} {} {} {} {}",
                        i.format as u32,
                        i.width,
                        i.height,
                        i.opacity,
                        hex(&i.data)
                    )
                    .unwrap();
                }
                line
            }
        };
        self.log.lock().unwrap().line(&line);
    }
}

enum Input {
    Drop(DropInput),
    Drag(DragInput),
}

fn parse(name: &str, words: &[&str], last_id: u32) -> Input {
    let number = |i: usize| words[i].parse::<u32>().expect("a number");
    let id = || last_id.wrapping_sub(number(0));
    let position = || Position {
        cell_x: number(0),
        cell_y: number(1),
        pixel_x: words[2].parse().expect("a number"),
        pixel_y: words[3].parse().expect("a number"),
    };
    let motion = || Motion {
        position: position(),
        operations: Operations {
            copy: number(4) & 1 != 0,
            r#move: number(4) & 2 != 0,
        },
        mimes: words[5..].iter().map(|word| unhex(word)).collect(),
    };
    match name {
        "move" => Input::Drop(DropInput::Move(motion())),
        "drop" => Input::Drop(DropInput::Drop(motion())),
        "leave" => Input::Drop(DropInput::Leave),
        "serve" => Input::Drop(DropInput::Data {
            id: id(),
            bytes: unhex(words[1]),
        }),
        "end" => Input::Drop(DropInput::End(id())),
        "fail" => Input::Drop(DropInput::Fail {
            id: id(),
            reason: [
                DropError::Io,
                DropError::NotFound,
                DropError::Denied,
                DropError::TooLarge,
                DropError::OutOfMemory,
            ][number(1) as usize],
        }),
        "gesture" => Input::Drag(DragInput::Gesture(position())),
        "started" => Input::Drag(DragInput::StartResult(
            [
                StartResult::Started,
                StartResult::Denied,
                StartResult::Failed,
            ][number(0) as usize],
        )),
        "accepted" => Input::Drag(DragInput::Accepted(words[0].parse().ok())),
        "operation" => Input::Drag(DragInput::Operation(Operation::from(number(0)))),
        "dropped" => Input::Drag(DragInput::Dropped),
        "finished" => Input::Drag(DragInput::Finished(number(0) != 0)),
        "request" => Input::Drag(DragInput::RequestData(number(0))),
        _ => panic!("unknown command {name}"),
    }
}

/// Run one script, and return its log in the same form as the Zig program's.
fn run_rust(script: &str) -> String {
    let log = Arc::new(Mutex::new(Log::default()));
    let mut stream = None;
    for line in script.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        let (name, words) = (words[0], &words[1..]);
        let limits = |present: &str, buffered: &str| Limits {
            present_bytes: present.parse().expect("a number"),
            buffered_bytes: buffered.parse().expect("a number"),
        };
        if name == "new" {
            let mut handler = TerminalHandler::new(Terminal::new(Options::default()).unwrap());
            handler.terminal.dnd_limits = limits(words[3], words[4]);
            handler.set_effects(Box::new(Host {
                log: log.clone(),
                drop: words[0] == "1",
                drag: words[1] == "1",
                pty: words[2] == "1",
            }));
            stream = Some(Stream::new(handler));
            continue;
        }
        let stream = stream.as_mut().expect("a script starts with new");
        let result = match name {
            "feed" => {
                stream.feed(&unhex(words[0]));
                "fed"
            }
            "limits" => {
                stream.handler.terminal.dnd_limits = limits(words[0], words[1]);
                continue;
            }
            _ => {
                let last_id = log.lock().unwrap().last_id;
                let result = match parse(name, words, last_id) {
                    Input::Drop(input) => stream.handler.drop_input(input),
                    Input::Drag(input) => stream.handler.drag_input(input),
                };
                match result {
                    Ok(()) => "ok",
                    Err(InputError::Inactive) => "inactive",
                    Err(InputError::Rejected) => "rejected",
                }
            }
        };
        log.lock().unwrap().line(result);
    }
    let log = log.lock().unwrap();
    log.text.clone()
}

// --- comparing ---

fn hash(scripts: &[(String, String)], logs: &[String]) -> String {
    let hash = scripts
        .iter()
        .zip(logs)
        .fold(FNV_START, |hash, ((_, script), log)| {
            fnv(fnv(fnv(hash, script.as_bytes()), &[0xff]), log.as_bytes())
        });
    format!("{hash:016x}")
}

/// What 1.1.0 did with each script, if there is a program to ask.
fn run_reference(scripts: &[(String, String)]) -> Option<Vec<String>> {
    let mut child = Command::new(std::env::var_os("DND_REFERENCE")?)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .expect("DND_REFERENCE is the path that scripts/build-dnd-reference.sh prints");
    let mut stdin = child.stdin.take().unwrap();
    let input: String = scripts.iter().map(|(_, script)| script.as_str()).collect();
    // It reads everything before it writes.
    stdin.write_all(input.as_bytes()).unwrap();
    drop(stdin);
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "the reference program failed");
    let output = String::from_utf8(output.stdout).unwrap();
    let logs: Vec<String> = output.split("case\n").skip(1).map(str::to_string).collect();
    assert_eq!(logs.len(), scripts.len());
    Some(logs)
}

/// Hex as text, which is easier to read.
fn readable(line: &str) -> String {
    let words = line.split(' ').enumerate().map(|(i, word)| {
        let bytes = word.len() % 2 == 0 && word.bytes().all(|b| b.is_ascii_hexdigit());
        // Short ones can be numbers.
        if i == 0 || !bytes || word.len() < 4 {
            return word.to_string();
        }
        let text = unhex(word).escape_ascii().to_string();
        match text.get(..300) {
            Some(start) => format!("\"{start}…\" ({} bytes)", word.len() / 2),
            None => format!("\"{text}\""),
        }
    });
    words.collect::<Vec<_>>().join(" ")
}

fn explain(name: &str, script: &str, theirs: &str, ours: &str) -> String {
    let same = theirs
        .lines()
        .zip(ours.lines())
        .take_while(|(theirs, ours)| theirs == ours)
        .count();
    // Each command but `new` and `limits` ends with one of these.
    let results = ["fed", "ok", "inactive", "rejected"];
    let done = theirs
        .lines()
        .take(same)
        .filter(|line| results.contains(line))
        .count();
    let mut commands = script
        .lines()
        .filter(|line| !line.starts_with("new") && !line.starts_with("limits"));
    let mut out = format!("{name}\n");
    let from = done.saturating_sub(5);
    for line in commands.by_ref().skip(from).take(done + 1 - from) {
        writeln!(out, "  {}", readable(line)).unwrap();
    }
    for (engine, log) in [("reference", theirs), ("rust", ours)] {
        writeln!(out, "  {engine}:").unwrap();
        for line in log.lines().skip(same).take(3) {
            writeln!(out, "    {}", readable(line)).unwrap();
        }
    }
    out
}

/// The scripts, in the groups that are recorded together.
fn groups() -> Vec<(String, Vec<(String, String)>)> {
    let mut groups: Vec<(String, Vec<_>)> = Vec::new();
    for (name, script) in written() {
        let group = name.split(':').next().unwrap();
        if groups.last().is_none_or(|(last, _)| last != group) {
            groups.push((group.to_string(), Vec::new()));
        }
        groups.last_mut().unwrap().1.push((name, script));
    }
    for start in (0..GENERATED).step_by(BATCH) {
        let scripts = (start..start + BATCH)
            .map(|i| (format!("generated {i}"), generated(i)))
            .collect();
        groups.push((format!("generated-{start}"), scripts));
    }
    groups
}

#[test]
fn drag_and_drop() {
    let groups = groups();
    let ours = in_parallel(groups.len(), |i| {
        let scripts = &groups[i].1;
        scripts.iter().map(|(_, s)| run_rust(s)).collect::<Vec<_>>()
    });

    let all: Vec<_> = groups.iter().flat_map(|(_, s)| s.clone()).collect();
    if let Some(theirs) = run_reference(&all) {
        if std::env::var_os("DND_RECORD").is_some() {
            let mut out = String::from(
                "# What libghostty-vt 1.1.0 did with the scripts in tests/dnd.rs. Never edit this.\n\
                 # scripts\tcommands\thash of the scripts and logs\n",
            );
            let mut rest = &theirs[..];
            for (name, scripts) in &groups {
                let (logs, after) = rest.split_at(scripts.len());
                rest = after;
                let commands: usize = scripts.iter().map(|(_, s)| s.lines().count()).sum();
                writeln!(out, "{name}\t{commands}\t{}", hash(scripts, logs)).unwrap();
            }
            std::fs::write(RECORDED, out).unwrap();
        }
        let differ: Vec<String> = all
            .iter()
            .zip(theirs.iter().zip(ours.iter().flatten()))
            .filter(|(_, (theirs, ours))| theirs != ours)
            .map(|((name, script), (theirs, ours))| explain(name, script, theirs, ours))
            .collect();
        let mut kinds = std::collections::BTreeMap::<&str, usize>::new();
        for line in theirs.iter().flat_map(|log| log.lines()) {
            *kinds.entry(line.split(' ').next().unwrap()).or_default() += 1;
        }
        eprintln!("{} scripts, {kinds:?}", all.len());
        assert!(
            differ.is_empty(),
            "{} of {} scripts differ:\n{}",
            differ.len(),
            all.len(),
            differ.iter().take(8).cloned().collect::<String>()
        );
    }

    let recorded = std::fs::read_to_string(RECORDED).expect("baseline/dnd.tsv");
    let recorded: Vec<(&str, &str)> = recorded
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let mut fields = line.split('\t');
            (fields.next().unwrap(), fields.nth(1).unwrap())
        })
        .collect();
    let found: Vec<(&str, String)> = groups
        .iter()
        .zip(&ours)
        .map(|((name, scripts), logs)| (name.as_str(), hash(scripts, logs)))
        .collect();
    let differ: Vec<&str> = found
        .iter()
        .filter(|(name, hash)| !recorded.contains(&(*name, hash.as_str())))
        .map(|(name, _)| *name)
        .collect();
    assert!(
        differ.is_empty() && recorded.len() == found.len(),
        "not what 1.1.0 did, or the scripts changed: {differ:?}. See the top of tests/dnd.rs"
    );
}

// --- scripts ---

struct Script(String);

const BIG: usize = 64 << 20;

impl Script {
    fn new(drop: bool, drag: bool, pty: bool, present: usize, buffered: usize) -> Self {
        let on = u8::from;
        Self(format!(
            "new {} {} {} {present} {buffered}\n",
            on(drop),
            on(drag),
            on(pty)
        ))
    }

    fn both() -> Self {
        Self::new(true, true, true, BIG, BIG)
    }

    fn line(&mut self, line: impl AsRef<str>) -> &mut Self {
        self.0.push_str(line.as_ref());
        self.0.push('\n');
        self
    }

    fn feed(&mut self, bytes: impl AsRef<[u8]>) -> &mut Self {
        self.line(format!("feed {}", hex(bytes.as_ref())))
    }

    fn osc(&mut self, command: impl AsRef<str>) -> &mut Self {
        self.feed(format!("\x1b]72;{}\x1b\\", command.as_ref()))
    }

    fn all<'a>(&mut self, commands: impl IntoIterator<Item = &'a str>) -> &mut Self {
        for command in commands {
            self.osc(command);
        }
        self
    }

    fn lines<'a>(&mut self, lines: impl IntoIterator<Item = &'a str>) -> &mut Self {
        for line in lines {
            self.line(line);
        }
        self
    }

    fn drop(&mut self, mimes: &[&str]) -> &mut Self {
        let mimes: Vec<_> = mimes.iter().map(|m| m.as_bytes().to_vec()).collect();
        self.line(format!("drop 2 1 20 18 3{}", list(&mimes)))
    }
}

const DROP_KINDS: [&str; 4] = ["t=a", "t=A", "t=m:o=1", "t=r:x=1"];
const DRAG_KINDS: [&str; 6] = ["t=o:x=1", "t=o:o=1;a", "t=p;QQ==", "t=P:x=-1", "t=e", "t=E"];

/// Scripts for limits and orders of events that generated ones seldom or never reach.
fn written() -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    let mut add = |name: String, script: &mut Script| {
        out.push((name, std::mem::take(&mut script.0)));
    };

    for callbacks in 0..8 {
        let has = |bit| callbacks & bit != 0;
        let mut s = Script::new(has(1), has(2), has(4), BIG, BIG);
        s.osc("t=q").feed("\x1b]72;t=q:i=7\x07");
        s.all(DROP_KINDS).all(DRAG_KINDS);
        s.lines(["move 1 2 3 4 1 6162", "gesture 1 2 3 4", "started 0"]);
        add(format!("callbacks-{callbacks}"), &mut s);
    }

    let mut s = Script::both();
    for metadata in [
        "",
        "t=z",
        "z=1",
        "x10",
        "t",
        "t=",
        "x=",
        "x=-",
        "x=+1",
        "x=1z",
        "t=a: x=1",
        "t = a",
        "t=r:x=",
        "x=1:t=",
        "x=00000000001",
        "x=0000000001",
        "x=4294967295",
        "x=4294967296",
        "x=-4294967295",
        "x=-4294967296",
        "x=2147483648",
        "x=-2147483648",
        "x=-2147483649",
        "x=99999999999",
        "i=4294967295",
        "i=4294967296",
        "i=-1",
        "o=-1",
        "m=-1",
        "m=2",
        "m=00",
        "t=m::",
        "t=m:",
        ":t=m",
        "t=aa",
        "t=M",
        "t=R",
        "t=k",
        "t=q",
        "X=-1",
        "Y=-0",
        "y=-1",
        "x=--1",
        "x=1=2",
        "t=a:t=r",
        "x=1:x=2",
        "T=a",
        "x=1;",
        "\u{e9}=1",
        "x=\u{661}",
    ] {
        // What was understood shows in the error for a request, and in `gesture`'s ID.
        s.osc(format!("t=r:x=5:{metadata}"));
        s.osc(format!("{metadata}:t=r:y=7"));
        s.osc(format!("t=o:x=1:{metadata}")).line("gesture 0 0 0 0");
        s.osc(format!("t=a:{metadata};text/plain"));
        s.line("move 0 0 0 0 0").line("leave");
    }
    for n in [0, 1, -1, i32::MAX, i32::MIN] {
        s.line(format!("move 4294967295 0 {n} {n} 3"));
        s.line(format!("gesture 0 4294967295 {n} {n}"));
    }
    add("metadata".into(), &mut s);

    // Requests: the limit, stale IDs, and every way to answer.
    for accepted in ["", "t=m:o=2", "t=m:o=1:m=1;te"] {
        let mut s = Script::both();
        s.osc("t=a:i=4;a b").drop(&["a", "b"]);
        if !accepted.is_empty() {
            // A reset ends the packet, but not the half-sent acceptance.
            s.osc(accepted).feed("\x1bc");
        }
        for i in 0..140 {
            s.feed(format!("\x1b]72;t=r:x={}\x07", 1 + i % 3));
            if i == 100 {
                s.lines(["serve 0 6869", "end 0"]);
            }
        }
        s.lines([
            "serve 0 6869",
            "end 0",
            "fail 0 1",
            "end 1",
            "end 4294967295",
        ]);
        add(format!("requests-{}", accepted.len()), &mut s);
    }
    let mut s = Script::both();
    s.osc("t=a:i=9").drop(&["a", "", "c d"]);
    for reason in 0..5 {
        for metadata in [
            "x=1",
            "x=2",
            "x=3",
            "x=4",
            "x=-1",
            "x=1:y=1",
            "x=1:Y=1:y=2",
            "y=3",
            "o=2:x=1",
        ] {
            s.osc(format!("t=r:{metadata}:i=3"));
        }
        for _ in 0..4 {
            s.lines(["serve 0 -", "serve 1 61", "serve 0 6162"]);
            s.line(format!("fail 1 {reason}"))
                .line(format!("fail 0 {reason}"));
        }
    }
    s.osc("t=r:x=1").osc("t=r:o=7").line("end 0").osc("t=r");
    add("answers".into(), &mut s);

    let mut s = Script::both();
    s.osc("t=a").drop(&["a"]).osc("t=r:x=1");
    for len in [1, 2, 3, 3071, 3072, 3073, 6144, 6145, 20_000] {
        let bytes: Vec<u8> = (0..len).map(|i| (i * 7 + i / 251) as u8).collect();
        s.line(format!("serve 0 {}", hex(&bytes)));
        let name = "m".repeat(len.min(9000));
        s.osc("t=a:i=77").drop(&[&name]).osc("t=r:x=1");
    }
    add("pieces".into(), &mut s);

    // A list of types may be a megabyte.
    for (kind, start) in [("a", "t=a"), ("m", "t=m:o=1"), ("o", "t=o:o=1")] {
        for extra in [0, 1] {
            let mut s = Script::both();
            s.osc("t=o:x=1").osc("t=a").line("move 0 0 0 0 1 61");
            let piece = "a".repeat(65_536);
            s.osc(format!("{start}:m=1;"));
            for i in 0..16 {
                let end = if i == 15 { extra } else { 0 };
                s.osc(format!("m=1;{}", &piece[end..]));
            }
            s.osc(format!("m=1;{}", "b".repeat(2 * extra)));
            s.osc("m=0;c").osc(format!("{start};d")).osc("t=P:x=-1");
            add(format!("types-{kind}-{extra}"), &mut s);
        }
    }

    for (name, commands) in [
        ("format", "t=p:x=-1:y=1;AQID"),
        ("size", "t=p:x=-1:y=32;AQID"),
        ("size-x", "t=p:x=-1:y=100:X=0:Y=1;AQID"),
        ("size-y", "t=p:x=-1:y=100:X=1:Y=-1;AQID"),
        ("text-size", "t=p:x=-1:X=-4:Y=-5;AQID"),
        ("base64", "t=p:x=-1;!!!!"),
        ("partial", "t=p:x=-1;A"),
        ("rgb", "t=p:x=-1:y=24:X=1:Y=1;AA=="),
        ("rgba", "t=p:x=-1:y=32:X=1:Y=1;AAAA"),
        ("huge", "t=p:x=-1:y=32:X=2147483647:Y=2147483647;AA=="),
        ("item", "t=p:x=1;AA=="),
        ("item-base64", "t=p;!!!!"),
        ("item-partial", "t=p;aGVsb"),
        ("item-padding", "t=p;aGVsbA=="),
        ("item-after-padding", "t=p;aGVsbA==aGVsbA=="),
        ("item-unpadded", "t=p;aGVsbA"),
        ("item-stray-bits", "t=p;aGVsbB"),
        ("item-spaces", "t=p;aGVs bA=="),
        ("item-empty", "t=p;"),
    ] {
        let mut s = Script::both();
        s.all(["t=o:x=1", "t=o:o=3:i=5;text"]).osc(commands);
        s.all(["t=p;QQ==", "t=P:x=-1"]).line("started 0");
        s.all(["t=e;QUI", "t=e;D", "t=e"]);
        add(format!("offer-{name}"), &mut s);
    }

    let mut s = Script::both();
    s.osc("t=o:x=1");
    for i in [1, 14, 15, 16, 17, i32::MAX] {
        s.osc("t=o:o=1;a").osc(format!("t=p:x=-{i};QUJD"));
        for shown in [0, 1, 15, 16] {
            s.osc(format!("t=P:x={shown}"));
        }
        s.osc("t=P:x=-1")
            .line("started 0")
            .osc("t=P:x=2")
            .osc("t=P");
        s.osc("t=E:y=-1");
    }
    s.osc("t=o:o=1;a")
        .osc("t=p:x=-2147483648;QUJD")
        .osc("t=P:x=-1");
    add("image-numbers".into(), &mut s);

    for limit in 0..=9 {
        let mut s = Script::new(true, true, true, limit, limit);
        for commands in [
            &["t=p;QUJD"][..],
            &["t=p;QUJD", "t=p;QUJD"],
            &["t=p:x=-1;QUJD"],
            &["t=p:x=-1;QUJD", "t=p:x=-2;QUJD"],
            &["t=p;QUJD", "t=p:x=-2;QUJD"],
        ] {
            s.osc("t=o:x=1")
                .osc("t=o:o=1;a b")
                .all(commands.iter().copied());
            s.osc("t=P:x=-1").line("started 0");
            s.all([
                "t=e;Q",
                "t=e:y=1;QU",
                "t=e;UJDRA",
                "t=e:y=1;JDREVG",
                "t=e;RUZHSElK",
            ]);
            s.all(["t=e;", "t=e:y=1", "t=E:y=-1"]);
        }
        // The limit can change while an offer is made.
        s.line("limits 1000 1000").osc("t=o:o=1;a");
        s.osc("t=p:x=-1:y=24:X=1:Y=1;AQID")
            .osc("t=p:x=-2:y=24:X=2:Y=1;AQIDBAUG");
        s.line(format!("limits {limit} {limit}")).osc("t=P:x=-1");
        add(format!("limit-{limit}"), &mut s);
    }

    // Every input and command in every phase of a drag.
    let phases: [&[&str]; 6] = [
        &[],
        &["feed t=o:x=1"],
        &["feed t=o:x=1", "feed t=o:o=2:i=6;a b", "feed t=p;QUJD"],
        &["feed t=o:x=1", "feed t=o:o=2:i=6;a b", "feed t=P:x=-1"],
        &[
            "feed t=o:x=1",
            "feed t=o:o=2:i=6;a b",
            "feed t=P:x=-1",
            "started 0",
        ],
        &[
            "feed t=o:x=1",
            "feed t=o:o=2:i=6;a b",
            "feed t=P:x=-1",
            "started 0",
            "dropped",
        ],
    ];
    let inputs = [
        "gesture 1 2 3 4",
        "started 0",
        "started 1",
        "started 2",
        "accepted -",
        "accepted 1",
        "accepted 9",
        "operation 0",
        "operation 1",
        "operation 2",
        "dropped",
        "finished 0",
        "finished 1",
        "request 0",
        "request 1",
        "request 2",
        "leave",
        "drop 0 0 0 0 1 61",
        "feed t=o:x=1",
        "feed t=o:x=2",
        "feed t=o:x=3",
        "feed t=o:x=-1",
        "feed t=o;c",
        "feed t=o:o=1:i=8;c",
        "feed t=o:o=4;c",
        "feed t=p;QQ==",
        "feed t=p:x=-1;QQ==",
        "feed t=P:x=1",
        "feed t=P:x=-1",
        "feed t=P:x=-2",
        "feed t=e;QUI",
        "feed t=e:y=1:m=1;QUJD",
        "feed t=e:y=1",
        "feed t=e:y=2",
        "feed t=e:y=-1",
        "feed t=e;!",
        "feed t=E;EIO",
        "feed t=E:y=1",
        "feed t=E:y=-1",
        "feed t=E:y=-2",
        "feed t=E:y=2",
        "feed t=a",
        "feed t=A",
        "feed t=q",
        "reset",
    ];
    for (phase, before) in phases.iter().enumerate() {
        let mut s = Script(String::new());
        let step = |s: &mut Script, line: &str| match line.strip_prefix("feed ") {
            Some(command) => _ = s.osc(command),
            None if line == "reset" => _ = s.feed("\x1bc"),
            None => _ = s.line(line),
        };
        for input in inputs {
            // Another terminal each time, in the same log.
            s.line("new-terminal");
            for line in before.iter().chain([&input]) {
                step(&mut s, line);
            }
            for line in [
                "request 0",
                "feed t=e;QUJDRA",
                "feed t=e",
                "gesture 0 0 0 0",
                "feed t=P:x=-1",
            ] {
                step(&mut s, line);
            }
        }
        for (i, script) in s.0.split("new-terminal\n").skip(1).enumerate() {
            add(
                format!("phase-{phase}:{}", inputs[i].replace(' ', "-")),
                Script::both().line(script.trim_end()),
            );
        }
    }
    out
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 33) as usize % n
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.below(n) == 0
    }

    fn pick<'a>(&mut self, from: &[&'a str]) -> &'a str {
        from[self.below(from.len())]
    }

    fn bytes(&mut self, max: usize) -> Vec<u8> {
        (0..self.below(max + 1))
            .map(|_| self.below(256) as u8)
            .collect()
    }
}

const TYPES: [&str; 7] = [
    "text/plain",
    "text/uri-list",
    "text/html",
    "a",
    "b\u{e9}",
    "image/png",
    "x/y",
];

/// Send a command, sometimes split or in other ways than usual.
fn send(rng: &mut Rng, s: &mut Script, metadata: &str, payload: &[u8]) {
    let end: &[u8] = if rng.one_in(4) { b"\x07" } else { b"\x1b\\" };
    let packet = |metadata: &str, payload: &[u8]| {
        let mut packet = format!("\x1b]72;{metadata}").into_bytes();
        if !payload.is_empty() {
            packet.push(b';');
            packet.extend_from_slice(payload);
        }
        packet.extend_from_slice(end);
        packet
    };
    if payload.is_empty() || !rng.one_in(3) {
        s.feed(packet(metadata, payload));
        return;
    }
    let mut at = rng.below(payload.len());
    s.feed(packet(&format!("{metadata}:m=1"), &payload[..at]));
    while at < payload.len() {
        if rng.one_in(25) {
            // Something else in between.
            let other = rng.pick(&[
                "\x1bc",
                "\x1b]72;t=q\x07",
                "\x1b]72;t=z\x07",
                "x",
                "\x1b]72;t=A\x07",
            ]);
            s.feed(other);
        }
        let to = at + 1 + rng.below(payload.len() - at);
        let more = u8::from(to < payload.len());
        // Later packets need only `m`; the rest is ignored.
        let extra = rng.pick(&["", "", "", ":i=99", ":t=r:x=1", ":o=2:x=3"]);
        s.feed(packet(&format!("m={more}{extra}"), &payload[at..to]));
        at = to;
    }
}

fn types(rng: &mut Rng) -> Vec<u8> {
    let mut out = Vec::new();
    for _ in 0..rng.below(4) {
        out.extend_from_slice(rng.pick(&TYPES).as_bytes());
        out.extend_from_slice(rng.pick(&[" ", " ", " ", "  "]).as_bytes());
    }
    if rng.one_in(30) {
        out.push(0xff);
    }
    out
}

fn encoded(rng: &mut Rng, max: usize) -> Vec<u8> {
    let max = if rng.one_in(60) { 5000 } else { max };
    let mut text = STANDARD.encode(rng.bytes(max)).into_bytes();
    match rng.below(60) {
        0..=15 => text.retain(|b| *b != b'='),
        16 => _ = text.pop(),
        17 => text.push(b'!'),
        _ => {}
    }
    text
}

fn id(rng: &mut Rng) -> String {
    if rng.one_in(3) {
        format!(":i={}", rng.below(4))
    } else {
        String::new()
    }
}

fn stale(rng: &mut Rng) -> usize {
    if rng.one_in(12) { 1 } else { 0 }
}

fn pointer(rng: &mut Rng) -> String {
    let (x, y) = (rng.below(80), rng.below(24));
    format!("{x} {y} {} {}", x as i32 * 9 - 4, y as i32 * 18 - 9)
}

/// One step of dropping something on the program. Steps in order make a whole drop.
fn drop_step(rng: &mut Rng, s: &mut Script, step: usize) {
    match step {
        0 => {
            let (metadata, payload) = (format!("t=a{}", id(rng)), types(rng));
            send(rng, s, &metadata, &payload);
        }
        1 | 3 | 4 => {
            let name = if step == 4 { "drop" } else { "move" };
            let mimes: Vec<_> = (0..rng.below(4)).map(|_| rng.pick(&TYPES).into()).collect();
            let (at, operations) = (pointer(rng), rng.below(4));
            s.line(format!("{name} {at} {operations}{}", list(&mimes)));
        }
        2 => {
            let (metadata, payload) = (format!("t=m:o={}", rng.below(4)), types(rng));
            send(rng, s, &metadata, &payload);
        }
        5 | 6 => {
            for _ in 0..=rng.below(3) {
                let wrong = rng.pick(&["", "", "", "", "", ":y=1", ":Y=2", ":o=1"]);
                let metadata = format!("t=r:x={}{wrong}", rng.below(5));
                send(rng, s, &metadata, b"");
            }
        }
        7..=10 => {
            let old = stale(rng);
            let line = match rng.below(6) {
                0 => format!("fail {old} {}", rng.below(5)),
                1 | 2 => format!("end {old}"),
                _ => {
                    let max = if rng.one_in(30) { 7000 } else { 12 };
                    format!("serve {old} {}", hex(&rng.bytes(max)))
                }
            };
            s.line(line);
        }
        11 => _ = s.osc(format!("t=r:o={}", rng.below(4))),
        12 => _ = s.line("leave"),
        _ => _ = s.osc("t=A"),
    }
}
const DROP_STEPS: usize = 14;

/// One step of dragging something out of the program. Steps in order make a whole drag.
fn drag_step(rng: &mut Rng, s: &mut Script, step: usize) {
    match step {
        0 => _ = s.osc("t=o:x=1"),
        1 => {
            let at = pointer(rng);
            s.line(format!("gesture {at}"));
        }
        2 => {
            let metadata = format!("t=o:o={}{}", rng.below(5), id(rng));
            let mut payload = types(rng);
            if rng.below(8) > 0 {
                payload.extend_from_slice(b"text/plain q");
            }
            send(rng, s, &metadata, &payload);
        }
        3 | 4 => {
            let item = match rng.below(24) {
                0 => 6,
                1..=3 => rng.below(2),
                _ => step - 3,
            };
            let payload = encoded(rng, 12);
            send(rng, s, &format!("t=p:x={item}"), &payload);
        }
        5 | 6 => {
            let number = match rng.below(24) {
                0 => 15,
                1..=3 => 1 + rng.below(4),
                _ => step,
            };
            let format = [0, 24, 32, 100][rng.below(4)];
            let (w, h) = (1 + rng.below(3), 1 + rng.below(3));
            let size = w * h * if format == 24 { 3 } else { 4 };
            let size = if rng.one_in(12) { size + 1 } else { size };
            let payload =
                STANDARD.encode((0..size).map(|_| rng.below(256) as u8).collect::<Vec<_>>());
            let metadata = format!(
                "t=p:x=-{number}:y={format}:X={w}:Y={h}:o={}",
                rng.below(101)
            );
            send(rng, s, &metadata, payload.as_bytes());
        }
        7 | 11 => _ = s.osc(format!("t=P:x={}", rng.below(5))),
        8 => _ = s.osc("t=P:x=-1"),
        9 => {
            let result = if rng.one_in(8) { 1 + rng.below(2) } else { 0 };
            s.line(format!("started {result}"));
        }
        10 => {
            let line = match rng.below(3) {
                0 => "accepted -".into(),
                1 => format!("accepted {}", rng.below(4)),
                _ => format!("operation {}", rng.below(3)),
            };
            s.line(line);
        }
        12 => _ = s.line("dropped"),
        13 | 15 => _ = s.line(format!("request {}", rng.below(3))),
        14 | 16 => {
            let item = if rng.one_in(20) { 7 } else { rng.below(2) };
            match rng.below(8) {
                0 => _ = s.osc(format!("t=E:y={item};EIO")),
                1 | 2 => _ = s.osc(format!("t=e:y={item}")),
                _ => {
                    let payload = encoded(rng, 9);
                    // Data for one item continues without `m`.
                    let at = rng.below(payload.len() + 1);
                    for part in [&payload[..at], &payload[at..]] {
                        send(rng, s, &format!("t=e:y={item}"), part);
                    }
                    // Data after the padding is an error, so mostly end it.
                    if !rng.one_in(4) {
                        s.osc(format!("t=e:y={item}"));
                    }
                }
            }
        }
        17 => _ = s.line(format!("finished {}", rng.below(2))),
        18 => _ = s.osc("t=E:y=-1"),
        _ => _ = s.osc("t=o:x=2"),
    }
}
const DRAG_STEPS: usize = 20;

/// A drop and a drag, each mostly in order, with steps skipped, repeated and out of order.
fn generated(number: usize) -> String {
    let mut rng = Rng((number as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let limit = |rng: &mut Rng| if rng.one_in(8) { rng.below(60) } else { BIG };
    let (present, buffered) = (limit(&mut rng), limit(&mut rng));
    let missing = if rng.one_in(10) { rng.below(3) } else { 3 };
    let mut s = Script::new(missing != 0, missing != 1, missing != 2, present, buffered);
    let (mut drop, mut drag) = (0, 0);
    // Mostly one, now and then the other.
    let mostly_drop = rng.one_in(3);
    for _ in 0..30 + rng.below(30) {
        let dropping = mostly_drop != rng.one_in(6);
        let (next, steps, step): (_, _, fn(&mut Rng, &mut Script, usize)) = if dropping {
            (&mut drop, DROP_STEPS, drop_step)
        } else {
            (&mut drag, DRAG_STEPS, drag_step)
        };
        if rng.one_in(10) {
            let any = rng.below(steps);
            step(&mut rng, &mut s, any);
            continue;
        }
        step(&mut rng, &mut s, *next);
        if !rng.one_in(5) {
            *next = (*next + 1) % steps;
        }
    }
    s.0
}
