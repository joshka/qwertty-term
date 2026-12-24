//! Bracketed-paste wrapping and control-char stripping (port of
//! `input/paste.zig`).
//!
//! The Zig original exposes a single `encode` function that is generic over
//! `[]u8` (mutable, infallible) vs `[]const u8` (const, fallible with
//! `Error.MutableRequired` if a copy would be needed). Rust has no equivalent
//! "generic over mutability" trick worth reproducing here, so this port
//! collapses both branches into one simple infallible function that always
//! allocates a fresh `String` for the body. See [`encode`] for details.

/// The set of byte values that are always replaced by a space (per xterm's
/// behavior) for any text insertion method e.g. a paste, drag and drop, etc.
/// These are copied directly from xterm's source. Port of the `strip` local
/// constant in `paste.zig`'s `encode`.
const STRIP: &[u8] = &[
    0x00, // NUL
    0x08, // BS
    0x05, // ENQ
    0x04, // EOT
    0x1B, // ESC
    0x7F, // DEL
    // These can be overridden by the running terminal program via tcsetattr,
    // so they aren't totally safe to hardcode like this. In practice, I
    // haven't seen modern programs change these and its a much bigger
    // architectural change to pass these through so for now they're
    // hardcoded.
    0x03, // VINTR (Ctrl+C)
    0x1C, // VQUIT (Ctrl+\)
    0x15, // VKILL (Ctrl+U)
    0x1A, // VSUSP (Ctrl+Z)
    0x11, // VSTART (Ctrl+Q)
    0x13, // VSTOP (Ctrl+S)
    0x17, // VWERASE (Ctrl+W)
    0x16, // VLNEXT (Ctrl+V)
    0x12, // VREPRINT (Ctrl+R)
    0x0F, // VDISCARD (Ctrl+O)
];

/// The bracketed paste (mode 2004) frame written around the data.
pub const BRACKETED_PREFIX: &str = "\x1b[200~";
pub const BRACKETED_SUFFIX: &str = "\x1b[201~";

/// The maximum number of bytes [`encode`] adds around the data, so callers can
/// size a buffer for the full encoded result.
pub const MAX_FRAME_SIZE: usize = BRACKETED_PREFIX.len() + BRACKETED_SUFFIX.len();

/// Options controlling paste encoding. Port of `paste.Options`. The Zig
/// `fromTerminal` constructor is skipped here since it depends on
/// `qwertty-term-vt`'s `Terminal`; callers should read `t.modes.get(.bracketed_paste)`
/// themselves and construct this directly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Options {
    /// True if bracketed paste mode is on.
    pub bracketed: bool,
}

/// Encode the given data for pasting. The resulting value can be written to
/// the pty to perform a paste of the input data. Returns `(prefix, body,
/// suffix)`; the caller can concatenate the three to get the full byte
/// sequence to write.
///
/// Unlike the Zig original (which had a separate const/fallible and
/// mutable/infallible path to avoid allocating when no modification was
/// needed), this port always allocates a fresh `String` for the body and
/// always succeeds. This is simpler to use correctly and the allocation cost
/// is negligible relative to a paste operation.
///
/// WARNING: The input data is not checked for safety. See [`is_safe`] to
/// check if the data is safe to paste.
pub fn encode(data: &str, opts: Options) -> (String, String, String) {
    let mut body = data.as_bytes().to_vec();
    sanitize(&mut body, opts);
    let body = String::from_utf8(body)
        .expect("replacing ASCII bytes in valid UTF-8 preserves UTF-8 validity");

    // Bracketed paste mode (mode 2004) wraps pasted data in fenceposts so
    // that the terminal can ignore things like newlines.
    if opts.bracketed {
        (
            BRACKETED_PREFIX.to_string(),
            body,
            BRACKETED_SUFFIX.to_string(),
        )
    } else {
        (String::new(), body, String::new())
    }
}

/// The byte-for-byte transformation shared by [`encode`] and [`encode_writer`].
/// It does not depend on position, so data can be transformed in chunks.
fn sanitize(body: &mut [u8], opts: Options) {
    for b in body {
        // If we have any of the strip values, then we need to replace them
        // with spaces. This is what xterm does and it does it regardless of
        // bracketed paste mode. This is a security measure to prevent pastes
        // from containing bytes that could be used to inject commands.
        if STRIP.contains(b) {
            *b = b' ';
        } else if !opts.bracketed && *b == b'\n' {
            // Non-bracketed. We have to replace newline with `\r`. This
            // matches the behavior of xterm and other terminals. For `\r\n`
            // this will result in `\r\r` which does match xterm.
            *b = b'\r';
        }
    }
}

