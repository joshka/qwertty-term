//! Compares log messages with libghostty-vt: the level, scope and text of each, and which input
//! causes them.
#![cfg(feature = "reference")]

use std::ffi::{c_int, c_void};
use std::sync::Mutex;

use qwertty_term_vt::log::{Level, Log, LogSink};
use vt_diff::{Case, Engine, ReferenceTerminal, RustTerminal, ffi, generate, set_log, suites};

type Message = (c_int, String, String);

/// Messages that only the reference sends.
const EXPECTED: [&str; 2] = [
    // The library is built without tmux control mode.
    r"unknown DCS hook: .{ .intermediates = {  }, .params = { 1000 }, .final = 112 }",
    // Sent when drawing, which this engine does at other times.
    "virtual placement with invalid ",
];

static REFERENCE: Mutex<Vec<Message>> = Mutex::new(Vec::new());
static RUST: Mutex<Vec<Message>> = Mutex::new(Vec::new());

unsafe extern "C" fn on_reference(
    _: *mut c_void,
    level: c_int,
    scope: *const u8,
    scope_len: usize,
    message: *const u8,
    message_len: usize,
) {
    let text = |ptr: *const u8, len| match len {
        0 => String::new(),
        // SAFETY: the library passes strings that are valid for the call.
        _ => unsafe { std::slice::from_raw_parts(ptr, len) }
            .escape_ascii()
            .to_string(),
    };
    let message = (level, text(scope, scope_len), text(message, message_len));
    if !EXPECTED.iter().any(|text| message.2.starts_with(text)) {
        REFERENCE.lock().unwrap().push(message);
    }
}

struct Sink;

impl LogSink for Sink {
    fn log(&self, level: Level, scope: &str, message: &[u8]) {
        let level = match level {
            Level::Error => 0,
            Level::Warning => 1,
            _ => 2,
        };
        let message = message.escape_ascii().to_string();
        RUST.lock().unwrap().push((level, scope.into(), message));
    }
}

// One test, because some messages are sent only once in the life of a process.
#[test]
fn messages_match() {
    // SAFETY: the option takes a function of this type, which lives forever.
    let result =
        unsafe { ffi::ghostty_sys_set(ffi::GHOSTTY_SYS_OPT_LOG, on_reference as *const c_void) };
    assert_eq!(result, ffi::GHOSTTY_SUCCESS);

    let mut cases = once_cases();
    cases.extend(sequence_cases());
    cases.extend(string_cases());
    cases.extend(suites::corpus());
    cases.extend(suites::fuzz_corpus(true).unwrap_or_default());
    let mut generated = |name: &str, make: fn(u32) -> Case| {
        cases.extend((0..200).map(|i| (format!("{name} {i}"), make(i))));
    };
    generated("base", generate::base_case);
    generated("wide", generate::wide_case);
    generated("option", generate::option_case);
    generated("history", generate::history_case);
    generated("glyph", generate::glyph_case);
    generated("restore", generate::restore_case);

    // Making the restore cases runs the reference as well.
    REFERENCE.lock().unwrap().clear();

    // Each engine takes the cases in order, because of the messages that are sent only once.
    let (reference, rust) = std::thread::scope(|scope| {
        let reference = scope.spawn(|| collect::<ReferenceTerminal>(&cases, &REFERENCE));
        let rust = scope.spawn(|| {
            set_log(Log::new(Sink));
            collect::<RustTerminal>(&cases, &RUST)
        });
        (reference.join().unwrap(), rust.join().unwrap())
    });

    let mut different = Vec::new();
    for ((name, _), (reference, rust)) in cases.iter().zip(reference.iter().zip(&rust)) {
        if reference != rust {
            different.push(format!(
                "{name}\n  reference {reference:?}\n  rust {rust:?}"
            ));
        }
    }
    println!("{} messages", reference.iter().flatten().count());
    assert!(different.is_empty(), "{}", different.join("\n"));
}

