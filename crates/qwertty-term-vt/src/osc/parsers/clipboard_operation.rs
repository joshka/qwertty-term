//! OSC 52: get/set clipboard contents. Port of
//! `osc/parsers/clipboard_operation.zig`.

use crate::osc::{ClipboardData, Command, Terminator};

/// Parse OSC 52. Port of `clipboard_operation.zig` `parse`.
///
/// Any byte can name a clipboard, also one that isn't UTF-8.
pub fn parse(rest: &[u8], terminator: Terminator) -> Option<Command> {
    let (kind, data) = match rest.strip_prefix(b";")? {
        [b';', data @ ..] => (b'c', data),
        [kind, b';', data @ ..] => (*kind, data),
        _ => return None,
    };
    Some(Command::ClipboardContents {
        kind,
        data: ClipboardData(String::from_utf8_lossy(data).into_owned()),
        terminator,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::osc;

    fn run(body: &str) -> Option<Command> {
        let mut p = osc::Parser::with_allocator();
        for c in body.bytes() {
            p.next(c);
        }
        p.end(None)
    }

    // Zig: clipboard_operation.zig "OSC 52: get/set clipboard".
    #[test]
    fn osc_52_get_set_clipboard() {
        assert_eq!(
            run("52;s;?"),
            Some(Command::ClipboardContents {
                kind: b's',
                data: ClipboardData("?".to_string()),
                terminator: Terminator::St,
            })
        );
    }

    #[test]
    fn name_that_is_not_utf8() {
        let mut p = osc::Parser::with_allocator();
        p.next_slice(b"52;\xff;?");
        assert_eq!(
            p.end(None),
            Some(Command::ClipboardContents {
                kind: 0xff,
                data: ClipboardData("?".to_string()),
                terminator: Terminator::St,
            })
        );
    }

    // Zig: clipboard_operation.zig "OSC 52: get/set clipboard (optional parameter)".
    #[test]
    fn osc_52_get_set_clipboard_optional_parameter() {
        assert_eq!(
            run("52;;?"),
            Some(Command::ClipboardContents {
                kind: b'c',
                data: ClipboardData("?".to_string()),
                terminator: Terminator::St,
            })
        );
    }

    // Zig: clipboard_operation.zig "OSC 52: get/set clipboard with allocator".
    #[test]
    fn osc_52_get_set_clipboard_with_allocator() {
        assert_eq!(
            run("52;s;?"),
            Some(Command::ClipboardContents {
                kind: b's',
                data: ClipboardData("?".to_string()),
                terminator: Terminator::St,
            })
        );
    }

    // Zig: clipboard_operation.zig "OSC 52: clear clipboard".
    #[test]
    fn osc_52_clear_clipboard() {
        assert_eq!(
            run("52;;"),
            Some(Command::ClipboardContents {
                kind: b'c',
                data: ClipboardData(String::new()),
                terminator: Terminator::St,
            })
        );
    }

    // Zig: clipboard_operation.zig "OSC 52: get clipboard with BEL terminator".
    // Without an allocator, the capture falls back to the fixed size.
    #[test]
    fn osc_52_get_clipboard_with_bel_terminator() {
        let mut p = osc::Parser::new();
        for c in "52;c;?".bytes() {
            p.next(c);
        }
        assert_eq!(
            p.end(Some(0x07)),
            Some(Command::ClipboardContents {
                kind: b'c',
                data: ClipboardData("?".to_string()),
                terminator: Terminator::Bel,
            })
        );
    }
}
