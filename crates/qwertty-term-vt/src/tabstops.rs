//! Tabstop tracking as a bitset. Port of `src/terminal/Tabstops.zig`.
//!
//! A preallocated segment covers almost every real terminal width, and a
//! dynamically allocated one is used only for screens wider than that.
//!
//! Zig's `resize` can fail and must then leave `cols` unchanged. A failed
//! allocation aborts the process here, so that path has no equivalent.

/// The type that holds one unit of tab stops. Port of `Unit`.
type Unit = u8;
const UNIT_BITS: usize = Unit::BITS as usize;

/// The number of columns that need no dynamic allocation. Port of
/// `prealloc_columns`.
const PREALLOC_COLUMNS: usize = 512;
const PREALLOC_COUNT: usize = PREALLOC_COLUMNS / UNIT_BITS;

/// The locations of tabstops. Port of `Tabstops`. Columns are 0-indexed.
#[derive(Debug, Clone)]
pub struct Tabstops {
    /// The number of columns this manages. Changed by [`Tabstops::resize`].
    cols: usize,
    prealloc_stops: [Unit; PREALLOC_COUNT],
    /// Stops from `PREALLOC_COLUMNS` on.
    dynamic_stops: Vec<Unit>,
}

impl Default for Tabstops {
    fn default() -> Self {
        Self {
            cols: 0,
            prealloc_stops: [0; PREALLOC_COUNT],
            dynamic_stops: Vec::new(),
        }
    }
}

impl Tabstops {
    /// Tabstops for `cols` columns, one every `interval` columns. Port of
    /// `init`.
    pub fn new(cols: usize, interval: usize) -> Self {
        let mut res = Self::default();
        res.resize(cols);
        res.reset(interval);
        res
    }

    /// The unit that holds `col`.
    fn unit_mut(&mut self, col: usize) -> &mut Unit {
        let i = col / UNIT_BITS;
        if i < PREALLOC_COUNT {
            &mut self.prealloc_stops[i]
        } else {
            &mut self.dynamic_stops[i - PREALLOC_COUNT]
        }
    }

    /// Set the tabstop at a column. Port of `set`.
    pub fn set(&mut self, col: usize) {
        *self.unit_mut(col) |= 1 << (col % UNIT_BITS);
    }

    /// Unset the tabstop at a column, if there is one. Port of `unset`.
    pub fn unset(&mut self, col: usize) {
        *self.unit_mut(col) &= !(1 << (col % UNIT_BITS));
    }

    /// Whether there is a tabstop at a column. Port of `get`.
    pub fn get(&self, col: usize) -> bool {
        let i = col / UNIT_BITS;
        let unit = if i < PREALLOC_COUNT {
            self.prealloc_stops[i]
        } else {
            self.dynamic_stops[i - PREALLOC_COUNT]
        };
        unit & (1 << (col % UNIT_BITS)) != 0
    }

    /// Resize this to support up to `cols` columns. Port of `resize`.
    ///
    /// This sets no tabstops in the new columns. A caller that wants them calls
    /// [`Tabstops::reset`].
    pub fn resize(&mut self, cols: usize) {
        let count = cols.saturating_sub(PREALLOC_COLUMNS).div_ceil(UNIT_BITS);
        if count > self.dynamic_stops.len() {
            self.dynamic_stops.resize(count, 0);
        }
        self.cols = cols;
    }

    /// The most columns this can support without another allocation. Port of
    /// `capacity`.
    pub fn capacity(&self) -> usize {
        (PREALLOC_COUNT + self.dynamic_stops.len()) * UNIT_BITS
    }

    /// Unset all tabstops, then set one at each multiple of `interval`. An
    /// interval of 0 sets none. Port of `reset`.
    pub fn reset(&mut self, interval: usize) {
        self.prealloc_stops.fill(0);
        self.dynamic_stops.fill(0);
        if interval == 0 || self.cols <= 1 {
            return;
        }
        for i in (interval..self.cols - 1).step_by(interval) {
            self.set(i);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Port of Tabstops.zig "Tabstops: basic".
    #[test]
    fn basic() {
        let mut t = Tabstops::default();

        assert!(!t.get(4));
        t.set(4);
        assert!(t.get(4));
        assert!(!t.get(3));

        t.reset(0);
        assert!(!t.get(4));

        t.set(4);
        assert!(t.get(4));
        t.unset(4);
        assert!(!t.get(4));

        // Unsetting a column with no tabstop does nothing.
        t.unset(4);
        assert!(!t.get(4));
    }

    // Port of Tabstops.zig "Tabstops: dynamic allocations".
    #[test]
    fn dynamic_allocations() {
        let mut t = Tabstops::default();

        // Growing by less than one unit rounds up.
        let cap = t.capacity();
        t.resize(cap + 5);
        assert_eq!(cap + UNIT_BITS, t.capacity());

        // Set something that was out of range of the first.
        t.set(cap + 4);
        assert!(t.get(cap + 4));
        assert!(!t.get(cap + 3));

        // Unsetting a column with no tabstop does nothing.
        t.unset(cap + 3);
        assert!(!t.get(cap + 3));

        // Growing again keeps the stops and clears the new unit.
        t.resize(cap + UNIT_BITS + 1);
        assert!(t.get(cap + 4));
        assert!(!t.get(cap + UNIT_BITS));

        // The preallocated part still works.
        assert!(!t.get(5));
    }

    // Port of Tabstops.zig "Tabstops: interval".
    #[test]
    fn interval() {
        let t = Tabstops::new(80, 4);
        assert!(!t.get(0));
        assert!(t.get(4));
        assert!(!t.get(5));
        assert!(t.get(8));
    }

    // Port of Tabstops.zig "Tabstops: count on 80".
    // https://superuser.com/questions/710019/why-there-are-11-tabstops-on-a-80-column-console
    #[test]
    fn count_on_80() {
        let t = Tabstops::new(80, 8);

        let count = (0..80).filter(|&i| t.get(i)).count();
        assert_eq!(count, 9);
    }

    // Port of Tabstops.zig "Tabstops: interval with zero columns".
    #[test]
    fn interval_with_zero_columns() {
        assert_eq!(Tabstops::new(0, 8).cols, 0);
    }

    // "Tabstops: resize alloc failure preserves state" has no equivalent (see
    // the module docs). This checks that a resize within the capacity keeps
    // the stops.
    #[test]
    fn resize_within_capacity_preserves_cols_and_stops() {
        let mut t = Tabstops::new(80, 8);
        let original_cols = t.cols;
        assert!(t.get(8));

        // A resize to a smaller or equal column count must not perturb
        // existing tabstops or grow allocations.
        t.resize(PREALLOC_COLUMNS);
        assert_eq!(t.cols, PREALLOC_COLUMNS);
        assert!(t.get(8));

        // Restore and confirm the original value round-trips.
        t.resize(original_cols);
        assert_eq!(t.cols, original_cols);
    }
}
