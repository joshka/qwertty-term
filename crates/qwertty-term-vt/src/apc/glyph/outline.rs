//! Simple TrueType outlines, following font/opentype/glyf.zig Entry.decode.
//! All input is supplied by the application. Bound each allocation before making it.

use super::Reason::{
    self, CompositeUnsupported, HintingUnsupported, MalformedPayload as Invalid, PayloadTooLarge,
};
use base64::{Engine, engine::general_purpose::STANDARD};

const MAX_BYTES: usize = 64 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
    pub on_curve: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Outline {
    /// Inclusive end index of each contour, strictly increasing.
    pub contours: Vec<u16>,
    pub points: Vec<Point>,
}

fn byte(data: &mut &[u8]) -> Result<u8, Reason> {
    data.split_off_first().copied().ok_or(Invalid)
}

fn word(data: &mut &[u8]) -> Result<u16, Reason> {
    Ok(u16::from_be_bytes([byte(data)?, byte(data)?]))
}

fn delta(data: &mut &[u8], flag: u8, short: u8, same: u8) -> Result<i32, Reason> {
    match (flag & short != 0, flag & same != 0) {
        (true, true) => Ok(i32::from(byte(data)?)),
        (true, false) => Ok(-i32::from(byte(data)?)),
        (false, true) => Ok(0),
        (false, false) => Ok(i32::from(word(data)? as i16)),
    }
}

pub(super) fn decode(payload: &[u8]) -> Result<Outline, Reason> {
    if !payload.len().is_multiple_of(4) {
        return Err(Invalid);
    }
    let padding = if payload.ends_with(b"==") {
        2
    } else {
        usize::from(payload.ends_with(b"="))
    };
    let size = payload.len() / 4 * 3 - padding;
    if size > MAX_BYTES {
        return Err(PayloadTooLarge);
    }
    let mut decoded = vec![0; size];
    STANDARD
        .decode_slice(payload, &mut decoded)
        .map_err(|_| Invalid)?;
    let mut data = decoded.as_slice();
    let count = word(&mut data)? as i16;
    data = data.get(8..).ok_or(Invalid)?; // Bounding box
    if count < 0 {
        return Err(CompositeUnsupported);
    }
    if count == 0 && data.len() < 2 {
        return Ok(Outline::default());
    }
    let mut contours = Vec::with_capacity(count as usize);
    for _ in 0..count {
        let end = word(&mut data)?;
        if contours.last().is_some_and(|&prev| prev >= end) {
            return Err(Invalid);
        }
        contours.push(end);
    }
    if word(&mut data)? != 0 {
        return Err(HintingUnsupported);
    }
    let n = contours.last().map_or(0, |&end| usize::from(end) + 1);
    if n > MAX_BYTES / size_of::<Point>() {
        return Err(PayloadTooLarge);
    }
    let mut flags = Vec::with_capacity(n);
    while flags.len() < n {
        let flag = byte(&mut data)?;
        let repeat = if flag & 8 != 0 {
            usize::from(byte(&mut data)?)
        } else {
            0
        };
        let end = flags.len() + 1 + repeat;
        if end > n {
            return Err(Invalid);
        }
        flags.resize(end, flag);
    }
    // All X deltas precede all Y deltas, including across contour boundaries.
    let mut points = Vec::with_capacity(n);
    let mut x = 0_i32;
    for &flag in &flags {
        x = x
            .checked_add(delta(&mut data, flag, 2, 16)?)
            .ok_or(Invalid)?;
        points.push(Point {
            x,
            y: 0,
            on_curve: flag & 1 != 0,
        });
    }
    let mut y = 0_i32;
    for (flag, point) in flags.into_iter().zip(&mut points) {
        y = y
            .checked_add(delta(&mut data, flag, 4, 32)?)
            .ok_or(Invalid)?;
        point.y = y;
    }
    Ok(Outline { contours, points })
}
