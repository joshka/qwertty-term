//! The random source is global, so this has its own test binary and one test.

use std::sync::atomic::{AtomicUsize, Ordering};

use qwertty_term_vt::clipboard::{Content, Location};
use qwertty_term_vt::paste::{PasteContents, PasteError, PasteRequest, PasteSource};
use qwertty_term_vt::random::{EntropyUnavailable, set_random_source};
use qwertty_term_vt::stream::{EffectKind, Effects, Stream, TerminalHandler};
use qwertty_term_vt::terminal::{Options, Terminal};

static CALLS: AtomicUsize = AtomicUsize::new(0);

struct Host;

impl Effects for Host {
    fn supports(&self, kind: EffectKind) -> bool {
        matches!(kind, EffectKind::WritePty | EffectKind::ClipboardRead)
    }

    fn write_pty(&mut self, ctx: &mut TerminalHandler, bytes: &[u8]) {
        ctx.output.extend_from_slice(bytes);
    }
}

// Zig: "randomSecure: override is preferred over the Io", "paste: mode 5522
// without entropy fails and records no grant".
#[test]
fn paste_events_use_the_random_source() {
    let mut handler = TerminalHandler::new(Terminal::new(Options::default()).unwrap());
    handler.set_effects(Box::new(Host));
    let mut s = Stream::new(handler);
    s.feed(b"\x1b[?5522h");
    let mut paste = |source| {
        let contents = [Content {
            mime: b"text/plain",
            data: b"secret",
        }];
        let result = s.handler.paste(PasteRequest {
            source,
            contents: PasteContents::Memory(&contents),
            allow_unsafe: false,
        });
        (result, String::from_utf8(s.handler.take_output()).unwrap())
    };
    let clipboard = PasteSource::Clipboard(Location::Standard);

    set_random_source(Some(|_| Err(EntropyUnavailable)));
    let nothing = (Err(PasteError::EntropyUnavailable), String::new());
    assert_eq!(paste(clipboard), nothing);
    // Pasting text needs no password.
    assert_eq!(paste(PasteSource::Text), (Ok(true), "secret".to_owned()));

    set_random_source(Some(|buffer| {
        CALLS.fetch_add(1, Ordering::Relaxed);
        assert!(buffer.iter().all(|&byte| byte == 0));
        buffer.fill(1);
        Ok(())
    }));
    // The base64 of 22 times "3", the second character of the alphabet.
    let (result, event) = paste(clipboard);
    assert_eq!(result, Ok(true));
    assert!(event.contains(":pw=MzMzMzMzMzMzMzMzMzMzMzMzMzMzMw==\x1b\\"));
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);

    set_random_source(None);
    let (result, event) = paste(clipboard);
    assert_eq!(result, Ok(true));
    assert!(!event.contains(":pw=MzMz"));
    assert_eq!(CALLS.load(Ordering::Relaxed), 1);
}
