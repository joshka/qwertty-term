//! Packets sent to the program.
//!
//! Port of `kitty/clipboard_response.zig` at `vt-1.1.0`.

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;

use crate::clipboard::Content;
use crate::osc::{ClipboardOperation, ClipboardStatus, Terminator};

/// The most bytes of data in one packet, before base64. Set by the protocol.
pub(crate) const READ_CHUNK_SIZE: usize = 4096;
/// The most MIME types served for one read. The program sees no data for the
/// others, which is also how it learns that a type is not available.
pub(crate) const MAX_READ_MIMES: usize = 4;
/// The most MIME types listed in a paste event.
pub(crate) const MAX_LISTED_MIMES: usize = 16;
/// The MIME type that asks for the list of types.
pub(crate) const TARGETS_MIME: &str = ".";

fn push_base64(out: &mut Vec<u8>, data: &[u8]) {
    let start = out.len();
    out.resize(start + data.len().div_ceil(3) * 4, 0);
    let written = STANDARD.encode_slice(data, &mut out[start..]);
    debug_assert_eq!(written, Ok(out.len() - start));
}

/// One packet.
#[derive(Clone, Copy)]
pub(crate) struct Response<'a> {
    pub(crate) op: ClipboardOperation,
    pub(crate) status: ClipboardStatus,
    pub(crate) primary: bool,
    pub(crate) id: &'a str,
    pub(crate) mime: Option<&'a [u8]>,
    pub(crate) password: Option<&'a str>,
    /// Without a payload, the packet has no `;` either.
    pub(crate) payload: &'a [u8],
    pub(crate) terminator: Terminator,
}

impl<'a> Response<'a> {
    pub(crate) fn new(
        op: ClipboardOperation,
        status: ClipboardStatus,
        id: &'a str,
        terminator: Terminator,
    ) -> Self {
        Self {
            op,
            status,
            primary: false,
            id,
            mime: None,
            password: None,
            payload: b"",
            terminator,
        }
    }

    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        // The order of the fields is Kitty's.
        out.extend_from_slice(b"\x1b]5522;type=");
        out.extend_from_slice(self.op.as_str().as_bytes());
        out.extend_from_slice(b":status=");
        out.extend_from_slice(self.status.as_str().as_bytes());
        if self.primary {
            out.extend_from_slice(b":loc=primary");
        }
        if !self.id.is_empty() {
            out.extend_from_slice(b":id=");
            out.extend_from_slice(self.id.as_bytes());
        }
        if let Some(mime) = self.mime {
            out.extend_from_slice(b":mime=");
            push_base64(out, mime);
        }
        if let Some(password) = self.password {
            out.extend_from_slice(b":pw=");
            push_base64(out, password.as_bytes());
        }
        if !self.payload.is_empty() {
            out.push(b';');
            push_base64(out, self.payload);
        }
        out.extend_from_slice(self.terminator.as_bytes());
    }
}

/// All packets that answer a read. A paste event has the same form, with the
/// list and a one-time password.
#[derive(Clone, Copy, Default)]
pub(crate) struct ReadSuccess<'a> {
    pub(crate) primary: bool,
    pub(crate) id: &'a str,
    /// Sent in every packet. Only for paste events.
    pub(crate) password: Option<&'a str>,
    /// The available MIME types, if they were asked for.
    pub(crate) available: Option<&'a [&'a [u8]]>,
    /// What to send, in this order. An empty entry sends nothing.
    pub(crate) contents: &'a [Content<'a>],
    pub(crate) terminator: Terminator,
}

impl ReadSuccess<'_> {
    pub(crate) fn encode(&self, out: &mut Vec<u8>) {
        let packet = |status| Response {
            password: self.password,
            ..Response::new(ClipboardOperation::Read, status, self.id, self.terminator)
        };
        Response {
            primary: self.primary,
            ..packet(ClipboardStatus::Ok)
        }
        .encode(out);
        if let Some(available) = self.available {
            Response {
                mime: Some(TARGETS_MIME.as_bytes()),
                payload: &listing(available),
                ..packet(ClipboardStatus::Data)
            }
            .encode(out);
        }
        for content in self.contents {
            for chunk in content.data.chunks(READ_CHUNK_SIZE) {
                Response {
                    mime: Some(content.mime),
                    payload: chunk,
                    ..packet(ClipboardStatus::Data)
                }
                .encode(out);
            }
        }
        packet(ClipboardStatus::Done).encode(out);
    }
}

