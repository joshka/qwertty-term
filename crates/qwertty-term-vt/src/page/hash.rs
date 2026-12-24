//! Stable 64-bit hash helpers for the offset-based containers.
//!
//! Ghostty uses Zig's `autoHash` (Wyhash) for map keys, `std.hash.int` for the
//! folded style hash, and Wyhash for hyperlink entries. Exact hash values of map
//! keys are internal to each implementation (tables are always rebuilt through
//! the same code path and clones are byte copies), so the port uses a
//! SplitMix64-based mix for them. What matters is uniformity, especially in the
//! top 7 bits (hash-map fingerprints) and low bits (bucket indices).
//!
//! Styles and hyperlinks use the same hash as Zig, because collisions decide
//! when their sets are full. The page then grows, which redraws all its rows.

/// SplitMix64 finalizer. Stand-in for Zig's `std.hash.int`.
#[inline]
pub fn splitmix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58476d1ce4e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d049bb133111eb);
    x ^= x >> 31;
    x
}

/// Port of Zig's `std.hash.Wyhash`, which hashes hyperlink entries.
pub struct Wyhash {
    state: [u64; 3],
    total_len: usize,
    /// The end of the input so far. After a round, the unused part still has the
    /// bytes before that, which `finish` may need.
    buf: [u8; 48],
    buf_len: usize,
}

const SECRET: [u64; 4] = [
    0xa076_1d64_78bd_642f,
    0xe703_7ed1_a0b4_28db,
    0x8ebc_6af0_9c88_c6e3,
    0x5899_65cc_7537_4cc3,
];

/// The low and high halves of the product.
fn mum(a: u64, b: u64) -> (u64, u64) {
    let product = u128::from(a) * u128::from(b);
    (product as u64, (product >> 64) as u64)
}

fn mix(a: u64, b: u64) -> u64 {
    let (low, high) = mum(a, b);
    low ^ high
}

fn read_u64(bytes: &[u8]) -> u64 {
    u64::from_le_bytes(bytes[..8].try_into().unwrap())
}

fn read_u32(bytes: &[u8]) -> u64 {
    u32::from_le_bytes(bytes[..4].try_into().unwrap()).into()
}

impl Wyhash {
    pub fn new(seed: u64) -> Self {
        Self {
            state: [seed ^ mix(seed ^ SECRET[0], SECRET[1]); 3],
            total_len: 0,
            buf: [0; 48],
            buf_len: 0,
        }
    }

    /// Add input. Splitting it over several calls gives the same hash.
    pub fn update(&mut self, mut input: &[u8]) {
        self.total_len += input.len();
        // A full buffer waits for more input, because `finish` reads the last block.
        while input.len() > 48 - self.buf_len {
            let (now, rest) = input.split_at(48 - self.buf_len);
            self.buf[self.buf_len..].copy_from_slice(now);
            for (i, state) in self.state.iter_mut().enumerate() {
                let a = read_u64(&self.buf[16 * i..]);
                let b = read_u64(&self.buf[16 * i + 8..]);
                *state = mix(a ^ SECRET[i + 1], b ^ *state);
            }
            self.buf_len = 0;
            input = rest;
        }
        self.buf[self.buf_len..][..input.len()].copy_from_slice(input);
        self.buf_len += input.len();
    }

    pub fn finish(&self) -> u64 {
        let input = &self.buf[..self.buf_len];
        let mut state = self.state[0];
        let (a, b) = if self.total_len > 16 {
            state ^= self.state[1] ^ self.state[2];
            let mut i = 0;
            while i + 16 < input.len() {
                state = mix(
                    read_u64(&input[i..]) ^ SECRET[1],
                    read_u64(&input[i + 8..]) ^ state,
                );
                i += 16;
            }
            // The last 16 bytes of the input can start in the block before.
            let mut last = [0; 16];
            let new = input.len().min(16);
            last[..16 - new].copy_from_slice(&self.buf[32 + new..]);
            last[16 - new..].copy_from_slice(&input[input.len() - new..]);
            (read_u64(&last), read_u64(&last[8..]))
        } else if input.len() >= 4 {
            let end = input.len() - 4;
            let quarter = (input.len() >> 3) << 2;
            (
                read_u32(input) << 32 | read_u32(&input[quarter..]),
                read_u32(&input[end..]) << 32 | read_u32(&input[end - quarter..]),
            )
        } else if let [first, ..] = input {
            let middle = input[input.len() >> 1];
            let last = input[input.len() - 1];
            (
                u64::from(*first) << 16 | u64::from(middle) << 8 | u64::from(last),
                0,
            )
        } else {
            (0, 0)
        };
        let (a, b) = mum(a ^ SECRET[1], b ^ state);
        mix(a ^ SECRET[0] ^ self.total_len as u64, b ^ SECRET[1])
    }
}

/// Key trait for the offset hash map (stand-in for Zig's `AutoContext`).
pub trait MapKey: Copy + PartialEq {
    fn hash64(&self) -> u64;
}

macro_rules! impl_map_key_int {
    ($($t:ty),*) => {$(
        impl MapKey for $t {
            #[inline]
            fn hash64(&self) -> u64 {
                splitmix64(*self as u64)
            }
        }
    )*};
}

impl_map_key_int!(u16, u32, u64, usize);

impl MapKey for i32 {
    #[inline]
    fn hash64(&self) -> u64 {
        splitmix64(*self as u32 as u64)
    }
}

impl<T> MapKey for super::size::Offset<T> {
    #[inline]
    fn hash64(&self) -> u64 {
        splitmix64(self.get() as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Port of `wyhash.zig` "test vectors", also fed in pieces.
    #[test]
    fn wyhash_vectors() {
        let vectors: [(u64, &str); 7] = [
            (0x0409_638e_e2bd_e459, ""),
            (0xa841_2d09_1b5f_e0a9, "a"),
            (0x32dd_92e4_b291_5153, "abc"),
            (0x8619_1240_89a3_a16b, "message digest"),
            (0x7a43_afb6_1d7f_5f40, "abcdefghijklmnopqrstuvwxyz"),
            (
                0xff42_329b_90e5_0d58,
                "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789",
            ),
            (
                0xc39c_ab13_b115_aad3,
                "12345678901234567890123456789012345678901234567890123456789012345678901234567890",
            ),
        ];
        for (seed, (expected, input)) in (0..).zip(vectors) {
            for piece in 1..=input.len().max(1) {
                let mut hasher = Wyhash::new(seed);
                for part in input.as_bytes().chunks(piece) {
                    hasher.update(part);
                }
                assert_eq!(hasher.finish(), expected, "{input:?} by {piece}");
            }
        }
    }
}
