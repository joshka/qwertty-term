//! Port of the inline tests in `kitty_desktop_notification.zig`. Zig has one
//! test per value of each option; here each option is one table.

use super::*;
use crate::osc;

fn run(body: &str) -> Option<KittyDesktopNotification> {
    let mut p = osc::Parser::new();
    p.next_slice(body.as_bytes());
    match p.end(Some(0x1b)) {
        Some(Command::KittyDesktopNotification(n)) => Some(n),
        None => None,
        other => panic!("expected KittyDesktopNotification, got {other:?}"),
    }
}

/// Parse a notification with this metadata, and check that its payload
/// survives.
fn meta(metadata: &str) -> KittyDesktopNotification {
    let n = run(&format!("99;{metadata};foobar")).unwrap();
    assert_eq!(n.payload, "foobar");
    n
}

fn assert_defaults(n: &KittyDesktopNotification) {
    assert_eq!(n.metadata, b"");
    assert_eq!(n.action(), NotificationAction::default());
    assert!(!n.report_close());
    assert!(n.done());
    assert!(!n.encoded());
    assert_eq!(n.application(), None);
    assert_eq!(n.icon_id(), None);
    assert_eq!(n.id(), None);
    assert_eq!(n.icon_names().next(), None);
    assert_eq!(n.occasion(), NotificationOccasion::Always);
    assert_eq!(n.payload_type(), NotificationPayload::Title);
    assert_eq!(n.sound(), "system");
    assert_eq!(n.types().next(), None);
    assert_eq!(n.urgency(), NotificationUrgency::Normal);
    assert_eq!(n.expires_after(), -1);
}

// Zig: "OSC 99: empty metadata and payload".
#[test]
fn empty_metadata_and_payload() {
    let n = run("99;;").unwrap();
    assert_eq!(n.payload, "");
    assert_eq!(n.terminator, Terminator::St);
    assert_defaults(&n);
}

// Zig: "OSC 99: empty metadata with payload".
#[test]
fn empty_metadata_with_payload() {
    let n = run("99;;bobr").unwrap();
    assert_eq!(n.payload, "bobr");
    assert_defaults(&n);
}

// Zig: "OSC 99: payload size limits".
#[test]
fn payload_size_limits() {
    for (metadata, size, valid) in [
        ("", MAX_PLAIN_PAYLOAD_BYTES, true),
        ("", MAX_PLAIN_PAYLOAD_BYTES + 1, false),
        ("e=1", MAX_ENCODED_PAYLOAD_BYTES, true),
        ("e=1", MAX_ENCODED_PAYLOAD_BYTES + 1, false),
    ] {
        let mut p = osc::Parser::with_allocator();
        p.next_slice(format!("99;{metadata};").as_bytes());
        p.next_slice(&vec![b'a'; size]);
        assert_eq!(p.end(Some(0x1b)).is_some(), valid, "{metadata:?} {size}");
    }
}

// Not in Zig: the payload is required and must be printable UTF-8.
#[test]
fn invalid_payloads() {
    assert_eq!(run("99;i=1"), None);
    assert_eq!(run("99"), None);
    assert_eq!(run("99;;a\u{9b}b"), None);
}

// Zig: "OSC 99: unknown prefix does not hide dotted identifier".
#[test]
fn unknown_prefix_does_not_hide_dotted_identifier() {
    assert_eq!(
        meta("invalid=wrong:i=org.ghostty").id(),
        Some("org.ghostty")
    );
}

// Zig: "OSC 99: multiple types", "t 1" and "t 2".
#[test]
fn types() {
    let types = |m: &str| meta(m).types().map(str::to_string).collect::<Vec<_>>();
    assert_eq!(
        types("t=mail: t = chat : t = alert "),
        ["mail", "chat", "alert"]
    );
    assert_eq!(types("t=R2hvc3R0eQ=="), ["R2hvc3R0eQ=="]);
    assert_eq!(types("t=R2hvc3R0eQ==:t=R2hvc3R0eQ=="), ["R2hvc3R0eQ=="; 2]);
}

// Zig: "OSC 99: a 1" through "a 4".
#[test]
fn action() {
    for (value, report, focus) in [
        ("report,focus", true, true),
        ("report,-focus", true, false),
        ("-report,focus", false, true),
        ("-report,-focus", false, false),
        // Not in Zig: an unknown action discards the others.
        ("report,-focus,bobr", false, true),
    ] {
        assert_eq!(
            meta(&format!("a={value}")).action(),
            NotificationAction { focus, report },
            "{value:?}"
        );
    }
}