/// Encode the given data for pasting directly into a writer: the same
/// transformation as [`encode`], without building the body in memory.
///
/// WARNING: The input data is not checked for safety. See [`is_safe`] and
/// [`is_safe_with`].
pub fn encode_writer(
    writer: &mut impl std::io::Write,
    data: &[u8],
    opts: Options,
) -> std::io::Result<()> {
    if opts.bracketed {
        writer.write_all(BRACKETED_PREFIX.as_bytes())?;
    }
    let mut buf = [0u8; 1024];
    for chunk in data.chunks(buf.len()) {
        let dest = &mut buf[..chunk.len()];
        dest.copy_from_slice(chunk);
        sanitize(dest, opts);
        writer.write_all(dest)?;
    }
    if opts.bracketed {
        writer.write_all(BRACKETED_SUFFIX.as_bytes())?;
    }
    Ok(())
}

/// Returns true if the data looks safe to paste. Data is considered unsafe
/// if it contains any of the following:
///
/// - `\n` or `\r`: line terminators can be used to inject commands. A carriage
///   return is what the Enter key sends.
/// - `\x1b[201~`: This is the end of a bracketed paste. This can be used to
///   exit a bracketed paste and inject commands.
///
/// We consider any scenario unsafe regardless of current terminal state. For
/// example, even if bracketed paste mode is not active, we still consider
/// `\x1b[201~` unsafe. The existence of these types of bytes should raise
/// suspicion that the producer of the paste data is acting strangely.
pub fn is_safe(data: &[u8]) -> bool {
    !data.iter().any(|&b| b == b'\r' || b == b'\n') && !contains_suffix(data)
}

/// [`is_safe`] given how the data will be encoded: a bracketed paste arrives as
/// one framed unit, so only the frame terminator makes it unsafe.
pub fn is_safe_with(data: &[u8], opts: Options) -> bool {
    if opts.bracketed {
        !contains_suffix(data)
    } else {
        is_safe(data)
    }
}

