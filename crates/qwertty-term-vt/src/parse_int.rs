//! Integer parsing for terminal protocols. Port of `src/lib/parse_int.zig`.
//!
//! Unsigned values accept ASCII digits only, and signed values accept one
//! leading sign. `str::parse` is close, but it accepts a leading `+` for
//! unsigned types, which no terminal protocol allows.

/// Parse ASCII decimal digits, with no sign.
pub(crate) fn parse_unsigned<T: TryFrom<u64>>(value: &str) -> Option<T> {
    if value.is_empty() {
        return None;
    }
    let mut n: u64 = 0;
    for c in value.bytes() {
        if !c.is_ascii_digit() {
            return None;
        }
        n = n.checked_mul(10)?.checked_add(u64::from(c - b'0'))?;
    }
    T::try_from(n).ok()
}

/// Parse ASCII decimal digits with an optional leading `+` or `-`.
pub(crate) fn parse_signed<T: TryFrom<i64>>(value: &str) -> Option<T> {
    let (negative, digits) = match value.as_bytes().first()? {
        b'-' => (true, &value[1..]),
        b'+' => (false, &value[1..]),
        _ => (false, value),
    };
    // Every caller's type is far narrower than i64, so losing i64::MIN is
    // not observable.
    let n: i64 = parse_unsigned(digits)?;
    T::try_from(if negative { -n } else { n }).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Zig: parse_int.zig "protocol integer parsing" (decimal cases).
    #[test]
    fn protocol_integer_parsing() {
        assert_eq!(parse_unsigned::<u8>("042"), Some(42));
        assert_eq!(parse_signed::<i32>("+42"), Some(42));
        assert_eq!(parse_signed::<i32>("-2147483648"), Some(i32::MIN));
        assert_eq!(parse_signed::<i32>("2147483647"), Some(i32::MAX));
        assert_eq!(parse_unsigned::<u8>("256"), None);
        assert_eq!(parse_signed::<i32>("2147483648"), None);
        assert_eq!(parse_signed::<i32>("-2147483649"), None);
        for v in [
            "", "4_2", "4__2", "_42", "42_", " 42", "42 ", "0x2a", "4.2", "4e2", "é",
        ] {
            assert_eq!(parse_unsigned::<u8>(v), None, "{v:?}");
            assert_eq!(parse_signed::<i32>(v), None, "{v:?}");
        }
        for v in ["+42", "-0", "-42"] {
            assert_eq!(parse_unsigned::<u8>(v), None, "{v:?}");
        }
        for v in ["+", "-", "-4_2", "+4__2", "+-4"] {
            assert_eq!(parse_signed::<i32>(v), None, "{v:?}");
        }
    }
}
