//! Reference-counted, deduplicating set. Port of `src/terminal/ref_counted_set.zig`.
//!
//! Backing store: an open-addressed hash table (`table: Offset<Id>`, Robin Hood
//! with linear probing) mapping value hashes to item IDs, plus a flat array of
//! `items: Offset<Item>` where each `Item` holds the value, its home bucket,
//! its probe-sequence length (PSL), and a reference count.
//!
//! Used for styles and hyperlinks. ID 0 is reserved ("default"/empty); IDs
//! start at 1. Items whose ref count drops to 0 are kept ("dead",
//! reusable) until their bucket or ID is needed by another insert.
//!
//! Everything is offset-addressed so the backing block relocates freely. The
//! [`SetContext`] supplies `hash`/`eql`/`deleted`; for hyperlinks the context
//! carries page pointers so hashing can chase offsets, and `eql`'s first
//! argument is always the probe value and the second the resident value — this
//! is what makes cross-page (src vs dst base) lookup work.

use super::size::{Offset, OffsetBuf};

/// Behaviors for a [`RefCountedSet`]. Port of the Zig `Context` duck type.
///
/// `base` is the page base the set's items live against (the destination page
/// for hyperlinks). Any additional state (e.g. a hyperlink source page) is
/// carried inside the implementor.
pub trait SetContext<T> {
    /// Hash a value. For offset-carrying values, chase against `base`.
    fn hash(&self, base: *const u8, value: &T) -> u64;

    /// Compare two values. `a` is always a probe value (may live against a
    /// different base carried by the context) and `b` is always a resident
    /// value living against `base`.
    fn eql(&self, base: *const u8, a: &T, b: &T) -> bool;

    /// Optional deletion callback, invoked when an item is finally deleted (or
    /// when a probe value is discarded because an equal one already exists).
    /// Default is a no-op. `base` is the destination page base.
    #[allow(unused_variables)]
    fn deleted(&self, base: *mut u8, value: &T) {}

    /// Whether this context implements a meaningful [`SetContext::deleted`].
    /// Port of Zig's `@hasDecl(Context, "deleted")` — gates the callback so the
    /// no-op default isn't invoked pointlessly. Override to return `true`.
    fn has_deleted() -> bool {
        false
    }
}

/// Errors from [`RefCountedSet::add`] / [`RefCountedSet::add_with_id`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddError {
    /// No room to add a new item; remove items or grow and reinitialize.
    OutOfMemory,
    /// Recovery path if the live count is inconsistent with the stored IDs.
    NeedsRehash,
}

/// Length of the PSL statistics array. A PSL of 31 is a crafted-hash defense
/// tripwire. Port of `psl_stats: [32]Id`.
const PSL_STATS_LEN: usize = 32;

/// The load factor at which the set reports full. Port of `load_factor`.
pub const LOAD_FACTOR: f64 = 0.8125;

/// Per-item metadata. Port of `Item.Metadata`.
#[derive(Clone, Copy)]
#[repr(C)]
struct Metadata<Id> {
    /// The bucket referencing this item. Check the reverse link for membership.
    bucket: Id,
    /// Probe-sequence length between the home bucket and `bucket`.
    psl: Id,
    /// Reference count.
    ref_count: Id,
}

/// A stored item: value plus metadata. Port of `Item`.
///
/// `T` must be `Copy` with a valid all-zero representation (the set memsets the
/// items array to defaults at init and treats zeroed slots as empty).
#[derive(Clone, Copy)]
#[repr(C)]
struct Item<T, Id> {
    value: T,
    meta: Metadata<Id>,
}

/// The memory layout of a set at a given capacity. Port of `Layout`.
#[derive(Debug, Clone, Copy)]
pub struct SetLayout {
    /// Number of item slots (one more than the storable count; ID 0 reserved).
    pub cap: usize,
    /// Table capacity (power of two).
    pub table_cap: usize,
    /// `table_cap - 1`, the probe mask.
    table_mask: usize,
    table_start: usize,
    items_start: usize,
    /// Total backing size in bytes.
    pub total_size: usize,
}

const fn align_forward(v: usize, align: usize) -> usize {
    (v + align - 1) & !(align - 1)
}

/// Trait bound for the ID integer type (u16 for styles and hyperlinks).
pub trait SetId: Copy + Ord {
    const ZERO: Self;
    const ONE: Self;
    const MAX: Self;
    fn from_usize(v: usize) -> Self;
    fn to_usize(self) -> usize;
}

impl SetId for u16 {
    const ZERO: Self = 0;
    const ONE: Self = 1;
    const MAX: Self = u16::MAX;
    #[inline]
    fn from_usize(v: usize) -> Self {
        v as u16
    }
    #[inline]
    fn to_usize(self) -> usize {
        self as usize
    }
}

