//! The clipboard settings, and text that programs in `tmux -CC` panes copy with OSC 52. Programs in
//! other panes use the engine's [`qwertty_term_vt::clipboard`] requests.
//!
//! Clipboard contents are private, so never log them.

/// Whether programs may read or write the clipboard (`clipboard-read` and `clipboard-write`,
/// `Config.zig:2480`). The stricter one is the greater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Access {
    Allow,
    Ask,
    Deny,
}

impl Access {
    /// Parse the config value. An unknown one asks, so a misspelled `deny` doesn't allow anything.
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

    #[test]
    fn writes_are_decoded() {
        for (kind, data, expected) in [
            (b'c', "aGVsbG8=", Some("hello")),
            (b'c', "aGVsbG8", Some("hello")),
            (b'c', "Y2Fmw6kK", Some("café\n")),
            (b'c', "", Some("")),
            (b'c', "not base64", None),
            (b's', "aGVsbG8=", None),
            (b'p', "aGVsbG8=", None),
        ] {
            assert_eq!(text(kind, data).as_deref(), expected, "{data:?}");
        }
    }

    #[test]
    fn config_values() {
        for (value, expected) in [
            ("allow", Access::Allow),
            ("ask", Access::Ask),
            ("deny", Access::Deny),
            ("dney", Access::Ask),
        ] {
            let config = crate::config::parse(&format!("clipboard-write = \"{value}\"")).unwrap();
            assert_eq!(config.clipboard_write(), expected);
            assert_eq!(config.clipboard_read(), Access::Ask);
            let config = crate::config::parse(&format!("clipboard-read = \"{value}\"")).unwrap();
            assert_eq!(config.clipboard_read(), expected);
            assert_eq!(config.clipboard_write(), Access::Allow);
        }
        let config = crate::config::parse("").unwrap();
        assert_eq!(config.clipboard_read(), Access::Ask);
        assert_eq!(config.clipboard_write(), Access::Allow);
    }
}
