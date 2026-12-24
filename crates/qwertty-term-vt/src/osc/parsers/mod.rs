//! Dispatch from a captured OSC body to the per-command parser modules.
//!
//! Port of `osc.zig`'s number states and the dispatch table in `Parser.end`,
//! as matches on the whole number (see `docs/analysis/osc.md` divergence #2
//! for why this is equivalent).

pub mod change_window_icon;
pub mod change_window_title;
pub mod clipboard_operation;
pub mod color;
pub mod hierarchical_context;
pub mod hyperlink;
pub mod iterm2;
pub mod kitty_clipboard_protocol;
pub mod kitty_color;
pub mod kitty_desktop_notification;
pub mod kitty_dnd_protocol;
pub mod kitty_text_sizing;
pub mod mouse_shape;
pub mod osc9;
pub mod program_status;
pub mod report_pwd;
pub mod rxvt_extension;
pub mod semantic_prompt;

use crate::osc::{Command, Terminator};

/// How a command's body is captured. Port of `osc.zig` `Capture.Mode` plus the
/// `ensureAllocator` check.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    /// At most [`MAX_BUF`](super::MAX_BUF) bytes.
    Fixed,
    /// At most [`Parser::max_allocating_bytes`](super::Parser), or `MAX_BUF`
    /// when the parser may not allocate.
    Allocating,
    /// At most `MAX_BUF` bytes, and invalid when the parser may not allocate.
    FixedNeedsAllocator,
}

/// The capture mode for an OSC number, or `None` if this parser doesn't
/// implement it. Port of the `;` arms of `osc.zig` `Parser.next`.
pub(super) fn mode(number: &[u8]) -> Option<Mode> {
    Some(match number {
        b"0" | b"1" | b"2" | b"7" | b"8" | b"9" | b"22" | b"133" | b"777" | b"1337" | b"3008" => {
            Mode::Fixed
        }
        b"52" | b"66" | b"72" | b"99" | b"5522" | b"7501" => Mode::Allocating,
        b"4" | b"5" | b"21" | b"104" | b"105" => Mode::FixedNeedsAllocator,
        [b'1', b'0'..=b'9'] | [b'1', b'1', b'0'..=b'9'] => Mode::FixedNeedsAllocator,
        _ => return None,
    })
}

/// Parse a captured command. `number` must have a [`mode`]. `rest` is what
/// follows it: empty if the sequence ended at the number, otherwise the `;`
/// and the body. `full` is true if the body fills the whole capture.
///
/// Port of the dispatch in `osc.zig` `Parser.end`.
pub(super) fn dispatch(
    number: &[u8],
    rest: &[u8],
    full: bool,
    terminator: Terminator,
) -> Option<Command> {
    // Bodies are raw bytes, and a stray byte that isn't UTF-8 must not discard
    // the whole command (issue #169). The markers the sub-parsers look for are
    // ASCII and survive the lossy conversion, so only opaque values change.
    //
    // Hyperlinks, working directories, notifications and semantic prompts
    // keep the bytes as sent. Titles are the other exception. Upstream ignores the request when the title
    // isn't valid UTF-8 (`stream.zig` `oscDispatch`).
    let text = String::from_utf8_lossy(rest);

    // Zig appends a NUL to these bodies, which fails if the capture is full.
    let needs_nul = matches!(
        number,
        b"0" | b"1" | b"2" | b"7" | b"8" | b"22" | b"52" | b"66" | b"777" | b"1337"
    );
    if full && needs_nul {
        return None;
    }

    match number {
        b"0" | b"2" => change_window_title::parse(std::str::from_utf8(rest).ok()?),
        b"1" => change_window_icon::parse(&text),
        b"4" => color::parse(color::Op::Osc4, &text, terminator),
        b"5" => color::parse(color::Op::Osc5, &text, terminator),
        b"7" => report_pwd::parse(rest),
        b"8" => hyperlink::parse(rest),
        b"9" => osc9::parse(rest, full),
        b"21" => kitty_color::parse(&text, terminator),
        b"22" => mouse_shape::parse(&text),
        b"52" => clipboard_operation::parse(&text, terminator),
        b"66" => kitty_text_sizing::parse(std::str::from_utf8(rest).ok()?),
        b"72" => kitty_dnd_protocol::parse(&text, terminator),
        b"99" => kitty_desktop_notification::parse(rest, terminator),
        b"133" => semantic_prompt::parse(rest),
        b"777" => rxvt_extension::parse(rest),
        b"1337" => iterm2::parse(rest),
        b"3008" => hierarchical_context::parse(&text),
        b"5522" => kitty_clipboard_protocol::parse(&text, terminator),
        b"7501" => program_status::parse(rest, terminator),
        _ => {
            let number = std::str::from_utf8(number).ok()?.parse().ok()?;
            color::parse(color::Op::from_osc_number(number)?, &text, terminator)
        }
    }
}

/// Kitty's "Escape code safe UTF-8": valid UTF-8 with no C0 escape codes
/// (0x00-0x1F), DEL (0x7F), or C1 escape codes (0x80-0x9F). Port of
/// `osc/encoding.zig` `isSafeUtf8`. Used by OSC 66 (text sizing), OSC 99
/// (notifications) and OSC 7501 (program status).
pub(super) fn is_safe_utf8(s: &str) -> bool {
    s.chars().all(|c| {
        let cp = c as u32;
        !(cp <= 0x1f || cp == 0x7f || (0x80..=0x9f).contains(&cp))
    })
}

#[cfg(test)]
mod encoding_tests {
    use super::is_safe_utf8;

    // Zig: osc/encoding.zig "isSafeUtf8".
    #[test]
    fn is_safe_utf8_cases() {
        assert!(is_safe_utf8("Hello world!"));
        assert!(is_safe_utf8("安全的ユニコード☀️"));
        assert!(!is_safe_utf8("No linebreaks\nallowed"));
        assert!(!is_safe_utf8("\x07no bells"));
        assert!(!is_safe_utf8("\x1b]9;no OSCs\x1b\\\x1b[m"));
        assert!(!is_safe_utf8("\u{9f}8-bit escapes are clever, but no"));
    }
}
