//! Raw LZ4 blocks. Match selection and skip distances follow compress/lz4.zig.
const MAX_INPUT: usize = 0x7e00_0000;

pub(crate) fn bound(len: usize) -> Option<usize> {
    (len <= MAX_INPUT).then(|| len + len / 255 + 16)
}

fn remember(table: &mut [u32; 4096], input: &[u8], pos: usize) -> u32 {
    let word = u32::from_le_bytes(input[pos..pos + 4].try_into().unwrap());
    let slot = &mut table[(word.wrapping_mul(2_654_435_761) >> 20) as usize];
    let old = *slot;
    if pos as u16 != u16::MAX {
        *slot = old << 16 | u32::from(pos as u16);
    }
    old
}

fn candidate(pos: usize, low: u16) -> Option<usize> {
    let distance = (pos as u16).wrapping_sub(low);
    (low != u16::MAX && distance != 0).then(|| pos - usize::from(distance))
}

fn extension(out: &mut &mut [u8], len: usize) -> Option<()> {
    if let Some(extra) = len.checked_sub(15) {
        out.split_off_mut(..extra / 255)?.fill(255);
        *out.split_off_first_mut()? = (extra % 255) as u8;
    }
    Some(())
}

fn literals(out: &mut &mut [u8], bytes: &[u8], length: usize) -> Option<()> {
    *out.split_off_first_mut()? = (bytes.len().min(15) << 4 | length.min(15)) as u8;
    extension(out, bytes.len())?;
    out.split_off_mut(..bytes.len())?.copy_from_slice(bytes);
    Some(())
}

/// Returns None when the input or the encoded block exceeds its budget.
pub(crate) fn compress(input: &[u8], mut out: &mut [u8]) -> Option<usize> {
    bound(input.len())?;
    let budget = out.len();
    let mut table = [u32::MAX; 4096];
    let (mut anchor, mut pos, mut attempts) = (0, 0, 0);
    while pos + 12 <= input.len() {
        let pair = remember(&mut table, input, pos);
        let older = candidate(pos, (pair >> 16) as u16);
        let found = candidate(pos, pair as u16)
            .or(older)
            .filter(|&i| input[i..i + 4] == input[pos..pos + 4])
            .or_else(|| older.filter(|&i| input[i..i + 5] == input[pos..pos + 5]));
        let Some(mut src) = found else {
            if attempts == 0 {
                pos += 1;
                attempts = usize::from(pos - anchor == 1024);
            } else {
                attempts += 1;
                pos += 1 + attempts / 64;
            }
            continue;
        };
        while src > 0 && pos > anchor && input[src - 1] == input[pos - 1] {
            src -= 1;
            pos -= 1;
        }
        let distance = pos - src;
        let mut end = pos + 4;
        while end < input.len() - 5 && input[end] == input[end - distance] {
            end += 1;
        }
        let length = end - pos - 4;
        literals(&mut out, &input[anchor..pos], length)?;
        out.split_off_mut(..2)?
            .copy_from_slice(&(distance as u16).to_le_bytes());
        extension(&mut out, length)?;
        remember(&mut table, input, end - 2);
        pos = end;
        anchor = end;
        attempts = 0;
    }
    literals(&mut out, &input[anchor..], 0)?;
    Some(budget - out.len())
}

fn length(input: &mut &[u8], nibble: u8) -> Option<usize> {
    let mut len = usize::from(nibble);
    if nibble == 15 {
        loop {
            let byte = *input.split_off_first()?;
            len = len.checked_add(usize::from(byte))?;
            if byte != 255 {
                break;
            }
        }
    }
    Some(len)
}