/// A reference-counted deduplicating set, offset-addressed. Port of
/// `RefCountedSet(T, Id, RefCountInt, Context)`.
///
/// `RefCountInt` is fixed to `Id` here (both styles and hyperlinks use
/// `CellCountInt = u16` for both), matching upstream.
pub struct RefCountedSet<T, Id, C> {
    table: Offset<Id>,
    items: Offset<Item<T, Id>>,
    max_psl: Id,
    psl_stats: [Id; PSL_STATS_LEN],
    living: usize,
    next_id: Id,
    /// Resume the search for a dead ID here once all IDs have been issued.
    free_cursor: Id,
    layout: SetLayout,
    context: C,
}

impl<T, Id, C> RefCountedSet<T, Id, C>
where
    T: Copy + Default,
    Id: SetId,
    C: SetContext<T>,
{
    /// The byte size of one stored `Item`, used by the page layout to size the
    /// hyperlink byte budget (`@sizeOf(hyperlink.Set.Item)` upstream).
    pub fn item_size() -> usize {
        size_of::<Item<T, Id>>()
    }

    /// Mutable access to the context (e.g. to rebind hyperlink page pointers
    /// before an operation). Port of the mutable-context threading in
    /// `addContext`/`lookupContext`.
    pub fn context_mut(&mut self) -> &mut C {
        &mut self.context
    }

    /// Minimum table capacity to store `n` items, accounting for the load
    /// factor and reserved ID 0. Port of `capacityForCount`.
    pub fn capacity_for_count(n: usize) -> usize {
        if n == 0 {
            return 0;
        }
        ((n + 1) as f64 / LOAD_FACTOR).ceil() as usize
    }

    /// Required alignment for the backing buffer's true base.
    pub fn base_align() -> usize {
        align_of::<Item<T, Id>>().max(align_of::<Id>())
    }

    /// Compute the layout for a desired table capacity. Port of `Layout.init`,
    /// T-aware (item alignment known).
    pub fn layout(cap: usize) -> SetLayout {
        Self::layout_for::<T>(cap)
    }

    /// Reserve the upstream item footprint when the native value fits into
    /// a smaller slot. Actual accesses still use a contiguous array of T items.
    pub(super) fn layout_for<Stored>(cap: usize) -> SetLayout {
        const {
            assert!(size_of::<Item<T, Id>>() <= size_of::<Item<Stored, Id>>());
            assert!(align_of::<Item<T, Id>>() <= align_of::<Item<Stored, Id>>());
        }
        assert!(cap <= Id::MAX.to_usize() + 1);

        if cap == 0 {
            return SetLayout {
                cap: 0,
                table_cap: 0,
                table_mask: 0,
                table_start: 0,
                items_start: 0,
                total_size: 0,
            };
        }

        let table_cap = cap.next_power_of_two();
        let items_cap = (LOAD_FACTOR * table_cap as f64) as usize;
        let table_mask = table_cap - 1;

        let table_start = 0;
        let table_end = table_start + table_cap * size_of::<Id>();
        let items_start = align_forward(table_end, align_of::<Item<Stored, Id>>());
        let items_end = items_start + items_cap * size_of::<Item<Stored, Id>>();
        let total_size = items_end;

        SetLayout {
            cap: items_cap,
            table_cap,
            table_mask,
            table_start,
            items_start,
            total_size,
        }
    }

    /// Initialize a set into `base` with the given layout and context. Zeroes
    /// the table and default-initializes the items array. Port of `init`.
    ///
    /// # Safety
    ///
    /// `base.start()` must be `base_align()`-aligned and point at
    /// `l.total_size` writable bytes exclusively owned by this set.
    pub unsafe fn init(base: OffsetBuf, l: SetLayout, context: C) -> Self {
        let table: Offset<Id> = base.member(l.table_start);
        let items: Offset<Item<T, Id>> = base.member(l.items_start);

        // SAFETY: buffer valid per caller contract.
        unsafe {
            let table_ptr = table.ptr(base.base());
            for i in 0..l.table_cap {
                table_ptr.add(i).write(Id::ZERO);
            }
            let items_ptr = items.ptr(base.base());
            for i in 0..l.cap {
                items_ptr.add(i).write(Item {
                    value: T::default(),
                    meta: Metadata {
                        bucket: Id::MAX,
                        psl: Id::ZERO,
                        ref_count: Id::ZERO,
                    },
                });
            }
        }

        Self::from_parts(table, items, l, context)
    }

    /// Build a handle without touching zero-filled page memory.
    ///
    /// # Safety
    ///
    /// Same as [`Self::init`], with zeroed memory and valid all-zero
    /// representations for `T` and `Id`. Unissued IDs are never probed.
    pub unsafe fn init_assume_zeroed(base: OffsetBuf, l: SetLayout, context: C) -> Self {
        Self::from_parts(
            base.member(l.table_start),
            base.member(l.items_start),
            l,
            context,
        )
    }

    fn from_parts(table: Offset<Id>, items: Offset<Item<T, Id>>, l: SetLayout, context: C) -> Self {
        Self {
            table,
            items,
            max_psl: Id::ZERO,
            psl_stats: [Id::ZERO; PSL_STATS_LEN],
            living: 0,
            next_id: Id::ONE,
            free_cursor: Id::ONE,
            layout: l,
            context,
        }
    }

    #[inline]
    unsafe fn table_slice<'a>(&self, base: *mut u8) -> &'a mut [Id] {
        // SAFETY: table region valid per caller contract of the calling method.
        unsafe { std::slice::from_raw_parts_mut(self.table.ptr(base), self.layout.table_cap) }
    }

    #[inline]
    unsafe fn items_slice<'a>(&self, base: *mut u8) -> &'a mut [Item<T, Id>] {
        // SAFETY: items region valid per caller contract of the calling method.
        unsafe { std::slice::from_raw_parts_mut(self.items.ptr(base), self.layout.cap) }
    }

    /// Item slots, including the reserved zero ID on nonempty sets.
    pub fn capacity(&self) -> usize {
        self.layout.cap
    }

    /// Number of non-dead items. Port of `count`.
    pub fn count(&self) -> usize {
        self.living
    }

    /// Add `value`, deduplicating and incrementing its ref count. Returns the
    /// item's ID. Port of `add`.
    ///
    /// # Safety
    ///
    /// `base` must be the true base this set was initialized against.
    pub unsafe fn add(&mut self, base: *mut u8, value: T) -> Result<Id, AddError> {
        // SAFETY: per caller contract.
        unsafe {
            // Trim dead items off the end of the ID space.
            while self.next_id > Id::ONE
                && self.items_slice(base)[self.next_id.to_usize() - 1]
                    .meta
                    .ref_count
                    == Id::ZERO
            {
                self.next_id = Id::from_usize(self.next_id.to_usize() - 1);
                self.delete_item(base, self.next_id);
            }

            // Already present: bump ref count and return.
            if let Some(id) = self.lookup(base, &value) {
                if C::has_deleted() {
                    self.context.deleted(base, &value);
                }
                self.items_slice(base)[id.to_usize()].meta.ref_count = Id::from_usize(
                    self.items_slice(base)[id.to_usize()]
                        .meta
                        .ref_count
                        .to_usize()
                        + 1,
                );
                return Ok(id);
            }

            // Crafted-hash defense: about to insert with a full PSL tail.
            if self.psl_stats[PSL_STATS_LEN - 1] > Id::ZERO {
                return Err(AddError::OutOfMemory);
            }

            // Match Zig's integer truncation even for tiny sets. When fewer
            // than 10% of IDs are dead, grow rather than churn at capacity.
            let candidate = if self.next_id.to_usize() >= self.layout.cap {
                if self.living >= (self.layout.cap as f64 * 0.9) as usize {
                    return Err(AddError::OutOfMemory);
                }
                let Some(id) = self.reclaim_dead_id(base) else {
                    debug_assert!(false, "live count does not match issued IDs");
                    return Err(AddError::NeedsRehash);
                };
                id
            } else {
                self.next_id
            };

            let id = self.insert(base, value, candidate);
            let idx = id.to_usize();
            self.items_slice(base)[idx].meta.ref_count =
                Id::from_usize(self.items_slice(base)[idx].meta.ref_count.to_usize() + 1);
            debug_assert!(self.items_slice(base)[idx].meta.ref_count == Id::ONE);
            self.living += 1;

            if id == self.next_id {
                self.next_id = Id::from_usize(self.next_id.to_usize() + 1);
            } else if candidate != self.next_id && id != candidate {
                // Insertion preferred a smaller dead ID in the probe chain.
                self.free_cursor = candidate;
            }
            Ok(id)
        }
    }

    /// Add `value`, reusing `id` if possible. Returns `None` if the provided
    /// ID was used, else `Some(actual_id)`. Port of `addWithId`.
    ///
    /// # Safety
    ///
    /// Same base contract as [`RefCountedSet::add`].
    pub unsafe fn add_with_id(
        &mut self,
        base: *mut u8,
        value: T,
        id: Id,
    ) -> Result<Option<Id>, AddError> {
        // SAFETY: per caller contract.
        unsafe {
            debug_assert!(id > Id::ZERO);

            if id < self.next_id {
                let idx = id.to_usize();
                let ref0 = self.items_slice(base)[idx].meta.ref_count == Id::ZERO;
                if ref0 {
                    if let Some(existing) = self.lookup(base, &value) {
                        if C::has_deleted() {
                            self.context.deleted(base, &value);
                        }
                        self.use_id(base, existing);
                        return Ok(Some(existing));
                    }
                    if self.psl_stats[PSL_STATS_LEN - 1] > Id::ZERO {
                        return Err(AddError::OutOfMemory);
                    }
                    self.delete_item(base, id);
                    let added_id = self.insert(base, value, id);
                    let aidx = added_id.to_usize();
                    self.items_slice(base)[aidx].meta.ref_count =
                        Id::from_usize(self.items_slice(base)[aidx].meta.ref_count.to_usize() + 1);
                    self.living += 1;
                    return Ok(if added_id == id { None } else { Some(added_id) });
                } else {
                    let resident = self.items_slice(base)[idx].value;
                    if self.context.eql(base, &value, &resident) {
                        if C::has_deleted() {
                            self.context.deleted(base, &value);
                        }
                        self.items_slice(base)[idx].meta.ref_count = Id::from_usize(
                            self.items_slice(base)[idx].meta.ref_count.to_usize() + 1,
                        );
                        return Ok(None);
                    }
                }
            }

            self.add(base, value).map(Some)
        }
    }

    /// Increment an item's ref count. Port of `use`.
    ///
    /// # Safety
    ///
    /// `0 < id < layout.cap`; the item's ref count must be > 0.
    pub unsafe fn use_id(&self, base: *mut u8, id: Id) {
        debug_assert!(id > Id::ZERO && id.to_usize() < self.layout.cap);
        // SAFETY: per caller contract.
        unsafe {
            let item = &mut self.items_slice(base)[id.to_usize()];
            debug_assert!(item.meta.ref_count > Id::ZERO);
            item.meta.ref_count = Id::from_usize(item.meta.ref_count.to_usize() + 1);
        }
    }

    /// Increment an item's ref count by `n`. Port of `useMultiple`.
    ///
    /// # Safety
    ///
    /// Same as [`RefCountedSet::use_id`].
    pub unsafe fn use_multiple(&self, base: *mut u8, id: Id, n: Id) {
        debug_assert!(id > Id::ZERO && id.to_usize() < self.layout.cap);
        // SAFETY: per caller contract.
        unsafe {
            let item = &mut self.items_slice(base)[id.to_usize()];
            debug_assert!(item.meta.ref_count > Id::ZERO);
            item.meta.ref_count = Id::from_usize(item.meta.ref_count.to_usize() + n.to_usize());
        }
    }

    /// Get a pointer to an item's value without changing its ref count. Port of
    /// `get`.
    ///
    /// # Safety
    ///
    /// `0 < id < layout.cap`; the item's ref count must be > 0.
    pub unsafe fn get(&self, base: *mut u8, id: Id) -> *mut T {
        debug_assert!(id > Id::ZERO && id.to_usize() < self.layout.cap);
        // SAFETY: per caller contract.
        unsafe {
            let item = &mut self.items_slice(base)[id.to_usize()];
            debug_assert!(item.meta.ref_count > Id::ZERO);
            &mut item.value as *mut T
        }
    }

    /// Get a copy of an item's ref count. Port of `refCount`.
    ///
    /// # Safety
    ///
    /// `0 < id < layout.cap`.
    pub unsafe fn ref_count(&self, base: *mut u8, id: Id) -> Id {
        debug_assert!(id > Id::ZERO && id.to_usize() < self.layout.cap);
        // SAFETY: per caller contract.
        unsafe { self.items_slice(base)[id.to_usize()].meta.ref_count }
    }

    /// Release one reference to an item. Port of `release`.
    ///
    /// # Safety
    ///
    /// `0 < id < layout.cap`; the item's ref count must be > 0.
    pub unsafe fn release(&mut self, base: *mut u8, id: Id) {
        debug_assert!(id > Id::ZERO && id.to_usize() < self.layout.cap);
        // SAFETY: per caller contract.
        unsafe {
            let item = &mut self.items_slice(base)[id.to_usize()];
            debug_assert!(item.meta.ref_count > Id::ZERO);
            item.meta.ref_count = Id::from_usize(item.meta.ref_count.to_usize() - 1);
            if item.meta.ref_count == Id::ZERO {
                self.living -= 1;
            }
        }
    }

    /// Release `n` references to an item. Port of `releaseMultiple`.
    ///
    /// # Safety
    ///
    /// `0 < id < layout.cap`; the item's ref count must be >= `n` > 0.
    pub unsafe fn release_multiple(&mut self, base: *mut u8, id: Id, n: Id) {
        debug_assert!(id > Id::ZERO && id.to_usize() < self.layout.cap);
        assert!(n > Id::ZERO);
        // SAFETY: per caller contract.
        unsafe {
            let item = &mut self.items_slice(base)[id.to_usize()];
            debug_assert!(item.meta.ref_count >= n);
            item.meta.ref_count = Id::from_usize(item.meta.ref_count.to_usize() - n.to_usize());
            if item.meta.ref_count == Id::ZERO {
                self.living -= 1;
            }
        }
    }

    /// Find `value` in the table, returning its ID (never matches dead items).
    /// Port of `lookup`.
    ///
    /// # Safety
    ///
    /// Same base contract as [`RefCountedSet::add`].
    pub unsafe fn lookup(&self, base: *mut u8, value: &T) -> Option<Id> {
        // A zero-capacity set (a valid special case of `layout(0)`, produced
        // for pages with no styled/hyperlinked cells — see
        // `Page::exact_row_capacity`) contains nothing and has a zero-size
        // table, so it can't be probed: `table[0]` would index a zero-length
        // slice (a bounds panic here; an OOB read in upstream Zig). Return
        // `None` without touching the table. `add` looks up before inserting
        // and then correctly returns `OutOfMemory` for a zero-capacity set.
        // Port of upstream `e44f5cb0f`.
        if self.layout.table_cap == 0 {
            return None;
        }
        // SAFETY: per caller contract.
        unsafe {
            let table = self.table_slice(base);
            let items = self.items_slice(base);
            let hash = self.context.hash(base, value);
            let mask = self.layout.table_mask as u64;

            for i in 0..=self.max_psl.to_usize() {
                let p = ((hash.wrapping_add(i as u64)) & mask) as usize;
                let id = table[p];
                if id == Id::ZERO {
                    return None;
                }
                let item = &items[id.to_usize()];
                if item.meta.psl.to_usize() < i {
                    return None;
                }
                if item.meta.psl.to_usize() == i
                    && item.meta.ref_count > Id::ZERO
                    && self.context.eql(base, value, &item.value)
                {
                    return Some(id);
                }
            }
            None
        }
    }

    /// Visit live entries in ascending ID order.
    ///
    /// # Safety
    ///
    /// The set's backing memory must remain valid and unmodified until the
    /// iterator is dropped.
    pub unsafe fn iter(&self, base: *mut u8) -> impl Iterator<Item = (Id, T)> + '_ {
        // SAFETY: only issued IDs are read, and the caller keeps them stable.
        let items = unsafe { self.items.ptr(base) };
        (1..self.next_id.to_usize()).filter_map(move |idx| {
            let item = unsafe { &*items.add(idx) };
            (item.meta.ref_count != Id::ZERO).then_some((Id::from_usize(idx), item.value))
        })
    }

    /// Search once around the issued IDs, resuming after the last hit.
    unsafe fn reclaim_dead_id(&mut self, base: *mut u8) -> Option<Id> {
        let mut idx = self.free_cursor.to_usize();
        for _ in 1..self.next_id.to_usize() {
            if idx >= self.next_id.to_usize() {
                idx = 1;
            }
            // SAFETY: idx is an issued ID and the set has exclusive access.
            unsafe {
                if self.items_slice(base)[idx].meta.ref_count == Id::ZERO {
                    let id = Id::from_usize(idx);
                    self.delete_item(base, id);
                    self.free_cursor = Id::from_usize(idx + 1);
                    return Some(id);
                }
            }
            idx += 1;
        }
        None
    }

    /// Delete an item, removing it from the table and freeing its ID via
    /// backward-shift deletion. Port of `deleteItem`.
    unsafe fn delete_item(&mut self, base: *mut u8, id: Id) {
        // SAFETY: per caller contract of the calling method.
        unsafe {
            let table = self.table_slice(base);
            let items = self.items_slice(base);

            let item = items[id.to_usize()];
            // A reaped ID's default bucket (Id::MAX) can be a real bucket.
            if table.get(item.meta.bucket.to_usize()) != Some(&id) {
                debug_assert!(item.meta.bucket == Id::MAX);
                return;
            }

            if C::has_deleted() {
                self.context.deleted(base, &item.value);
            }

            self.psl_stats[item.meta.psl.to_usize()] =
                Id::from_usize(self.psl_stats[item.meta.psl.to_usize()].to_usize() - 1);
            table[item.meta.bucket.to_usize()] = Id::ZERO;
            items[id.to_usize()] = Item {
                value: T::default(),
                meta: Metadata {
                    bucket: Id::MAX,
                    psl: Id::ZERO,
                    ref_count: Id::ZERO,
                },
            };

            let mask = self.layout.table_mask;
            let mut p = item.meta.bucket.to_usize();
            let mut n = (p.wrapping_add(1)) & mask;

            while table[n] != Id::ZERO && items[table[n].to_usize()].meta.psl > Id::ZERO {
                let tn = table[n].to_usize();
                items[tn].meta.bucket = Id::from_usize(p);
                self.psl_stats[items[tn].meta.psl.to_usize()] =
                    Id::from_usize(self.psl_stats[items[tn].meta.psl.to_usize()].to_usize() - 1);
                items[tn].meta.psl = Id::from_usize(items[tn].meta.psl.to_usize() - 1);
                self.psl_stats[items[tn].meta.psl.to_usize()] =
                    Id::from_usize(self.psl_stats[items[tn].meta.psl.to_usize()].to_usize() + 1);
                table[p] = table[n];
                p = n;
                n = (p.wrapping_add(1)) & mask;
            }

            while self.max_psl > Id::ZERO && self.psl_stats[self.max_psl.to_usize()] == Id::ZERO {
                self.max_psl = Id::from_usize(self.max_psl.to_usize() - 1);
            }

            table[p] = Id::ZERO;
        }
    }

    /// Insert `value` with `new_id`, Robin-Hood style, possibly reusing a
    /// dead item's (smaller) ID. Returns the chosen ID. Port of `insert`.
    unsafe fn insert(&mut self, base: *mut u8, value: T, new_id: Id) -> Id {
        // SAFETY: per caller contract of the calling method.
        unsafe {
            debug_assert!(self.lookup(base, &value).is_none());

            let table = self.table_slice(base);
            let items = self.items_slice(base);

            let hash = self.context.hash(base, &value);
            let mask = self.layout.table_mask;

            // The item currently "held" as we probe. We track its fields
            // locally and only commit to `items` at the end (for new items) or
            // in place (for swapped resident items).
            let mut new_item: Item<T, Id> = Item {
                value,
                meta: Metadata {
                    bucket: Id::MAX,
                    psl: Id::ZERO,
                    ref_count: Id::ZERO,
                },
            };

            let mut held_id = new_id;
            let mut held_is_new = true; // held item is `new_item`, not in `items`
            let mut chosen_id = new_id;

            let mut i: usize = 0;
            while i < self.layout.table_cap - 1 {
                let p = ((hash.wrapping_add(i as u64)) & mask as u64) as usize;
                let id = table[p];

                // Helper closures can't borrow `items` mutably twice, so inline.
                if id == Id::ZERO {
                    table[p] = held_id;
                    if held_is_new {
                        new_item.meta.bucket = Id::from_usize(p);
                        self.psl_stats[new_item.meta.psl.to_usize()] = Id::from_usize(
                            self.psl_stats[new_item.meta.psl.to_usize()].to_usize() + 1,
                        );
                        self.max_psl = self.max_psl.max(new_item.meta.psl);
                    } else {
                        items[held_id.to_usize()].meta.bucket = Id::from_usize(p);
                        let hp = items[held_id.to_usize()].meta.psl.to_usize();
                        self.psl_stats[hp] = Id::from_usize(self.psl_stats[hp].to_usize() + 1);
                        self.max_psl = self.max_psl.max(items[held_id.to_usize()].meta.psl);
                    }
                    break;
                }

                // A shorter probe here would hide later members of the chain.
                let held_psl = if held_is_new {
                    new_item.meta.psl
                } else {
                    items[held_id.to_usize()].meta.psl
                };
                if items[id.to_usize()].meta.ref_count == Id::ZERO
                    && items[id.to_usize()].meta.psl <= held_psl
                {
                    // Reap the dead item, reuse its bucket for our held item.
                    if C::has_deleted() {
                        let dead_val = items[id.to_usize()].value;
                        self.context.deleted(base, &dead_val);
                    }
                    let dead_psl = items[id.to_usize()].meta.psl.to_usize();
                    self.psl_stats[dead_psl] =
                        Id::from_usize(self.psl_stats[dead_psl].to_usize() - 1);
                    items[id.to_usize()] = Item {
                        value: T::default(),
                        meta: Metadata {
                            bucket: Id::MAX,
                            psl: Id::ZERO,
                            ref_count: Id::ZERO,
                        },
                    };

                    if id < new_id {
                        chosen_id = id;
                    }

                    table[p] = held_id;
                    if held_is_new {
                        new_item.meta.bucket = Id::from_usize(p);
                        self.psl_stats[new_item.meta.psl.to_usize()] = Id::from_usize(
                            self.psl_stats[new_item.meta.psl.to_usize()].to_usize() + 1,
                        );
                        self.max_psl = self.max_psl.max(new_item.meta.psl);
                    } else {
                        items[held_id.to_usize()].meta.bucket = Id::from_usize(p);
                        let hp = items[held_id.to_usize()].meta.psl.to_usize();
                        self.psl_stats[hp] = Id::from_usize(self.psl_stats[hp].to_usize() + 1);
                        self.max_psl = self.max_psl.max(items[held_id.to_usize()].meta.psl);
                    }
                    break;
                }

                // Robin Hood: swap if resident is "richer" (lower PSL, or equal
                // PSL and lower ref count).
                let held_ref = if held_is_new {
                    new_item.meta.ref_count
                } else {
                    items[held_id.to_usize()].meta.ref_count
                };
                let resident_psl = items[id.to_usize()].meta.psl;
                let resident_ref = items[id.to_usize()].meta.ref_count;

                if resident_psl < held_psl || (resident_psl == held_psl && resident_ref < held_ref)
                {
                    // Place held item in the bucket.
                    table[p] = held_id;
                    if held_is_new {
                        new_item.meta.bucket = Id::from_usize(p);
                        self.psl_stats[new_item.meta.psl.to_usize()] = Id::from_usize(
                            self.psl_stats[new_item.meta.psl.to_usize()].to_usize() + 1,
                        );
                        self.max_psl = self.max_psl.max(new_item.meta.psl);
                    } else {
                        items[held_id.to_usize()].meta.bucket = Id::from_usize(p);
                        let hp = items[held_id.to_usize()].meta.psl.to_usize();
                        self.psl_stats[hp] = Id::from_usize(self.psl_stats[hp].to_usize() + 1);
                        self.max_psl = self.max_psl.max(items[held_id.to_usize()].meta.psl);
                    }

                    // Pick up the resident item (now the held item).
                    held_id = id;
                    held_is_new = false;
                    let rp = items[id.to_usize()].meta.psl.to_usize();
                    self.psl_stats[rp] = Id::from_usize(self.psl_stats[rp].to_usize() - 1);
                }

                // Advance our held item's PSL.
                if held_is_new {
                    new_item.meta.psl = Id::from_usize(new_item.meta.psl.to_usize() + 1);
                } else {
                    items[held_id.to_usize()].meta.psl =
                        Id::from_usize(items[held_id.to_usize()].meta.psl.to_usize() + 1);
                }

                i += 1;
            }

            // Commit the new item's chosen bucket/ID.
            table[new_item.meta.bucket.to_usize()] = chosen_id;
            items[chosen_id.to_usize()] = new_item;

            chosen_id
        }
    }
}

