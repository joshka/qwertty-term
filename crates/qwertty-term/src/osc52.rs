//! The clipboard settings.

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

#[cfg(test)]
mod tests {
    use super::*;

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
