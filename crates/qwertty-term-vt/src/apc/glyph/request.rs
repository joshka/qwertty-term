//! Request framing and registration options (apc/glyph/request.zig).
use super::{Align, Entry, Reason, Size, outline};
use crate::color::parse_fraction;

#[derive(Debug, PartialEq, Eq)]
pub enum Request {
    Support,
    Query(Option<u32>),
    Register(Registration),
    Clear(Clear),
}

#[derive(Debug, PartialEq, Eq)]
pub enum Clear {
    All,
    One(u32),
    Invalid,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Registration {
    raw: Vec<u8>,
    separator: usize,
}

fn option<'a>(raw: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    raw.rsplit(|&c| c == b';')
        .find_map(|field| field.strip_prefix(key)?.strip_prefix(b"="))
}

// Zig parseInt accepts signed zero and runs of interior underscores.
fn number(raw: &[u8], radix: u32) -> Option<u32> {
    let digits = match raw {
        [b'+' | b'-', rest @ ..] => rest,
        _ => raw,
    };
    if digits.is_empty() || digits.starts_with(b"_") || digits.ends_with(b"_") {
        return None;
    }
    let mut n = 0u32;
    for &b in digits {
        if b != b'_' {
            n = n
                .checked_mul(radix)?
                .checked_add(char::from(b).to_digit(radix)?)?;
        }
    }
    (n == 0 || !raw.starts_with(b"-")).then_some(n)
}

fn codepoint(raw: &[u8]) -> Option<u32> {
    number(raw, 16).filter(|&cp| cp < 1 << 21)
}

impl Request {
    /// Parse the bounded bytes following the APC identifier and semicolon.
    pub fn parse(raw: Vec<u8>) -> Option<Self> {
        if raw.len() > 1 && raw[1] != b';' {
            return None;
        }
        let options = raw.get(2..).unwrap_or_default();
        match raw.first()? {
            b's' => Some(Self::Support),
            b'q' => Some(Self::Query(option(options, b"cp").and_then(codepoint))),
            b'c' => Some(Self::Clear(match option(options, b"cp") {
                None => Clear::All,
                Some(value) => codepoint(value).map_or(Clear::Invalid, Clear::One),
            })),
            b'r' => {
                let separator = raw.iter().rposition(|&b| b == b';')?;
                (separator > 1).then_some(Self::Register(Registration { raw, separator }))
            }
            _ => None,
        }
    }
}

impl Registration {
    fn get(&self, key: &[u8]) -> Option<&[u8]> {
        option(&self.raw[2..self.separator], key)
    }

    pub(super) fn cp(&self) -> Option<u32> {
        self.get(b"cp").and_then(codepoint)
    }

    pub(super) fn should_reply(&self, failed: bool) -> bool {
        match self.get(b"reply") {
            Some(b"0") => false,
            Some(b"2") => failed,
            _ => true,
        }
    }

    fn metric(&self, key: &[u8], default: u32) -> Option<u32> {
        match self.get(key) {
            None => Some(default),
            Some(v) => number(v, 10).filter(|&n| n != 0),
        }
    }

    fn padding(&self) -> Option<[f64; 4]> {
        let Some(value) = self.get(b"pad") else {
            return Some([0.; 4]);
        };
        let mut values = std::str::from_utf8(value).ok()?.split(',');
        let mut pad = [0.; 4];
        for v in &mut pad {
            *v = parse_fraction(values.next()?)?;
        }
        if values.next().is_some() {
            return None;
        }
        if pad[0] + pad[2] >= 1. || pad[1] + pad[3] >= 1. {
            pad = [0.; 4];
        }
        Some(pad)
    }

    pub(super) fn entry(&self) -> Result<Entry, Reason> {
        use Reason::MalformedPayload as Invalid;
        if self.get(b"fmt").unwrap_or(b"glyf") != b"glyf" {
            return Err(Invalid);
        }
        let units_per_em = self.metric(b"upm", 1000).ok_or(Invalid)?;
        let advance_width = self.metric(b"aw", units_per_em).ok_or(Invalid)?;
        let line_height = self.metric(b"lh", units_per_em).ok_or(Invalid)?;
        let width = match self.get(b"width").unwrap_or(b"1") {
            b"1" => 1,
            b"2" => 2,
            _ => return Err(Invalid),
        };
        // Normalize to the same rendering constraints as Glossary.zig.
        let size = match self.get(b"size").unwrap_or(b"height") {
            b"height" | b"advance" => Size::None,
            b"contain" | b"cover" => Size::Cover,
            b"stretch" => Size::Stretch,
            _ => return Err(Invalid),
        };
        let mut align = self
            .get(b"align")
            .unwrap_or(b"center,center")
            .split(|&c| c == b',');
        let horizontal = Align::parse(align.next().ok_or(Invalid)?)?;
        let vertical = match align.next().ok_or(Invalid)? {
            b"baseline" => Align::Start,
            v => Align::parse(v)?,
        };
        if align.next().is_some() {
            return Err(Invalid);
        }
        let padding = self.padding().ok_or(Invalid)?;
        let outline = outline::decode(&self.raw[self.separator + 1..])?;
        Ok(Entry {
            units_per_em,
            advance_width,
            line_height,
            width,
            size,
            horizontal,
            vertical,
            padding,
            outline,
        })
    }
}

impl Align {
    fn parse(value: &[u8]) -> Result<Self, Reason> {
        match value {
            b"start" => Ok(Self::Start),
            b"center" => Ok(Self::Center),
            b"end" => Ok(Self::End),
            _ => Err(Reason::MalformedPayload),
        }
    }
}