impl<T: Copy, C> RefCountedSet<T, u16, C> {
    /// Copy the offset bookkeeping for a second backing with the same layout.
    pub(super) fn with_context(&self, context: C) -> Self {
        Self { context, ..*self }
    }

    /// # Safety
    /// Both bases must have this layout. The destination is a raw scratch
    /// copy. Rewrite each slot including tail padding and inactive payloads.
    pub(super) unsafe fn normalize(&self, src: *mut u8, dst: *mut u8, write: impl Fn(&T, *mut u8)) {
        for i in 0..self.layout.cap {
            unsafe {
                let item = &*self.items.ptr(src).add(i);
                let out = self.items.ptr(dst).add(i);
                out.write_bytes(0, 1);
                (&raw mut (*out).meta).write(item.meta);
                write(&item.value, out.cast());
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Identity;
    impl SetContext<u32> for Identity {
        fn hash(&self, _: *const u8, value: &u32) -> u64 {
            u64::from(*value)
        }
        fn eql(&self, _: *const u8, a: &u32, b: &u32) -> bool {
            a == b
        }
    }
    type Set = RefCountedSet<u32, u16, Identity>;

    fn with_set(cap: usize, f: impl FnOnce(&mut Set, *mut u8)) {
        let layout = Set::layout(cap);
        let mut backing = vec![0u32; layout.total_size.div_ceil(4)];
        let base = backing.as_mut_ptr().cast();
        // SAFETY: u32 alignment suffices for the u16 table and u32 items.
        let mut set = unsafe { Set::init_assume_zeroed(OffsetBuf::new(base), layout, Identity) };
        f(&mut set, base);
    }

    #[test]
    fn zero_capacity_lookup_and_add() {
        with_set(0, |set, base| unsafe {
            assert_eq!(set.lookup(base, &1), None);
            assert_eq!(set.add(base, 1), Err(AddError::OutOfMemory));
            assert_eq!(set.iter(base).next(), None);
        });
    }

    #[test]
    fn add_with_dead_id_deduplicates_without_inflating_count() {
        with_set(8, |set, base| unsafe {
            let live = set.add(base, 11).unwrap();
            let dead = set.add(base, 22).unwrap();
            set.add(base, 33).unwrap();
            set.release(base, dead);
            assert_eq!(set.add_with_id(base, 11, dead), Ok(Some(live)));
            assert_eq!(set.ref_count(base, live), 2);
            assert_eq!(set.count(), 2);
            assert_eq!(set.iter(base).count(), set.count());
            assert_eq!(set.add_with_id(base, 44, dead), Ok(None));
            assert_eq!(set.ref_count(base, dead), 1);
            assert_eq!(set.count(), 3);
        });
    }

    #[test]
    fn iterator_visits_live_entries_in_id_order() {
        with_set(8, |set, base| unsafe {
            let first = set.add(base, 11).unwrap();
            let dead = set.add(base, 22).unwrap();
            let last = set.add(base, 33).unwrap();
            set.add(base, 11).unwrap();
            set.release(base, dead);
            assert!(set.iter(base).eq([(first, 11), (last, 33)]));
        });
    }

    #[test]
    fn reclaims_dead_ids_in_place() {
        for cap in [3, 5, 16] {
            with_set(cap, |set, base| unsafe {
                let n = set.capacity() - 1;
                let ids: Vec<_> = (0..n)
                    .map(|i| set.add(base, 1000 + i as u32).unwrap())
                    .collect();
                assert_eq!(set.add(base, 5000), Err(AddError::OutOfMemory));
                let mut reused: Vec<_> = ids.iter().step_by(2).copied().collect();
                let threshold = (set.capacity() as f64 * 0.9) as usize;
                for round in 0..200 {
                    for id in reused.drain(..) {
                        set.release(base, id);
                    }
                    let start = 100_000 + round * 1000;
                    for j in 0..threshold - n / 2 {
                        reused.push(set.add(base, start + j as u32).unwrap());
                    }
                    assert_eq!(set.count(), threshold);
                    assert_eq!(set.add(base, 9000), Err(AddError::OutOfMemory));
                    assert_eq!(set.next_id as usize, set.capacity());
                    for (j, &id) in reused.iter().enumerate() {
                        assert_eq!(set.lookup(base, &(start + j as u32)), Some(id));
                        assert_eq!(set.ref_count(base, id), 1);
                        assert!(!reused[..j].contains(&id));
                    }
                }
                for i in (1..n).step_by(2) {
                    assert_eq!(set.lookup(base, &(1000 + i as u32)), Some(ids[i]));
                    assert_eq!(set.ref_count(base, ids[i]), 1);
                }
            });
        }
    }

    #[test]
    fn reaping_preserves_longer_probe_chains() {
        with_set(8, |set, base| unsafe {
            let a = set.add(base, 8).unwrap();
            let b = set.add(base, 16).unwrap();
            let c = set.add(base, 24).unwrap();
            set.release(base, b);
            // Bucket 1 is dead but still part of c's probe sequence.
            let d = set.add(base, 1).unwrap();
            assert_eq!(set.lookup(base, &8), Some(a));
            assert_eq!(set.lookup(base, &24), Some(c));
            assert_eq!(set.lookup(base, &1), Some(d));
            assert_eq!(set.add(base, 24), Ok(c));
            assert_eq!(set.ref_count(base, c), 2);
            assert_eq!(set.count(), 3);
        });
    }

    #[test]
    fn trimming_reaped_id_preserves_last_bucket() {
        with_set(u16::MAX as usize, |set, base| unsafe {
            let last = set.add(base, 65535).unwrap();
            let a = set.add(base, 10).unwrap();
            let b = set.add(base, 20).unwrap();
            set.release(base, a);
            set.release(base, b);
            assert_eq!(set.add_with_id(base, 20 + 65536, a), Ok(None));
            // b is out of the table, its default bucket belongs to last.
            assert_eq!(set.add(base, 30), Ok(b));
            assert_eq!(set.lookup(base, &65535), Some(last));
            assert_eq!(set.lookup(base, &(20 + 65536)), Some(a));
            assert_eq!(set.lookup(base, &30), Some(b));
            assert_eq!(set.count(), 3);
        });
    }

    #[test]
    fn reclaiming_reaped_id_preserves_last_bucket() {
        with_set(u16::MAX as usize, |set, base| unsafe {
            let n = set.capacity() as u16 - 1;
            let offset = u32::from(u16::MAX - n);
            for id in 1..=n {
                assert_eq!(set.add(base, u32::from(id) + offset), Ok(id));
            }
            for id in 1..=n / 8 {
                set.release(base, id);
            }
            // Inserting into ID 2's bucket with ID 1 leaves ID 2 detached.
            assert_eq!(set.add(base, offset + 2 + 65536), Ok(1));
            assert_eq!(set.add(base, 5), Ok(2));
            assert_eq!(set.lookup(base, &65535), Some(n));
            assert_eq!(set.lookup(base, &(offset + 2 + 65536)), Some(1));
            assert_eq!(set.lookup(base, &5), Some(2));
            assert_eq!(set.count(), usize::from(n - n / 8 + 2));
        });
    }

    #[test]
    fn reclaim_prefers_id_passed_over_by_insert() {
        with_set(16, |set, base| unsafe {
            for id in 1..set.capacity() {
                assert_eq!(set.add(base, id as u32), Ok(id as u16));
            }
            set.release(base, 9);
            set.release(base, 10);
            assert_eq!(set.add(base, 13), Ok(9));
            set.release(base, 3);
            assert_eq!(set.add(base, 3 + 16), Ok(3));
            set.release(base, 5);
            assert_eq!(set.add(base, 14), Ok(10));
            assert_eq!(set.lookup(base, &13), Some(9));
            assert_eq!(set.lookup(base, &19), Some(3));
            assert_eq!(set.lookup(base, &14), Some(10));
            assert_eq!(set.lookup(base, &5), None);
            assert_eq!(set.count(), set.capacity() - 2);
        });
    }
}