/// Require the exact original length even for truncated blocks that end cleanly.
pub(crate) fn decompress(mut input: &[u8], out: &mut [u8]) -> Option<()> {
    let mut pos = 0usize;
    while let Some(&token) = input.split_off_first() {
        let n = length(&mut input, token >> 4)?;
        out.get_mut(pos..)?
            .get_mut(..n)?
            .copy_from_slice(input.split_off(..n)?);
        pos += n;
        if input.is_empty() {
            break;
        }
        let offset = usize::from(u16::from_le_bytes(input.split_off(..2)?.try_into().ok()?));
        if offset == 0 {
            return None;
        }
        let start = pos.checked_sub(offset)?;
        let len = length(&mut input, token & 15)?.checked_add(4)?;
        if len > out.len() - pos {
            return None;
        }
        let end = pos + len;
        while pos < end {
            let n = (end - pos).min(pos - start);
            out.copy_within(start..start + n, pos);
            pos += n;
        }
    }
    (pos == out.len()).then_some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(block: &[u8], expected: &[u8]) {
        let mut dst = vec![0; expected.len()];
        decompress(block, &mut dst).unwrap();
        assert_eq!(dst, expected);
    }

    #[test]
    fn literal_and_overlap_vectors() {
        assert_eq!(bound(0), Some(16));
        assert_eq!(bound(255), Some(272));
        assert_eq!(bound(MAX_INPUT + 1), None);
        decode(&[0], b"");
        decode(b"\x50hello", b"hello");
        decode(b"\xf0\0xxxxxxxxxxxxxxx", &[b'x'; 15]);
        decode(&[16, b'a', 1, 0], b"aaaaa");
        decode(&[31, b'a', 1, 0, 255, 0], &[b'a'; 275]);
        for distance in 1..=14 {
            let mut block = vec![distance << 4 | 14];
            block.extend(0..distance);
            block.extend([distance, 0, 80, 1, 2, 3, 4, 5]);
            let mut expected: Vec<_> = (0..distance).cycle().take(distance as usize + 18).collect();
            expected.extend([1, 2, 3, 4, 5]);
            decode(&block, &expected);
        }
    }

    #[test]
    fn maximum_offset() {
        let mut block = vec![240];
        extension_for_max_distance(&mut block);
        block.extend((0..65535).map(|n| n as u8));
        block.extend([255, 255]);
        let mut expected = block[block.len() - 65537..block.len() - 2].to_vec();
        expected.extend([0, 1, 2, 3]);
        decode(&block, &expected);
    }

    fn extension_for_max_distance(block: &mut Vec<u8>) {
        block.extend(std::iter::repeat_n(255, (65535 - 15) / 255));
        block.push(((65535 - 15) % 255) as u8);
    }

    #[test]
    fn malformed() {
        for (src, len) in [
            (&[240][..], 32),
            (&[16, 97, 1], 5),
            (&[16, 97, 0, 0], 5),
            (&[16, 97, 2, 0], 5),
            (&[16, 97, 1, 0], 4),
            (&[0], 1),
        ] {
            assert_eq!(decompress(src, &mut vec![0; len]), None);
        }
    }

    #[test]
    fn boundary_random_and_periodic_blocks() {
        let mut state = 1234567u32;
        for size in [
            0, 1, 4, 5, 11, 12, 13, 15, 16, 255, 270, 1024, 65535, 65536, 131072,
        ] {
            if cfg!(miri) && size > 1024 {
                continue;
            }
            for period in [1, 3, 16, 1031, size.max(1)] {
                let seed: Vec<_> = (0..period)
                    .map(|_| {
                        state ^= state << 13;
                        state ^= state >> 17;
                        state ^= state << 5;
                        state as u8
                    })
                    .collect();
                let bytes: Vec<_> = seed.into_iter().cycle().take(size).collect();
                let mut block = vec![0; bound(size).unwrap()];
                let n = compress(&bytes, &mut block).unwrap();
                decode(&block[..n], &bytes);
                assert_eq!(compress(&bytes, &mut block[..n - 1]), None);
                for i in [0, n / 2, n - 1] {
                    block[i] ^= 0xff;
                    let _ = decompress(&block[..n], &mut vec![0; size]);
                    block[i] ^= 0xff;
                }
            }
        }
    }
}

#[cfg(test)]
mod differential {
    use super::*;

    fn run(mut seed: u32, slow: bool) {
        let mut state = seed;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            seed
        };
        let mut check = |src: &[u8], mutations: usize| {
            let mut block = vec![0; bound(src.len()).unwrap()];
            let mut dst = vec![0; src.len()];
            let n = compress(src, &mut block).unwrap();
            block.truncate(n);
            decompress(&block, &mut dst).unwrap();
            assert_eq!(dst, src);
            assert_eq!(compress(src, &mut block[..n - 1]), None);
            if src.len() <= 96 {
                for prefix in 0..n {
                    let _ = decompress(&block[..prefix], &mut dst);
                }
            }
            for _ in 0..mutations {
                let idx = random() as usize % n;
                let bit = 1 << (random() % 8);
                block[idx] ^= bit;
                let _ = decompress(&block, &mut dst);
                block[idx] ^= bit;
            }
        };
        let max = if cfg!(miri) {
            16
        } else if slow {
            2048
        } else {
            96
        };

        let mut bytes = |n: usize| {
            (0..n)
                .map(|_| {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    (state >> 24) as u8
                })
                .collect::<Vec<_>>()
        };
        for n in 0..=max {
            check(&bytes(n), 0);
            check(&vec![42; n], 0);
        }
        if cfg!(miri) {
            return;
        }
        let periods: &[usize] = if slow {
            &[
                1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 23, 24, 31, 32,
                33, 48, 63, 64, 65, 127, 128, 255, 256, 257, 4095, 4096, 32768, 65533, 65534,
                65535, 65536, 65537, 65538,
            ]
        } else {
            &[1, 2, 3, 4, 8, 9, 17, 65534, 65535, 65536, 65537]
        };
        for &period in periods {
            let src: Vec<_> = bytes(period)
                .into_iter()
                .cycle()
                .take(if slow { 320 * 1024 } else { 160 * 1024 })
                .collect();
            check(&src, 2);
        }
        for _ in 0..if slow { 512 } else { 24 } {
            let len = u32::from_ne_bytes(bytes(4).try_into().unwrap()) as usize
                % if slow { 512 * 1024 } else { 32 * 1024 };
            check(&bytes(len), if slow { 9 } else { 3 });
        }
        check(&bytes(1024), if slow { 4096 } else { 64 });
    }

    fn seed_for_input(slow: bool) -> u32 {
        if slow { 0x4c5a4000 } else { 0x4c5a3403 }
    }

    #[test]
    fn light() {
        run(seed_for_input(false), false);
    }

    #[test]
    fn exhaustive() {
        if std::env::var_os("GHOSTTY_LZ4_SLOW").is_some() {
            for i in 0..4 {
                run(seed_for_input(true) + i, true);
            }
        }
    }
}
