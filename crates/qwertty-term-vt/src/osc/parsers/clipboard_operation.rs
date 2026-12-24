//! OSC 52: get/set clipboard contents. Port of
//! `osc/parsers/clipboard_operation.zig`.

use crate::osc::{Command, Terminator};

/// Parse OSC 52. Port of `clipboard_operation.zig` `parse`.
pub fn parse(rest: &str, terminator: Terminator) -> Option<Command> {
    let data = rest.strip_prefix(';')?;
    if data.is_empty() {
        return None;
    }
    if let Some(payload) = data.strip_prefix(';') {
        return Some(Command::ClipboardContents {
            kind: b'c',
            data: payload.to_string(),
            terminator,
        });
    }
    if data.len() < 2 {
        return None;
    }
    let kind = data.as_bytes()[0];
    if data.as_bytes()[1] != b';' {
        return None;
    }
    Some(Command::ClipboardContents {
        kind,
        data: data[2..].to_string(),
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
                data: "?".to_string(),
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
                data: "?".to_string(),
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
                data: "?".to_string(),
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
                data: String::new(),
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
                data: "?".to_string(),
                terminator: Terminator::Bel,
            })
        );
    }
}
