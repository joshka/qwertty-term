//! Straight-alpha RGBA operations for Kitty images and animations.
//! Port of `graphics_pixel.zig` at vt-1.1.0.

use std::borrow::Cow;

use super::command::{Background, CompositionMode, Format, Transmission};

pub(super) fn rgba(format: Format, data: &[u8]) -> Cow<'_, [u8]> {
    if matches!(format, Format::Rgba | Format::Png) {
        return Cow::Borrowed(data);
    }
    let stride = usize::from(Transmission::format_bpp(format));
    let mut out = Vec::with_capacity(data.len() / stride * 4);
    for px in data.chunks_exact(stride) {
        out.extend_from_slice(&match *px {
            [r, g, b] => [r, g, b, 255],
            [gray, alpha] => [gray, gray, gray, alpha],
            [gray] => [gray, gray, gray, 255],
            _ => unreachable!("only RGB, gray and gray-alpha need expansion"),
        });
    }
    Cow::Owned(out)
}

pub(super) fn fill_background(data: &mut [u8], bg: Background) {
    for pixel in data.chunks_exact_mut(4) {
        pixel.copy_from_slice(&[bg.r, bg.g, bg.b, bg.a]);
    }
}

/// For a=f the source is a tightly packed subimage. Clip to the canvas.
pub(super) fn compose_rect(
    dst: &mut [u8],
    (width, height): (u32, u32),
    src: &[u8],
    (src_width, src_height): (u32, u32),
    (x, y): (u32, u32),
    mode: CompositionMode,
) {
    if x >= width || y >= height {
        return;
    }
    let len = src_width.min(width - x) as usize * 4;
    for row in 0..src_height.min(height - y) {
        let d = ((y + row) as usize * width as usize + x as usize) * 4;
        let s = row as usize * src_width as usize * 4;
        compose_row(&mut dst[d..d + len], &src[s..s + len], mode);
    }
}

/// For a=c the source and destination have the same stride. The caller
/// validates the bounds and disjointness of rectangles in the same frame.
/// Passing None for the source composes in place without a scratch buffer.
pub(super) fn compose_canvas_rect(
    dst: &mut [u8],
    src: Option<&[u8]>,
    stride: u32,
    (width, height): (u32, u32),
    (sx, sy): (u32, u32),
    (dx, dy): (u32, u32),
    mode: CompositionMode,
) {
    let len = width as usize * 4;
    for row in 0..height {
        let s = ((sy + row) as usize * stride as usize + sx as usize) * 4;
        let d = ((dy + row) as usize * stride as usize + dx as usize) * 4;
        if let Some(src) = src {
            compose_row(&mut dst[d..d + len], &src[s..s + len], mode);
        } else {
            let [dst, src] = dst
                .get_disjoint_mut([d..d + len, s..s + len])
                .expect("validated disjoint rectangles");
            compose_row(dst, src, mode);
        }
    }
}

fn compose_row(dst: &mut [u8], src: &[u8], mode: CompositionMode) {
    if mode == CompositionMode::Overwrite {
        dst.copy_from_slice(src);
        return;
    }
    for (d, s) in dst.chunks_exact_mut(4).zip(src.chunks_exact(4)) {
        if d[3] == 0 || s[3] == 255 {
            d.copy_from_slice(s);
            continue;
        }
        // Wuffs composite_nonpremul_nonpremul_u32_axxx uses 16-bit channels.
        // Keep the truncation at each premultiply and division for byte parity.
        const FULL: u32 = u16::MAX as u32;
        let expand = |v| u32::from(v) * 257;
        let da = expand(d[3]);
        let sa = expand(s[3]);
        let keep = FULL - sa;
        let alpha = sa + da * keep / FULL;
        for i in 0..3 {
            let premul = expand(d[i]) * da / FULL;
            let channel = (expand(s[i]) * sa + premul * keep) / FULL;
            d[i] = ((channel * FULL / alpha) >> 8) as u8;
        }
        d[3] = (alpha >> 8) as u8;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use CompositionMode::{AlphaBlend, Overwrite};

    #[test]
    fn rgba_conversion() {
        assert_eq!(
            &*rgba(Format::Rgb, &[1, 2, 3, 4, 5, 6]),
            &[1, 2, 3, 255, 4, 5, 6, 255]
        );
        assert_eq!(&*rgba(Format::Gray, &[7, 8]), &[7, 7, 7, 255, 8, 8, 8, 255]);
        assert_eq!(
            &*rgba(Format::GrayAlpha, &[7, 100, 8, 200]),
            &[7, 7, 7, 100, 8, 8, 8, 200]
        );
        assert_eq!(&*rgba(Format::Rgba, &[1, 2, 3, 4]), &[1, 2, 3, 4]);
    }

    #[test]
    fn background_fill() {
        let mut data = [0; 8];
        fill_background(
            &mut data,
            Background {
                r: 1,
                g: 2,
                b: 3,
                a: 4,
            },
        );
        assert_eq!(data, [1, 2, 3, 4, 1, 2, 3, 4]);
        fill_background(&mut data, Background::default());
        assert_eq!(data, [0; 8]);
    }

    #[test]
    fn compose_rect_overwrite_with_clipping() {
        let mut data = [0; 16];
        compose_rect(
            &mut data,
            (2, 2),
            &[1, 2, 3, 4, 5, 6, 7, 8],
            (2, 1),
            (1, 1),
            Overwrite,
        );
        assert_eq!(data[..12], [0; 12]);
        assert_eq!(data[12..], [1, 2, 3, 4]);
    }

    #[test]
    fn compose_rect_entirely_out_of_bounds() {
        let mut data = [9; 16];
        for offset in [(2, 0), (0, 2), (u32::MAX, 0)] {
            compose_rect(&mut data, (2, 2), &[1; 4], (1, 1), offset, Overwrite);
        }
        assert_eq!(data, [9; 16]);
    }

    #[test]
    fn alpha_blend_source_over_semantics() {
        for (mut dst, src, expected) in [
            ([10, 20, 30, 40], [100, 110, 120, 255], [100, 110, 120, 255]),
            ([10, 20, 30, 40], [100, 110, 120, 0], [10, 20, 30, 40]),
            ([0, 0, 0, 255], [255, 255, 255, 128], [128, 128, 128, 255]),
            ([0; 4], [200, 100, 50, 128], [200, 100, 50, 128]),
            ([10, 20, 30, 0], [40, 50, 60, 0], [40, 50, 60, 0]),
            // Wuffs v0.4 reference vectors. At low destination alpha even a
            // transparent source incurs the premultiply round trip.
            ([108, 3, 23, 1], [219, 39, 131, 0], [107, 2, 22, 1]),
            ([126, 59, 92, 1], [197, 44, 32, 1], [161, 51, 61, 2]),
            (
                [212, 158, 168, 39],
                [35, 124, 251, 164],
                [49, 127, 245, 178],
            ),
        ] {
            compose_rect(&mut dst, (1, 1), &src, (1, 1), (0, 0), AlphaBlend);
            assert_eq!(dst, expected);
        }
    }

    #[test]
    fn compose_canvas_rect_in_place() {
        let mut data = [1, 2, 3, 4, 0, 0, 0, 0, 9, 9, 9, 9];
        compose_canvas_rect(&mut data, None, 3, (1, 1), (0, 0), (2, 0), Overwrite);
        assert_eq!(data, [1, 2, 3, 4, 0, 0, 0, 0, 1, 2, 3, 4]);
    }
}
