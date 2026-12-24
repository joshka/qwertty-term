//! Shared cursor and PAGE encodings (snapshot/{style,hyperlink}.zig at 58deb5fb9).
use super::{Error, LinkKey, Result, Style, take, u32le};

pub(in crate::snapshot_format) fn decode_style(input: &mut &[u8]) -> Result<Option<Style>> {
    let bytes = take(input, 16)?.try_into().unwrap();
    Ok(Style::from_bits(u128::from_le_bytes(bytes)))
}

pub(in crate::snapshot_format) fn style_bytes(style: Style) -> [u8; 16] {
    style.bits().to_le_bytes()
}

#[cfg(test)]
pub(in crate::snapshot_format) fn encode_style(out: &mut Vec<u8>, style: Style) {
    out.extend(style_bytes(style));
}

fn string(input: &mut &[u8]) -> Result<Vec<u8>> {
    let len = u32le(input)?;
    Ok(take(input, len as usize)?.to_vec())
}

pub(super) fn read_link(input: &mut &[u8], page: bool) -> Result<Option<LinkKey>> {
    let link = match take(input, 1)?[0] {
        0 if !page => return Ok(None),
        1 => LinkKey::Implicit(u32le(input)?, string(input)?),
        2 => LinkKey::Explicit(string(input)?, string(input)?),
        _ => return Err(Error::Invalid("hyperlink kind")),
    };
    if link_size(&link).is_none() {
        return if page {
            Ok(None)
        } else {
            Err(Error::Invalid("empty hyperlink string"))
        };
    }
    Ok(Some(link))
}

/// Strings use separate allocations, each rounded up to a 32-byte chunk.
pub(super) fn link_size(link: &LinkKey) -> Option<usize> {
    let size = |s: &[u8]| {
        (!s.is_empty() && u32::try_from(s.len()).is_ok()).then(|| s.len().next_multiple_of(32))
    };
    match link {
        LinkKey::Implicit(_, uri) => size(uri),
        LinkKey::Explicit(id, uri) => Some(size(id)? + size(uri)?),
    }
}

pub(in crate::snapshot_format) fn decode_link(input: &mut &[u8]) -> Result<Option<LinkKey>> {
    read_link(input, false)
}

#[cfg(test)]
pub(in crate::snapshot_format) fn encode_link(
    out: &mut Vec<u8>,
    link: Option<&LinkKey>,
) -> Result<()> {
    let Some(link) = link else {
        out.push(0);
        return Ok(());
    };
    link_size(link).ok_or(Error::Invalid("hyperlink length"))?;
    let uri = match link {
        LinkKey::Implicit(id, uri) => {
            out.push(1);
            out.extend(id.to_le_bytes());
            uri
        }
        LinkKey::Explicit(id, uri) => {
            out.push(2);
            out.extend((id.len() as u32).to_le_bytes());
            out.extend(id);
            uri
        }
    };
    out.extend((uri.len() as u32).to_le_bytes());
    out.extend(uri);
    Ok(())
}