fn cases(inputs: impl IntoIterator<Item = Vec<u8>>) -> Vec<(String, Case)> {
    let case = |bytes: Vec<u8>| (bytes.escape_ascii().to_string(), Case::feed(20, 5, bytes));
    inputs.into_iter().map(case).collect()
}

/// Each message that is sent once for a value. All of them share a table of 16 values.
fn once_cases() -> Vec<(String, Case)> {
    let inputs: [&[u8]; 13] = [
        // Decoded in a run, then one byte at a time.
        b"a\xc2\x85b",
        b"\xc2",
        b"\x01",
        b"\x1b[?2c",
        b"\x1b[?1034h\x1b[?1034l",
        b"\x1b[4444h",
        b"\x1b[?4m\x1b[?6m",
        b"\x1b[ m",
        b"\x1b[22;5t",
        b"\x1b[99t",
        b"\x1b]1;icon\x1b\\",
        b"\x1bz\x1bz",
        // The key of the mode above counts for this as well.
        b"\x1b[4444t",
    ];
    cases(inputs.map(<[u8]>::to_vec))
}

/// Every CSI and ESC final byte, with parameters and intermediates that few of them take.
fn sequence_cases() -> Vec<(String, Case)> {
    let csi = [
        "",
        "0",
        "1",
        "2",
        "3",
        "5",
        "6",
        "99",
        "300",
        "65535",
        "1;2",
        "4;1",
        "1;2;3",
        "1;2;3;4",
        "1;1;1;1;1;1;1",
        "1:2",
        "4;5:6",
    ];
    let intermediates = [
        "", "?", ">", "=", "<", "!", " ", "$", "'", "*", "#", "\"", "?$", "!!", "$$$$", "$$$$$",
    ];
    let mut inputs = Vec::new();
    for last in 0x40..0x7f {
        for middle in intermediates {
            let (private, middle) = match middle.as_bytes() {
                [first @ b'<'..=b'?', rest @ ..] => (vec![*first], rest),
                all => (vec![], all),
            };
            let parts = csi.map(|params| {
                let sequence = [b"\x1b[", &private[..], params.as_bytes(), middle, &[last]];
                sequence.concat()
            });
            inputs.push(parts.concat());
        }
    }
    for middle in ["", " ", "(", ")", "*", "+", "-", "#", "%", "((", "!!!!!"] {
        // `[`, `]` and others start a sequence, which the next ESC ends.
        let escapes = (0x30..0x7f).map(|last| [b"\x1b", middle.as_bytes(), &[last]].concat());
        inputs.push(escapes.collect::<Vec<_>>().concat());
    }
    inputs.push((0x80..=0x9f).collect());
    cases(inputs)
}

