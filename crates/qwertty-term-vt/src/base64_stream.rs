//! Strict base64 decoding, in one call or in chunks split at any byte.
//!
//! Port of `decodeStrict` and `Streaming` in `src/simd/base64.zig` at
//! `vt-1.1.0`. Characters outside the standard alphabet, whitespace included,
//! and misplaced padding are errors. Non-zero trailing bits are ignored.

use base64::Engine as _;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

const fn engine(padding: DecodePaddingMode) -> GeneralPurpose {
    GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_padding_mode(padding)
            .with_decode_allow_trailing_bits(true),
    )
}

const PADDED: GeneralPurpose = engine(DecodePaddingMode::RequireCanonical);
const UNPADDED: GeneralPurpose = engine(DecodePaddingMode::RequireNone);

/// The input is not valid base64. It does not say where, because the input may
/// be private.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct InvalidBase64;

/// Decode input that must be padded.
pub(crate) fn decode_strict(input: &[u8]) -> Option<Vec<u8>> {
    PADDED.decode(input).ok()
}

/// Decode input that may leave out its padding, but not only part of it.
pub(crate) fn decode_optional(input: &[u8]) -> Option<Vec<u8>> {
    if input.ends_with(b"=") {
        decode_strict(input)
    } else {
        UNPADDED.decode(input).ok()
    }
}

/// Decodes one payload that arrives in chunks split at any byte.
///
/// Padding must end the chunk that contains it, and the next chunk then starts
/// a new payload. Clients that pad every chunk therefore keep working.
#[derive(Clone, Debug, Default)]
pub(crate) struct StreamDecoder {
    /// A group of four that is still missing characters.
    carry: [u8; 4],
    carry_len: usize,
}

impl StreamDecoder {
    /// The most bytes [`feed`](Self::feed) appends for this much input.
    pub(crate) fn max_len(&self, input_len: usize) -> usize {
        (self.carry_len + input_len) / 4 * 3
    }