// Zig: "OSC 99: c 1" through "c 3", "d 1" through "d 3", and "e 1" through
// "e 3".
#[test]
fn booleans() {
    for (value, expected) in [("0", Some(false)), ("1", Some(true)), ("bobr", None)] {
        let n = |key: &str| meta(&format!("{key}={value}"));
        assert_eq!(n("c").report_close(), expected.unwrap_or(false));
        assert_eq!(n("d").done(), expected.unwrap_or(true));
        assert_eq!(n("e").encoded(), expected.unwrap_or(false));
    }
}

// Zig: "OSC 99: f 1" and "f 2".
#[test]
fn application() {
    for m in ["f=R2hvc3R0eQ==", "c=0:f= R2hvc3R0eQ== "] {
        assert_eq!(meta(m).application(), Some("R2hvc3R0eQ=="), "{m:?}");
    }
}

// Zig: "OSC 99: g 1" and "g 2".
#[test]
fn icon_id() {
    let id = "7f8a9129-a35d-4e9f-8043-ce2700e15e2c";
    assert_eq!(meta(&format!("c=0:g={id}")).icon_id(), Some(id));
    assert_eq!(meta("c=0:g=aaa*bbb").icon_id(), None);
}

// Zig: "OSC 99: single parameter i", "repeated parameter i", and "i 1"
// through "i 6".
#[test]
fn id() {
    for (m, expected) in [
        ("", None),
        ("i=bobr", Some("bobr")),
        ("i=", Some("")),
        ("i= :", Some("")),
        ("i= bobr ", Some("bobr")),
        ("i= bobr : i=kurwa ", Some("bobr")),
        ("i=bobr:i=foobar", Some("bobr")),
    ] {
        assert_eq!(meta(m).id(), expected, "{m:?}");
    }
}

// Zig: "OSC 99: n 1" and "n 2".
#[test]
fn icon_names() {
    let names = |m: &str| meta(m).icon_names().map(str::to_string).collect::<Vec<_>>();
    assert_eq!(names("n=R2hvc3R0eQ=="), ["R2hvc3R0eQ=="]);
    assert_eq!(names("n=R2hvc3R0eQ==:n=R2hvc3R0eQ=="), ["R2hvc3R0eQ=="; 2]);
}

// Zig: "OSC 99: o 1" through "o 5".
#[test]
fn occasion() {
    for (value, expected) in [
        (" ", NotificationOccasion::Always),
        ("always", NotificationOccasion::Always),
        ("unfocused", NotificationOccasion::Unfocused),
        ("invisible", NotificationOccasion::Invisible),
        ("bobr", NotificationOccasion::Always),
    ] {
        assert_eq!(meta(&format!("o={value}")).occasion(), expected);
    }
}

// Zig: "OSC 99: p 1" through "p 9".
#[test]
fn payload_type() {
    for (value, expected) in [
        ("alive", NotificationPayload::Alive),
        ("body", NotificationPayload::Body),
        ("buttons", NotificationPayload::Buttons),
        ("close", NotificationPayload::Close),
        ("icon", NotificationPayload::Icon),
        ("?", NotificationPayload::Query),
        ("title", NotificationPayload::Title),
        ("query", NotificationPayload::Unknown),
        ("bobr", NotificationPayload::Unknown),
    ] {
        assert_eq!(meta(&format!("p={value}")).payload_type(), expected);
    }
}

// Zig: "OSC 99: s 1".
#[test]
fn sound() {
    assert_eq!(meta("s=R2hvc3R0eQ==").sound(), "R2hvc3R0eQ==");
}

// Zig: "OSC 99: u 1" through "u 4".
#[test]
fn urgency() {
    for (value, expected) in [
        ("0", NotificationUrgency::Low),
        ("1", NotificationUrgency::Normal),
        ("2", NotificationUrgency::High),
        ("bobr", NotificationUrgency::Normal),
    ] {
        assert_eq!(meta(&format!("u={value}")).urgency(), expected);
    }
}

// Zig: "OSC 99: w 1" through "w 5".
#[test]
fn expires_after() {
    for (value, expected) in [
        ("0", 0),
        ("-1", -1),
        ("-42", -1),
        ("4294967296", -1),
        ("4_2", -1),
        ("5000", 5000),
    ] {
        assert_eq!(meta(&format!("w={value}")).expires_after(), expected);
    }
}

// Not in Zig.
#[test]
fn metadata_keeps_its_bytes() {
    let mut p = osc::Parser::with_allocator();
    p.next_slice(b"99;i=ok:x=\xff;hi");
    let Some(Command::KittyDesktopNotification(n)) = p.end(Some(0x1b)) else {
        panic!("expected a notification");
    };
    assert_eq!(n.metadata, b"i=ok:x=\xff");
    assert_eq!((n.id(), n.payload.as_str()), (Some("ok"), "hi"));
}
