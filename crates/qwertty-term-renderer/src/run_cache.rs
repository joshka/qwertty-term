//! A bounded cache of shaped text runs. The analog of upstream
//! `font/shaper/Cache.zig`, which keeps 256 buckets of 8 runs.

use std::collections::HashMap;
use std::sync::Arc;

use qwertty_term_font::{FontIndex, ShapedCell};

/// Runs in one generation. There are two, so this is half of the most runs kept.
const GENERATION: usize = 1024;

/// Cache key for a shaped text run: the resolved face (a [`FontIndex`], which
/// uniquely names the styled face including its `wght`/style) plus the exact
/// `(codepoint, run-relative cell)` sequence fed to the shaper. The cells matter:
/// the same codepoints are one cell or several depending on grapheme clustering.
/// Two equal runs shape identically regardless of where they sit on the grid.
#[derive(Clone, PartialEq, Eq, Hash)]
pub(crate) struct RunKey {
    pub index: FontIndex,
    pub clusters: Vec<(char, u32)>,
}

/// Shaped runs by [`RunKey`], in two generations. New and reused runs go into
/// `recent`. When it is full it becomes `old`, and what was still in `old` was
/// not used since, so it is dropped.
#[derive(Default)]
pub(crate) struct RunCache {
    recent: HashMap<RunKey, Arc<[ShapedCell]>>,
    old: HashMap<RunKey, Arc<[ShapedCell]>>,
}

impl RunCache {
    pub fn get(&mut self, key: &RunKey) -> Option<Arc<[ShapedCell]>> {
        if let Some(run) = self.recent.get(key) {
            return Some(run.clone());
        }
        let (key, run) = self.old.remove_entry(key)?;
        self.insert(key, run.clone());
        Some(run)
    }

    pub fn insert(&mut self, key: RunKey, run: Arc<[ShapedCell]>) {
        if self.recent.len() >= GENERATION {
            self.old = std::mem::take(&mut self.recent);
        }
        self.recent.insert(key, run);
    }

    pub fn clear(&mut self) {
        *self = RunCache::default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(n: u32) -> RunKey {
        RunKey {
            index: FontIndex::Sprite,
            clusters: vec![('a', n)],
        }
    }

    #[test]
    fn stays_bounded_and_keeps_runs_in_use() {
        let mut cache = RunCache::default();
        let kept: Arc<[ShapedCell]> = Arc::new([]);
        cache.insert(key(u32::MAX), kept.clone());
        for n in 0..10 * GENERATION as u32 {
            cache.insert(key(n), Arc::new([]));
            let hit = cache.get(&key(u32::MAX)).expect("a run in use stays");
            assert!(Arc::ptr_eq(&hit, &kept));
            assert!(cache.recent.len() + cache.old.len() <= 2 * GENERATION);
        }
        assert!(cache.get(&key(0)).is_none(), "an unused run is dropped");
    }
}