    /// Decode all complete groups and append them to `out`. On an error, `out`
    /// is unchanged and the decoder must not be fed again.
    pub(crate) fn feed(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<(), InvalidBase64> {
        let start = out.len();
        out.reserve(self.max_len(input.len()));
        let result = self.feed_groups(input, out);
        if result.is_err() {
            out.truncate(start);
        }
        result
    }

    fn feed_groups(&mut self, mut input: &[u8], out: &mut Vec<u8>) -> Result<(), InvalidBase64> {
        if self.carry_len > 0 {
            let taken = input.len().min(4 - self.carry_len);
            let (head, rest) = input.split_at(taken);
            self.carry_partial(head)?;
            input = rest;
            if self.carry_len < 4 {
                return Ok(());
            }
            self.carry_len = 0;
            decode_groups(&self.carry, out)?;
            if self.carry[3] == b'=' && !input.is_empty() {
                return Err(InvalidBase64);
            }
        }

        let (groups, tail) = input.split_at(input.len() - input.len() % 4);
        decode_groups(groups, out)?;
        if groups.ends_with(b"=") && !tail.is_empty() {
            return Err(InvalidBase64);
        }
        self.carry_partial(tail)
    }

    /// Keep part of a group. Characters are checked now, so that an error is
    /// reported for the chunk that contains it.
    fn carry_partial(&mut self, chars: &[u8]) -> Result<(), InvalidBase64> {
        for &c in chars {
            let in_alphabet = c.is_ascii_alphanumeric() || c == b'+' || c == b'/';
            if !in_alphabet && !(c == b'=' && self.carry_len >= 2) {
                return Err(InvalidBase64);
            }
            self.carry[self.carry_len] = c;
            self.carry_len += 1;
        }
        Ok(())
    }

    /// End the payload, which must have been padded. The decoder can then be
    /// used for another payload, also after an error.
    pub(crate) fn finish(&mut self) -> Result<(), InvalidBase64> {
        match std::mem::take(self).carry_len {
            0 => Ok(()),
            _ => Err(InvalidBase64),
        }
    }

    /// Like [`finish`](Self::finish), but the payload may leave out its padding.
    /// Appends the last one or two bytes to `out`.
    pub(crate) fn finish_unpadded(&mut self, out: &mut Vec<u8>) -> Result<(), InvalidBase64> {
        // Complete groups have already been decoded. Avoid allocating
        // another buffer for each MIME type with no partial group.
        if self.carry_len == 0 {
            return self.finish();
        }
        let Self { carry, carry_len } = std::mem::take(self);
        let tail = decode_optional(&carry[..carry_len]).ok_or(InvalidBase64)?;
        out.extend_from_slice(&tail);
        Ok(())
    }
}

fn decode_groups(groups: &[u8], out: &mut Vec<u8>) -> Result<(), InvalidBase64> {
    PADDED.decode_vec(groups, out).map_err(|_| InvalidBase64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(s: &mut StreamDecoder, input: &str) -> Result<String, InvalidBase64> {
        let mut out = Vec::new();
        s.feed(input.as_bytes(), &mut out)?;
        Ok(String::from_utf8(out).unwrap())
    }

    // Zig: "base64 strict decode valid".
    #[test]
    fn strict_valid() {
        for (input, expected) in [
            ("", &b""[..]),
            ("aGVsbG8gd29ybGQ=", b"hello world"),
            ("bGlnaHQgdw==", b"light w"),
            ("Zm9vYmFy", b"foobar"),
            ("+/+/", b"\xfb\xff\xbf"),
        ] {
            assert_eq!(decode_strict(input.as_bytes()).unwrap(), expected);
            assert_eq!(decode_optional(input.as_bytes()).unwrap(), expected);
        }
    }

    // Zig: "base64 strict decode invalid".
    #[test]
    fn strict_invalid() {
        for input in [
            "bGlnaHQgdw=",
            "bGln!!Qgdw==",
            "bGlnaHQgdw==\n",
            "\nbGlnaHQgdw==",
            "bGlnaHQg dw==",
            "!!!!",
            "=",
            "==",
            "A===",
            "AB=C",
            "Zm9v YmFy",
        ] {
            assert_eq!(decode_strict(input.as_bytes()), None, "{input:?}");
            assert_eq!(decode_optional(input.as_bytes()), None, "{input:?}");
        }
        assert_eq!(decode_strict(b"bGlnaHQgdw"), None);
        assert_eq!(decode_optional(b"bGlnaHQgdw").unwrap(), b"light w");
        assert_eq!(decode_strict(b"bGl"), None);
        assert_eq!(decode_optional(b"bGl").unwrap(), b"li");
        assert_eq!(decode_optional(b"bGlna"), None);
    }

    // Zig: "base64 streaming decode chunk boundaries".
    #[test]
    fn stream_chunk_boundaries() {
        let input = b"c29tZSBsb25nZXIgZGF0YSB3aXRoIHBhZGRpbmc+Pz8=";
        for split in 0..=input.len() {
            let (mut s, mut out) = (StreamDecoder::default(), Vec::new());
            s.feed(&input[..split], &mut out).unwrap();
            s.feed(&input[split..], &mut out).unwrap();
            s.finish().unwrap();
            assert_eq!(out, b"some longer data with padding>??");
        }
        let (mut s, mut out) = (StreamDecoder::default(), Vec::new());
        for byte in input {
            let limit = out.len() + s.max_len(1);
            s.feed(&[*byte], &mut out).unwrap();
            assert!(out.len() <= limit);
        }
        s.finish().unwrap();
        assert_eq!(out, b"some longer data with padding>??");
    }

    // Zig: "base64 streaming decode unpadded finish".
    #[test]
    fn stream_unpadded_finish() {
        let finish = |s: &mut StreamDecoder| {
            let mut out = Vec::new();
            s.finish_unpadded(&mut out).map(|()| out)
        };
        let mut s = StreamDecoder::default();
        assert_eq!(
            feed(&mut s, "ZHJhZ2dlZCBmcm9tIGtpdHRl").unwrap(),
            "dragged from kitte"
        );
        assert_eq!(feed(&mut s, "bgo").unwrap(), "");
        assert_eq!(finish(&mut s).unwrap(), b"n\n");

        assert_eq!(feed(&mut s, "aG").unwrap(), "");
        assert_eq!(finish(&mut s).unwrap(), b"h");

        assert_eq!(feed(&mut s, "Z29vZA==").unwrap(), "good");
        assert_eq!(finish(&mut s).unwrap(), b"");

        feed(&mut s, "aGVsb").unwrap();
        assert_eq!(finish(&mut s), Err(InvalidBase64));
        assert_eq!(feed(&mut s, "aGk=").unwrap(), "hi");

        feed(&mut s, "aG=").unwrap();
        assert_eq!(finish(&mut s), Err(InvalidBase64));
    }

    // Zig: "base64 streaming decode invalid".
    #[test]
    fn stream_invalid() {
        for input in [
            "!!!!",
            "SGVs!!!bG8=",
            "\nc29tZSBkYXRh",
            "Z29vZA==SGVsbG8=",
            "Z29vZA==S",
            "YQ=X",
            "=AAA",
            "=",
        ] {
            let mut out = b"kept".to_vec();
            let result = StreamDecoder::default().feed(input.as_bytes(), &mut out);
            assert_eq!(result, Err(InvalidBase64), "{input:?}");
            assert_eq!(out, b"kept", "{input:?}");
        }

        let mut s = StreamDecoder::default();
        assert_eq!(feed(&mut s, "Z29vZA=").unwrap(), "goo");
        assert_eq!(feed(&mut s, "=SGVs"), Err(InvalidBase64));
    }

    // Zig: "base64 streaming decode invalid", the cases that reset.
    #[test]
    fn stream_resets_after_padding_and_finish() {
        let mut s = StreamDecoder::default();
        assert_eq!(feed(&mut s, "Z29vZA==").unwrap(), "good");
        assert_eq!(feed(&mut s, "SGVsbG8=").unwrap(), "Hello");
        s.finish().unwrap();

        assert_eq!(feed(&mut s, "Z29vZA=").unwrap(), "goo");
        assert_eq!(feed(&mut s, "=").unwrap(), "d");
        assert_eq!(feed(&mut s, "bW9yZQ==").unwrap(), "more");
        s.finish().unwrap();

        assert_eq!(feed(&mut s, "SGVsbG8").unwrap(), "Hel");
        assert_eq!(s.finish(), Err(InvalidBase64));
        assert_eq!(feed(&mut s, "SGVsbG8").unwrap(), "Hel");
        assert_eq!(feed(&mut s, "=").unwrap(), "lo");
        s.finish().unwrap();
    }
}
