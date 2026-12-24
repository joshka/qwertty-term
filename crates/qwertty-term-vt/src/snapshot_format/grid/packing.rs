//! Model bitmap_allocator.zig without allocating the advertised page.
//! During sequential decode, each used word has one free suffix. Runs of
//! up to 64 chunks must fit in one word. Longer runs can span words.
use super::LinkKey;

pub(super) struct Packing<const CHUNK: usize> {
    // Only materialize words actually used, even for a multi-GiB hint.
    free: Vec<u8>,
    limit: usize,
    // Words before this index cannot fit a request of the given size.
    first: [usize; 65],
}

impl<const CHUNK: usize> Packing<CHUNK> {
    pub(super) fn new(bytes: u32) -> Self {
        Self {
            free: vec![],
            limit: (bytes as usize).div_ceil(64 * CHUNK),
            first: [0; 65],
        }
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> usize {
        self.free.len() * 64 * CHUNK
    }

    // Return the changed word and its former value so an explicit ID
    // can be released if its URI cannot be allocated.
    pub(super) fn reserve(&mut self, bytes: usize) -> Option<(usize, u8)> {
        let n = bytes.div_ceil(CHUNK);
        if n == 0 {
            return None;
        }
        if n <= 64 {
            let i = &mut self.first[n];
            while *i < self.free.len() && usize::from(self.free[*i]) < n {
                *i += 1;
            }
            if *i == self.limit {
                return None;
            }
            if *i == self.free.len() {
                self.free.push(64);
            }
            let prev = self.free[*i];
            self.free[*i] -= n as u8;
            return Some((*i, prev));
        }
        let i = self.free.len().saturating_sub(1);
        let prev = self.free.last().copied().unwrap_or(0);
        let extra = n - usize::from(prev);
        let end = self.free.len() + extra.div_ceil(64);
        if end > self.limit {
            return None;
        }
        if let Some(last) = self.free.last_mut() {
            *last = 0;
        }
        self.free.resize(end, 0);
        self.free[end - 1] = ((64 - extra % 64) % 64) as u8;
        Some((i, prev))
    }
}

impl Packing<32> {
    pub(super) fn link(&mut self, link: &LinkKey) -> bool {
        let (id, uri) = match link {
            LinkKey::Implicit(_, uri) => return self.reserve(uri.len()).is_some(),
            LinkKey::Explicit(id, uri) => (id, uri),
        };
        let len = self.free.len();
        let Some((i, prev)) = self.reserve(id.len()) else {
            return false;
        };
        if self.reserve(uri.len()).is_some() {
            return true;
        }
        self.free[i] = prev;
        self.free.truncate(len);
        // Only the two attempted allocation sizes could have advanced.
        for n in [id.len().div_ceil(32), uri.len().div_ceil(32)] {
            if n <= 64 {
                self.first[n] = self.first[n].min(i);
            }
        }
        false
    }
}

#[cfg(test)]
impl<const CHUNK: usize> Default for Packing<CHUNK> {
    fn default() -> Self {
        Self::new(u32::MAX)
    }
}
