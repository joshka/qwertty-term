//! Metadata and response framing (kitty/dnd_command.zig, dnd_response.zig).
use super::Terminator;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::io::Write as _;

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
pub(super) struct Meta {
    pub kind: u8,
    pub more: bool,
    pub id: u32,
    pub op: u32,
    pub x: i32,
    pub y: i32,
    pub px: i32,
    pub py: i32,
}

impl Meta {
    pub fn parse(raw: &str) -> Option<Self> {
        fn unsigned(s: &str) -> Option<u32> {
            (s.len() <= 10 && s.bytes().all(|b| b.is_ascii_digit())).then(|| s.parse().ok())?
        }
        let mut m = Self::default();
        for part in raw.split_terminator(':') {
            let (key, v) = part.split_once('=')?;
            match key {
                "t" if v.len() == 1 && b"aAmMrRopPeEkq".contains(&v.as_bytes()[0]) => {
                    m.kind = v.as_bytes()[0]
                }
                "m" => m.more = unsigned(v)? != 0,
                "i" => m.id = unsigned(v)?,
                "o" => m.op = unsigned(v)?,
                "x" | "y" | "X" | "Y" => {
                    // The signed protocol fields wrap the full unsigned magnitude.
                    let n = if let Some(rest) = v.strip_prefix('-') {
                        (unsigned(rest)? as i32).wrapping_neg()
                    } else {
                        unsigned(v)? as i32
                    };
                    match key {
                        "x" => m.x = n,
                        "y" => m.y = n,
                        "X" => m.px = n,
                        _ => m.py = n,
                    }
                }
                _ => return None,
            }
        }
        Some(m)
    }
}

pub(super) fn reply(
    out: &mut Vec<u8>,
    header: &str,
    id: u32,
    data: &[u8],
    base64: bool,
    end: Terminator,
) {
    let id = if id == 0 {
        String::new()
    } else {
        format!(":i={id}")
    };
    let mut chunks = data.chunks(if base64 { 3072 } else { 4096 }).peekable();
    loop {
        write!(out, "\x1b]72;{header}{id}").unwrap();
        if let Some(chunk) = chunks.next() {
            let more = u8::from(chunks.peek().is_some());
            write!(out, ":m={more};").unwrap();
            if base64 {
                out.extend_from_slice(STANDARD.encode(chunk).as_bytes())
            } else {
                out.extend_from_slice(chunk)
            }
        }
        out.extend_from_slice(end.as_bytes());
        if chunks.peek().is_none() {
            break;
        }
    }
}
