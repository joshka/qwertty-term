//! Strict base64 decoding, in one call or in chunks split at any byte.
//!
//! Port of `decodeStrict` and `Streaming` in `src/simd/base64.zig` at
//! `vt-1.1.0`. Characters outside the standard alphabet, whitespace included,
//! and misplaced padding are errors. Non-zero trailing bits are ignored.

use base64::Engine as _;
use base64::engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig};

const fn config(padding: DecodePaddingMode) -> GeneralPurposeConfig {
    GeneralPurposeConfig::new()
        .with_decode_padding_mode(padding)
        .with_decode_allow_trailing_bits(true)
}

const fn scalar(padding: DecodePaddingMode) -> GeneralPurpose {
    GeneralPurpose::new(&base64::alphabet::STANDARD, config(padding))
}

const PADDED: GeneralPurpose = scalar(DecodePaddingMode::RequireCanonical);
const UNPADDED: GeneralPurpose = scalar(DecodePaddingMode::RequireNone);
const EITHER: GeneralPurpose = scalar(DecodePaddingMode::Indifferent);

/// Decoders that use SIMD if the CPU has it. They treat invalid input exactly
/// as the scalar ones do, because they leave everything unusual to those.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
mod simd {
    use super::{DecodePaddingMode, config};
    use base64::Engine as _;
    use base64::engine::Simd;
    use std::sync::LazyLock;

    /// Shorter input is not faster with SIMD.
    pub(super) const MIN_LEN: usize = 64;

    pub(super) static PADDED: LazyLock<Simd> =
        LazyLock::new(|| Simd::standard(config(DecodePaddingMode::RequireCanonical)));
    static EITHER: LazyLock<Simd> =
        LazyLock::new(|| Simd::standard(config(DecodePaddingMode::Indifferent)));

    /// Kept out of line so that short input doesn't pay for it.
    #[inline(never)]
    pub(super) fn decode_either(input: &[u8]) -> Option<Vec<u8>> {
        EITHER.decode(input).ok()
    }
}

/// The input is not valid base64. It does not say where, because the input may
/// be private.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct InvalidBase64;

/// Decode input that must be padded.
pub(crate) fn decode_strict(input: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    decode_groups(input, &mut out).ok()?;
    Some(out)
}

/// Decode input that may leave out its padding, but not only part of it.
pub(crate) fn decode_optional(input: &[u8]) -> Option<Vec<u8>> {
    if input.ends_with(b"=") {
        decode_strict(input)
    } else {
        UNPADDED.decode(input).ok()
    }
}

/// Decode the payload of a Kitty graphics command as simdutf does. It may leave out its padding,
/// but not only part of it, and whitespace is skipped. This removes the whitespace from `input`.
///
/// Port of `decode` in `src/simd/base64.zig`.
pub(crate) fn decode_forgiving(input: &mut Vec<u8>) -> Option<Vec<u8>> {
    fn decode(input: &[u8]) -> Option<Vec<u8>> {
        if input.ends_with(b"=") && !input.len().is_multiple_of(4) {
            return None;
        }
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        if input.len() >= simd::MIN_LEN {
            return simd::decode_either(input);
        }
        EITHER.decode(input).ok()
    }

    // Whitespace is rare, so look for it only after an error.
    decode(input).or_else(|| {
        let len = input.len();
        input.retain(|b| !b.is_ascii_whitespace());
        (input.len() < len).then(|| decode(input)).flatten()
    })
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
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    if groups.len() >= simd::MIN_LEN {
        let result = simd::PADDED.decode_vec(groups, out);
        return result.map_err(|_| InvalidBase64);
    }
    PADDED.decode_vec(groups, out).map_err(|_| InvalidBase64)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scalar(padding: DecodePaddingMode, input: &[u8]) -> Option<Vec<u8>> {
        super::scalar(padding).decode(input).ok()
    }

    fn check(input: &[u8]) {
        let padded = scalar(DecodePaddingMode::RequireCanonical, input);
        assert_eq!(decode_strict(input), padded, "{input:?}");

        let expected = match input.ends_with(b"=") {
            true => padded.clone(),
            false => scalar(DecodePaddingMode::RequireNone, input),
        };
        assert_eq!(decode_optional(input), expected, "{input:?}");

        let mut text = input.to_vec();
        text.retain(|b| !b.is_ascii_whitespace());
        let partly_padded = text.ends_with(b"=") && !text.len().is_multiple_of(4);
        let expected = (!partly_padded)
            .then(|| scalar(DecodePaddingMode::Indifferent, &text))
            .flatten();
        assert_eq!(decode_forgiving(&mut input.to_vec()), expected, "{input:?}");
    }

    // SIMD decodes blocks of 16 or 32 characters, so try every length and
    // position around those.
    #[test]
    fn decodes_as_without_simd() {
        const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = |limit: usize| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as usize % limit
        };

        for len in 0..=200 {
            let text: Vec<u8> = (0..len).map(|_| ALPHABET[random(64)]).collect();
            check(&text);
            for padding in 1..=3.min(len) {
                let mut text = text.clone();
                text[len - padding..].fill(b'=');
                check(&text);
            }
            // One wrong character, then two.
            for at in 0..len {
                let mut text = text.clone();
                text[at] = random(256) as u8;
                check(&text);
                text[random(len)] = b"= \n\0-_\x80\xff"[random(8)];
                check(&text);
            }
        }
        for at in 0..100 {
            for byte in 0..=255 {
                let mut text = [b'/'; 100];
                text[at] = byte;
                check(&text);
            }
        }
    }

    #[test]
    fn long_stream_split_anywhere() {
        let data: Vec<u8> = (0..1_000_u32).map(|i| (i * 7 + i / 256) as u8).collect();
        let text = base64::engine::general_purpose::STANDARD.encode(&data);
        for size in 1..=150 {
            let (mut s, mut out) = (StreamDecoder::default(), Vec::new());
            for chunk in text.as_bytes().chunks(size) {
                s.feed(chunk, &mut out).unwrap();
            }
            s.finish().unwrap();
            assert_eq!(out, data, "chunks of {size}");
        }
    }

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