/// Invalid OSC, DCS and APC strings.
fn string_cases() -> Vec<(String, Case)> {
    let long = |n: usize| "x".repeat(n);
    let osc = [
        format!("0;{}", long(2000)),
        "0;\u{fffd}".into(),
        format!("7;file:///{}", long(5000)),
        "8;a=b:c=d:id=1;https://x".into(),
        "22;nonsense".into(),
        "52;c;!!!".into(),
        "52;c;YQ=".into(),
        "4;1;nonsense".into(),
        "21;=1;a=1;foreground=nonsense;background=\u{e9}".into(),
        format!("21{}", ";foreground=?".repeat(300)),
        "66;s=2".into(),
        "66;ab=1:s:s=9:s=0:w=8:n=99:v=3:h=3:q=1:=1;x".into(),
        "66;s=1;a\nb".into(),
        format!("66;s=1;{}", long(5000)),
        "99;i=1".into(),
        "99;i=1;a\tb".into(),
        format!("99;i=1;{}", long(3000)),
        format!("99;i=1:e=1;{}", long(5000)),
        "777;other;a;b".into(),
        "777;notify;a".into(),
        "777;x".into(),
        "3008;begin=x".into(),
        "3008;other=0123456789".into(),
        "3008;start=".into(),
        "3008;start=;type=shell".into(),
        format!("3008;start={}", long(70)),
        "3008;end=a\u{e9}".into(),
        "7501;state=other".into(),
        "7501;app=x".into(),
        "7501;id=a//b:state=idle".into(),
        format!("7501;id={}:state=idle", long(200)),
        "7501;state=idle:title=!".into(),
        "7501;state=idle:title=Bw==".into(),
        format!("7501;{}", long(5000)),
        "5522;type=write;".into(),
    ];
    let graphics = [
        "a=T,f=24,s=1,v=1;!!!!",
        "a=T,f=24,s=1,v=1;AAAA",
        "a=T,i=1,f=24,s=2,v=1;AAAA",
        "a=T,i=1,f=24,s=99999,v=1;AAAA",
        "a=T,i=1,I=2,f=24,s=1,v=1;AAAA",
        "a=q,f=24,s=1,v=1;AAAA",
        "a=q,i=1,f=24,s=1,v=1;AAA=",
        "a=T,i=1,f=100;AAAA",
        "a=T,i=1,q=2,t=f,f=100;L25vbmU=",
        "a=T,i=1,t=f,f=100;AAAA",
        "a=T,i=1,t=s,f=24,s=1,v=1;AAAA",
        "a=T,i=1,t=s,f=24,s=1,v=1;bm9uZQ==",
        "a=p,i=77",
        "a=p,i=1,P=5,Q=6",
        "a=d,d=p,x=0,y=1",
        "a=d,d=q,x=1,y=0,z=1",
        "a=d,d=x",
        "a=d,d=y",
        "a=d,d=f",
        "a=d,d=f,i=9",
        "a=d,d=f,I=9",
        "a=f,i=1,s=1,v=1;AAAA",
        "a=T,f=24,i=1,s=1,v=1;AAAA\x1b\\\x1b_Ga=f,i=1,f=24,s=1,v=1;AAA=",
        "a=T,f=24,i=1,s=1,v=1;AAAA\x1b\\\x1b_Ga=f,i=1,f=24,s=3,v=1;AAAAAAAAAAAA",
        "a=?",
        "a=zz",
        "i=12x",
        "i=-1",
        "i=99999999999",
        "z=99999999999",
        "i=",
        "a",
        "i",
    ];
    let mut inputs = Vec::new();
    for body in &osc {
        inputs.push(format!("\x1b]{body}\x1b\\").into_bytes());
    }
    inputs.push(b"\x1b]0;a\xffb\x07\x1b]2;a\xffb\x07\x1b]1;a\xffb\x07".to_vec());
    inputs.push(b"\x1b]66;\xff=1;x\x07\x1b]66;s=1;\xff\x07\x1b]21;\xff=1\x07".to_vec());
    for body in graphics {
        inputs.push(format!("\x1b_G{body}\x1b\\").into_bytes());
    }
    for body in ["", "q;x", "r;cp=zz;AAAA", "r;cp=e000;!!!!", "x"] {
        inputs.push(format!("\x1b_25a1;{body}\x1b\\").into_bytes());
    }
    for body in [
        "$qm", "$qzz", "$q12345", "+q544e", "+qzz", "z", "1;2|x", "!!z", "1$r",
    ] {
        inputs.push(format!("\x1bP{body}\x1b\\").into_bytes());
    }
    inputs.push(format!("\x1bP$q{}\x1b\\", long(300)).into_bytes());
    // A character that attaches to nothing, with and without grapheme clustering.
    let accent = "\u{301}\r\n \u{fe0f}\x1b[5G\u{301}";
    inputs.push(format!("{accent}\x1b[?2027h{accent}").into_bytes());
    cases(inputs)
}

/// The messages of each case.
fn collect<E: Engine>(cases: &[(String, Case)], sent: &Mutex<Vec<Message>>) -> Vec<Vec<Message>> {
    let replay = |(_, case): &(String, Case)| {
        E::replay(case);
        std::mem::take(&mut *sent.lock().unwrap())
    };
    cases.iter().map(replay).collect()
}
