//! OSC 52: programs copying text to the clipboard, for example tmux, or Neovim over ssh.
//!
//! Writing follows upstream's `clipboardWrite` (`Surface.zig:2320`), and is allowed by default as
//! upstream does. The engine refuses reads. Clipboard contents are private, so never log them.

/// Whether programs may write to the clipboard (`clipboard-write`, `Config.zig:2481`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ClipboardWrite {
    #[default]
    Allow,
    Ask,
    Deny,
}

impl ClipboardWrite {
    /// Parse the config value. An unknown one asks, so a misspelled `deny` doesn't allow writes.
    pub fn parse(value: &str) -> Self {
        match value.trim() {
            "allow" => Self::Allow,
            "deny" => Self::Deny,
            _ => Self::Ask,
        }
    }
}

/// The text that a write wants on the system clipboard. Empty text clears it. `None` if the data
/// isn't base64, or if the write is for the selection (`s`) or primary (`p`) clipboard, which
/// macOS doesn't have.
pub fn text(kind: u8, data: &str) -> Option<String> {
    use base64::Engine as _;
    use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};
    // Some programs leave out the padding.
    const BASE64: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    if matches!(kind, b's' | b'p') {
        return None;
    }
    let bytes = BASE64.decode(data).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Engine;

    /// What a program's output puts on the clipboard.
    fn copied(output: &str) -> Option<String> {
        let mut engine = Engine::new(20, 5);
        engine.write(output.as_bytes());
        let (kind, data) = engine.take_clipboard()?;
        text(kind, &data)
    }

    #[test]
    fn writes_are_decoded() {
        for (output, expected) in [
            ("\x1b]52;c;aGVsbG8=\x07", Some("hello")),
            ("\x1b]52;c;aGVsbG8\x07", Some("hello")),
            // tmux names no clipboard.
            ("\x1b]52;;Y2Fmw6kK\x1b\\", Some("café\n")),
            ("\x1b]52;c;\x07", Some("")),
            ("\x1b]52;c;not base64\x07", None),
            ("\x1b]52;s;aGVsbG8=\x07", None),
            ("\x1b]52;p;aGVsbG8=\x07", None),
        ] {
            assert_eq!(copied(output).as_deref(), expected, "{output:?}");
        }
    }

    #[test]
    fn reads_are_refused() {
        let mut engine = Engine::new(20, 5);
        engine.write(b"\x1b]52;c;?\x07");
        assert_eq!(engine.take_clipboard(), None);
        assert_eq!(engine.take_output(), b"");
    }

    #[test]
    fn config_values() {
        for (value, expected) in [
            ("allow", ClipboardWrite::Allow),
            ("ask", ClipboardWrite::Ask),
            ("deny", ClipboardWrite::Deny),
            ("dney", ClipboardWrite::Ask),
        ] {
            let config = crate::config::parse(&format!("clipboard-write = \"{value}\"")).unwrap();
            assert_eq!(config.clipboard_write(), expected);
        }
        let config = crate::config::parse("").unwrap();
        assert_eq!(config.clipboard_write(), ClipboardWrite::Allow);
    }
}
