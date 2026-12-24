//! Length-delimited, checksummed records. Only advance the input after
//! verifying the entire record, including optional tags from future writers.

use super::{Error, Result};

pub const ENVELOPE: &[u8; 10] = b"GHOSTSNP\x01\x00";

pub fn envelope(input: &mut &[u8]) -> Result<()> {
    if input.len() < ENVELOPE.len() {
        return Err(Error::Truncated);
    }
    *input = input
        .strip_prefix(ENVELOPE)
        .ok_or(Error::Invalid("magic or version"))?;
    Ok(())
}

// Reflected Castagnoli polynomial. The standard CRC-32 used by PNG has
// a different polynomial and cannot be substituted here.
const TABLE: [u32; 256] = {
    let mut table = [0; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            crc = (crc >> 1) ^ if crc & 1 != 0 { 0x82f63b78 } else { 0 };
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

fn checksum(prefix: &[u8], payload: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for &byte in prefix.iter().chain(payload) {
        crc = (crc >> 8) ^ TABLE[(crc as u8 ^ byte) as usize];
    }
    !crc
}

#[cfg(test)]
pub fn write(out: &mut Vec<u8>, tag: u16, payload: &[u8]) -> Result<()> {
    let len = u32::try_from(payload.len()).map_err(|_| Error::Invalid("record length"))?;
    let start = out.len();
    out.extend(tag.to_le_bytes());
    out.extend(len.to_le_bytes());
    out.extend(checksum(&out[start..], payload).to_le_bytes());
    out.extend_from_slice(payload);
    Ok(())
}

pub fn read<'a>(input: &mut &'a [u8]) -> Result<(u16, &'a [u8])> {
    let (header, tail) = input.split_first_chunk::<10>().ok_or(Error::Truncated)?;
    let tag = u16::from_le_bytes(header[..2].try_into().unwrap());
    let len = u32::from_le_bytes(header[2..6].try_into().unwrap());
    let expected = u32::from_le_bytes(header[6..].try_into().unwrap());
    let (payload, rest) = tail
        .split_at_checked(len as usize)
        .ok_or(Error::Truncated)?;
    if checksum(&header[..6], payload) != expected {
        return Err(Error::Checksum);
    }
    *input = rest;
    Ok((tag, payload))
}

/// Skip unknown records and leave the next known record unread.
pub fn peek(input: &mut &[u8]) -> Result<u16> {
    loop {
        let tag = u16::from_le_bytes(*input.first_chunk().ok_or(Error::Truncated)?);
        if (1..=10).contains(&tag) {
            return Ok(tag);
        }
        read(input)?;
    }
}

pub fn expect<'a>(input: &mut &'a [u8], expected: u16) -> Result<&'a [u8]> {
    expect_limited(input, expected, usize::MAX)
}

pub(super) fn expect_limited<'a>(
    input: &mut &'a [u8],
    expected: u16,
    max_bytes: usize,
) -> Result<&'a [u8]> {
    let actual = peek(input)?;
    if actual != expected {
        return Err(Error::UnexpectedTag { expected, actual });
    }
    let header = input.first_chunk::<10>().ok_or(Error::Truncated)?;
    let length = u32::from_le_bytes(header[2..6].try_into().unwrap());
    if length as usize > max_bytes {
        return Err(Error::Invalid("record length limit"));
    }
    Ok(read(input)?.1)
}

pub(super) fn marker(input: &mut &[u8], tag: u16) -> Result<()> {
    if !expect(input, tag)?.is_empty() {
        return Err(Error::Invalid("nonempty checkpoint"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::fixture;
    use super::*;

    #[test]
    fn envelope_golden_and_truncation() {
        let mut bytes = fixture(include_str!("testdata/envelope-v1.hex"));
        assert_eq!(bytes, ENVELOPE);
        for n in 0..bytes.len() {
            assert_eq!(envelope(&mut &bytes[..n]), Err(Error::Truncated));
        }
        for i in 0..bytes.len() {
            bytes[i] ^= 1;
            assert!(envelope(&mut &bytes[..]).is_err());
            bytes[i] ^= 1;
        }
    }

    #[test]
    fn record_golden_and_bounds() {
        let mut payload = [0; 24];
        payload[..4].copy_from_slice(&[80, 0, 24, 0]);
        let mut bytes = vec![];
        write(&mut bytes, 3, &payload).unwrap();
        assert_eq!(
            &bytes[..10],
            fixture(include_str!("testdata/record-page-header-v1.hex"))
        );
        for n in 0..bytes.len() {
            assert_eq!(read(&mut &bytes[..n]), Err(Error::Truncated));
        }
        write(&mut bytes, 5, &[]).unwrap();
        let mut input = &bytes[..];
        assert_eq!(expect(&mut input, 3).unwrap(), payload);
        marker(&mut input, 5).unwrap();
        assert!(input.is_empty());
    }

    #[test]
    fn unknown_records_require_valid_crc() {
        let mut bytes = vec![];
        write(&mut bytes, 65535, b"optional").unwrap();
        write(&mut bytes, 5, &[]).unwrap();
        assert_eq!(read(&mut &bytes[..]).unwrap(), (65535, &b"optional"[..]));
        marker(&mut &bytes[..], 5).unwrap();
        for i in [0, 6, 10] {
            bytes[i] ^= 1;
            assert_eq!(peek(&mut &bytes[..]), Err(Error::Checksum));
            bytes[i] ^= 1;
        }
    }

    #[test]
    fn checkpoints_leave_transport_unread() {
        let mut bytes = b"abc".to_vec();
        write(&mut bytes, 5, &[]).unwrap();
        assert_eq!(
            bytes,
            fixture(include_str!("testdata/checkpoint-ready-v1.hex"))
        );
        write(&mut bytes, 6, &[]).unwrap();
        bytes.extend(b"next");
        let mut input = &bytes[3..];
        assert!(marker(&mut input, 6).is_err());
        marker(&mut input, 5).unwrap();
        marker(&mut input, 6).unwrap();
        assert_eq!(input, b"next");
        for tag in [5, 6] {
            bytes.clear();
            write(&mut bytes, tag, &[1]).unwrap();
            assert!(marker(&mut &bytes[..], tag).is_err());
        }
    }
}