fn contains_suffix(data: &[u8]) -> bool {
    data.windows(BRACKETED_SUFFIX.len())
        .any(|w| w == BRACKETED_SUFFIX.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    // Port of `test isSafe`.
    #[test]
    fn is_safe_test() {
        assert!(is_safe(b"hello"));
        assert!(is_safe(b"hello\tworld"));
        assert!(!is_safe(b"hello\r"));
        assert!(!is_safe(b"hello\rworld"));
        assert!(!is_safe(b"hello\r\nworld"));
        assert!(!is_safe(b"\r"));
        assert!(!is_safe(b"hello\n"));
        assert!(!is_safe(b"hello\nworld"));
        assert!(!is_safe(b"he\x1b[201~llo"));
    }

    // Port of `test "encode bracketed"`.
    #[test]
    fn encode_bracketed() {
        let (prefix, body, suffix) = encode("hello", Options { bracketed: true });
        assert_eq!(prefix, "\x1b[200~");
        assert_eq!(body, "hello");
        assert_eq!(suffix, "\x1b[201~");
    }

    // Port of `test "encode unbracketed no newlines"`.
    #[test]
    fn encode_unbracketed_no_newlines() {
        let (prefix, body, suffix) = encode("hello", Options { bracketed: false });
        assert_eq!(prefix, "");
        assert_eq!(body, "hello");
        assert_eq!(suffix, "");
    }

    // Port of `test "encode unbracketed newlines const"` and
    // `test "encode unbracketed newlines"`.
    //
    // The "...const" test in Zig exercised the `Error.MutableRequired`
    // error path taken when const data contains a `\n` and needs a mutable
    // copy to rewrite in place. Our API is always infallible (it always
    // allocates a fresh `String`), so there is no error path to replicate.
    // The underlying newline-rewriting behavior that test was protecting is
    // still exercised here, matching the Zig "mutable" variant of the test.
    #[test]
    fn encode_unbracketed_newlines() {
        let (prefix, body, suffix) = encode("hello\nworld", Options { bracketed: false });
        assert_eq!(prefix, "");
        assert_eq!(body, "hello\rworld");
        assert_eq!(suffix, "");
    }

    // Port of `test "encode unbracketed windows-stye newline"`.
    #[test]
    fn encode_unbracketed_windows_style_newline() {
        let (prefix, body, suffix) = encode("hello\r\nworld", Options { bracketed: false });
        assert_eq!(prefix, "");
        assert_eq!(body, "hello\r\rworld");
        assert_eq!(suffix, "");
    }

    // Port of `test "encode strip unsafe bytes const"` and
    // `test "encode strip unsafe bytes mutable bracketed"`.
    //
    // As above, the "...const" error-path test doesn't apply to our
    // infallible API. The strip behavior it was protecting is exercised by
    // this bracketed-mutable-equivalent test.
    #[test]
    fn encode_strip_unsafe_bytes_bracketed() {
        let (prefix, body, suffix) = encode("hel\x1blo\x00world", Options { bracketed: true });
        assert_eq!(prefix, "\x1b[200~");
        assert_eq!(body, "hel lo world");
        assert_eq!(suffix, "\x1b[201~");
    }

    // Port of `test "encode strip unsafe bytes mutable unbracketed"`.
    #[test]
    fn encode_strip_unsafe_bytes_unbracketed() {
        let (prefix, body, suffix) = encode("hel\x03lo", Options { bracketed: false });
        assert_eq!(prefix, "");
        assert_eq!(body, "hel lo");
        assert_eq!(suffix, "");
    }

    // Port of `test "encode strip multiple unsafe bytes"`.
    #[test]
    fn encode_strip_multiple_unsafe_bytes() {
        let (_, body, _) = encode("\x00\x08\x7f", Options { bracketed: true });
        assert_eq!(body, "   ");
    }

    // Port of `test isSafeWith`.
    #[test]
    fn is_safe_with_test() {
        let bracketed = Options { bracketed: true };
        for data in ["hello", "hello\nworld", "hello\rworld", "hello\r\nworld"] {
            assert!(is_safe_with(data.as_bytes(), bracketed), "{data:?}");
        }
        assert!(!is_safe_with(b"he\x1b[201~llo", bracketed));
        assert!(!is_safe_with(b"hello\n\x1b[201~", bracketed));

        let plain = Options { bracketed: false };
        assert!(is_safe_with(b"hello", plain));
        for data in ["hello\nworld", "hello\rworld", "hello\r", "he\x1b[201~llo"] {
            assert!(!is_safe_with(data.as_bytes(), plain), "{data:?}");
        }
    }

    fn written(data: &str, bracketed: bool) -> String {
        let mut out = Vec::new();
        encode_writer(&mut out, data.as_bytes(), Options { bracketed }).unwrap();
        String::from_utf8(out).unwrap()
    }

    // Port of `test "encodeWriter bracketed"`.
    #[test]
    fn encode_writer_bracketed() {
        assert_eq!(
            written("hel\x1blo\nworld", true),
            "\x1b[200~hel lo\nworld\x1b[201~"
        );
    }

    // Port of `test "encodeWriter unbracketed"`.
    #[test]
    fn encode_writer_unbracketed() {
        assert_eq!(written("hel\x00lo\r\nworld", false), "hel lo\r\rworld");
    }

    // Port of `test "encodeWriter empty"`.
    #[test]
    fn encode_writer_empty() {
        assert_eq!(written("", true), "\x1b[200~\x1b[201~");
        assert_eq!(written("", false), "");
    }

    // Port of `test "encodeWriter chunks through a small writer buffer"`: here
    // the data is larger than one internal chunk.
    #[test]
    fn encode_writer_chunks() {
        let data = "line\x1btwo\n".repeat(500);
        let expected = format!("\x1b[200~{}\x1b[201~", "line two\n".repeat(500));
        assert_eq!(written(&data, true), expected);
    }

    // Port of `test "encodeWriter too small"`.
    #[test]
    fn encode_writer_too_small() {
        let mut buf = [0u8; 4];
        let result = encode_writer(&mut &mut buf[..], b"hello", Options { bracketed: true });
        assert!(result.is_err());
    }

    // Port of `test max_frame_size`.
    #[test]
    fn max_frame_size() {
        let (prefix, _, suffix) = encode("", Options { bracketed: true });
        assert_eq!(MAX_FRAME_SIZE, prefix.len() + suffix.len());
    }
}
