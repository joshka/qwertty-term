//! Metadata parsing shared by the Kitty OSC protocols. Port of
//! `osc/kitty_metadata.zig`.
//!
//! OSC 99, 5522 and 7501 encode metadata as colon-separated `key=value`
//! fields. The iterator here lazily searches the metadata for one key, and
//! keeps the order of repeated values.
//!
//! Parsing is tolerant on purpose. Whitespace around keys and values is
//! trimmed. Malformed fields, other keys, and values with bytes that aren't
//! allowed are skipped.

/// Iterates over the values of one key. See the module docs.
#[derive(Debug, Clone)]
pub struct Values<'a> {
    /// What is left to search, or `None` at the end.
    rest: Option<&'a [u8]>,
    key: &'static str,
    /// Whether a byte may appear in a value. Values with any other byte are
    /// skipped.
    allowed: fn(u8) -> bool,
}

impl<'a> Values<'a> {
    pub fn new(metadata: &'a [u8], key: &'static str) -> Values<'a> {
        Values::with_allowed(metadata, key, |_| true)
    }

    pub fn with_allowed(
        metadata: &'a [u8],
        key: &'static str,
        allowed: fn(u8) -> bool,
    ) -> Values<'a> {
        Values {
            rest: Some(metadata),
            key,
            allowed,
        }
    }
}

impl<'a> Iterator for Values<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        while let Some(rest) = self.rest {
            let field = match rest.iter().position(|&b| b == b':') {
                Some(end) => {
                    self.rest = Some(&rest[end + 1..]);
                    &rest[..end]
                }
                None => {
                    self.rest = None;
                    rest
                }
            };
            let Some(eq) = field.iter().position(|&b| b == b'=') else {
                continue;
            };
            if trim(&field[..eq]) != self.key.as_bytes() {
                continue;
            }
            let value = trim(&field[eq + 1..]);
            if value.iter().all(|&b| (self.allowed)(b)) {
                return Some(value);
            }
        }
        None
    }
}

/// The first value of `key` in metadata that is already a string.
pub fn first<'a>(metadata: &'a str, key: &'static str) -> Option<&'a str> {
    // The value is cut at ASCII bytes, so it is still valid UTF-8.
    std::str::from_utf8(Values::new(metadata.as_bytes(), key).next()?).ok()
}

/// Trim the bytes in Zig's `std.ascii.whitespace`. Unlike
/// `u8::is_ascii_whitespace`, that includes vertical tab.
pub fn trim(mut s: &[u8]) -> &[u8] {
    let is_space = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c);
    while let Some((first, rest)) = s.split_first()
        && is_space(first)
    {
        s = rest;
    }
    while let Some((last, rest)) = s.split_last()
        && is_space(last)
    {
        s = rest;
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    // Zig: kitty_metadata.zig "ValueIterator skips malformed and
    // prefix-matching keys".
    #[test]
    fn skips_malformed_and_prefix_matching_keys() {
        let mut it = Values::new(b"id-extra=wrong:id: id = first :id=second", "id");
        assert_eq!(it.next(), Some(&b"first"[..]));
        assert_eq!(it.next(), Some(&b"second"[..]));
        assert_eq!(it.next(), None);
    }

    // Zig: kitty_metadata.zig "ValueIterator skips values containing
    // disallowed characters".
    #[test]
    fn skips_values_with_disallowed_characters() {
        let mut it = Values::with_allowed(b"i=a?:i=abc", "i", |b| b"abc".contains(&b));
        assert_eq!(it.next(), Some(&b"abc"[..]));
        assert_eq!(it.next(), None);
    }
}