/// The types with spaces between them and a newline at the end. Types that
/// don't fit in one packet are left out.
fn listing(available: &[&[u8]]) -> Vec<u8> {
    let mut list = Vec::new();
    for (i, mime) in available.iter().enumerate() {
        let separator = usize::from(i > 0);
        if list.len() + separator + mime.len() + 1 > READ_CHUNK_SIZE {
            break;
        }
        if i > 0 {
            list.push(b' ');
        }
        list.extend_from_slice(mime);
    }
    if !available.is_empty() {
        list.push(b'\n');
    }
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encoded(encode: impl FnOnce(&mut Vec<u8>)) -> String {
        let mut out = Vec::new();
        encode(&mut out);
        String::from_utf8(out).unwrap()
    }

    fn read(success: ReadSuccess<'_>) -> String {
        encoded(|out| success.encode(out))
    }

    const TEXT: Content<'static> = Content {
        mime: b"text/plain",
        data: b"Ghostty",
    };

    // Zig: "response: basic status packet", "response: id echo and terminator",
    // "response: key order type,status,loc,id,mime,pw and payload".
    #[test]
    fn single_packets() {
        use ClipboardOperation::{Read, Write};
        let done = Response::new(Write, ClipboardStatus::Done, "", Terminator::St);
        assert_eq!(
            encoded(|out| done.encode(out)),
            "\x1b]5522;type=write:status=DONE\x1b\\"
        );
        let denied = Response::new(Write, ClipboardStatus::Eperm, "42", Terminator::Bel);
        assert_eq!(
            encoded(|out| denied.encode(out)),
            "\x1b]5522;type=write:status=EPERM:id=42\x07"
        );
        let full = Response {
            primary: true,
            mime: Some(b"text/plain"),
            password: Some("otp"),
            payload: b"Ghostty",
            ..Response::new(Read, ClipboardStatus::Data, "x", Terminator::St)
        };
        assert_eq!(
            encoded(|out| full.encode(out)),
            "\x1b]5522;type=read:status=DATA:loc=primary:id=x\
             :mime=dGV4dC9wbGFpbg==:pw=b3Rw;R2hvc3R0eQ==\x1b\\"
        );
    }

    // Zig: "read success: empty request is OK then DONE", "... no data packets
    // for empty clipboard".
    #[test]
    fn read_without_data() {
        let expected = "\x1b]5522;type=read:status=OK:id=7\x1b\\\
                        \x1b]5522;type=read:status=DONE:id=7\x1b\\";
        let empty = Content { data: b"", ..TEXT };
        for contents in [&[][..], &[empty]] {
            let success = ReadSuccess {
                id: "7",
                contents,
                ..Default::default()
            };
            assert_eq!(read(success), expected);
        }
    }

    // Zig: "read success: targets listing with text", "... joins multiple
    // types", "... empty targets listing packet still sent".
    #[test]
    fn read_with_listing() {
        for (available, data) in [
            (&[][..], ""),
            (&[&b"text/plain"[..]], ";dGV4dC9wbGFpbgo="),
            (
                &[&b"text/plain"[..], b"image/png"],
                ";dGV4dC9wbGFpbiBpbWFnZS9wbmcK",
            ),
        ] {
            let success = ReadSuccess {
                available: Some(available),
                ..Default::default()
            };
            assert_eq!(
                read(success),
                format!(
                    "\x1b]5522;type=read:status=OK\x1b\\\
                     \x1b]5522;type=read:status=DATA:mime=Lg=={data}\x1b\\\
                     \x1b]5522;type=read:status=DONE\x1b\\"
                )
            );
        }
    }

    #[test]
    fn listing_fits_in_one_packet() {
        let long = [b'x'; READ_CHUNK_SIZE - 4];
        assert_eq!(listing(&[&long, b"ab"]).len(), READ_CHUNK_SIZE);
        let cut = listing(&[&long, b"abc", b"d"]);
        assert_eq!(cut.len(), long.len() + 1);
        assert!(cut.ends_with(b"x\n"));
        assert_eq!(listing(&[&[b'x'; READ_CHUNK_SIZE]]), b"\n");
    }

    // Zig: "read success: data chunks under requested mime", "... each
    // representation carries its own data".
    #[test]
    fn read_with_data() {
        let png = Content {
            mime: b"image/png",
            data: b"\x89\x50\x4e\x47\x0d\x0a\x1a\x0a",
        };
        let success = ReadSuccess {
            contents: &[TEXT, png],
            ..Default::default()
        };
        assert_eq!(
            read(success),
            "\x1b]5522;type=read:status=OK\x1b\\\
             \x1b]5522;type=read:status=DATA:mime=dGV4dC9wbGFpbg==;R2hvc3R0eQ==\x1b\\\
             \x1b]5522;type=read:status=DATA:mime=aW1hZ2UvcG5n;iVBORw0KGgo=\x1b\\\
             \x1b]5522;type=read:status=DONE\x1b\\"
        );
    }

    // Zig: "read success: chunking at read_chunk_size".
    #[test]
    fn read_is_split_into_chunks() {
        let data = [b'z'; READ_CHUNK_SIZE + 1];
        let success = ReadSuccess {
            contents: &[Content {
                data: &data,
                ..TEXT
            }],
            ..Default::default()
        };
        let packets = read(success);
        assert_eq!(packets.matches("\x1b]5522;").count(), 4);
        assert!(packets.contains(&STANDARD.encode(&data[..READ_CHUNK_SIZE])));
        assert!(packets.contains(";eg==\x1b\\"));
    }

    // Zig: "read success: paste event carries pw in every packet", "paste
    // event: ..." (all three).
    #[test]
    fn paste_events() {
        let event = ReadSuccess {
            primary: true,
            password: Some("otp"),
            available: Some(&[b"text/plain"]),
            terminator: Terminator::Bel,
            ..Default::default()
        };
        assert_eq!(
            read(event),
            "\x1b]5522;type=read:status=OK:loc=primary:pw=b3Rw\x07\
             \x1b]5522;type=read:status=DATA:mime=Lg==:pw=b3Rw;dGV4dC9wbGFpbgo=\x07\
             \x1b]5522;type=read:status=DONE:pw=b3Rw\x07"
        );
        let event = ReadSuccess {
            password: Some("otp"),
            available: Some(&[]),
            ..Default::default()
        };
        assert_eq!(
            read(event),
            "\x1b]5522;type=read:status=OK:pw=b3Rw\x1b\\\
             \x1b]5522;type=read:status=DATA:mime=Lg==:pw=b3Rw\x1b\\\
             \x1b]5522;type=read:status=DONE:pw=b3Rw\x1b\\"
        );
    }
}
