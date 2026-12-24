//! Hyperlink data model. Port of the data-model parts of `src/terminal/hyperlink.zig`.
//!
//! Only the in-page representation is ported here (the `Hyperlink` heap form,
//! the offset-based [`PageEntry`], the cell->id [`Map`] type, and the
//! ref-counted [`HyperlinkSet`]). The screen/OSC8 plumbing that *produces*
//! hyperlinks lives in later chunks.
//!
//! A [`PageEntry`]'s strings (URI, explicit ID) live in the owning page's
//! string allocator; hashing/eql chase those offsets against a page base, and
//! the set context carries page pointers so a probe value's strings (in a
//! source page) can be compared against resident values (in the destination
//! page). This is what makes cross-page dedup work during `clone_from`.

use super::bitmap::BitmapAllocator;
use super::hash::Wyhash;
use super::offset_map::OffsetHashMap;
use super::ref_set::{RefCountedSet, SetContext};
use super::size::{HyperlinkCountInt, Offset, OffsetInt, OffsetSlice};
use super::{Cell, OutOfMemory};

/// The page's string allocator type (32-byte chunks). Kept in sync with
/// `page_impl::StringAlloc`. Declared here so the hyperlink context can free
/// strings through a pointer to the *field* (disjoint from the hyperlink set),
/// avoiding a self-aliasing `*mut Page` that Stacked Borrows rejects.
pub(crate) type StringAlloc = BitmapAllocator<32>;

/// The unique identifier for a hyperlink. Port of `hyperlink.zig` `Id`.
pub type Id = HyperlinkCountInt;

/// The cell-offset -> hyperlink-id map. Port of `hyperlink.zig` `Map`.
///
/// Capped at an 80% load factor: OSC 8 churn removes+reinserts entries as cells
/// are rewritten, so reserving probe headroom keeps missing-key lookups bounded
/// (upstream `7e14347c1`). The grapheme map stays at 100% (its default).
pub type Map = OffsetHashMap<Offset<Cell>, Id, 80>;

/// A hyperlink ID as stored in a [`PageEntry`]. Port of `PageEntry.Id`.
#[derive(Clone, Copy)]
#[repr(u8)]
pub enum EntryId {
    /// An explicit OSC8 `id=` string, stored in the page's string allocator.
    Explicit(OffsetSlice<u8>),
    /// An auto-generated implicit ID (a counter value).
    Implicit(OffsetInt),
}

/// An owned, page-independent identity for a cell's hyperlink: the [`EntryId`]
/// resolved to plain bytes plus the URI. Two cells belong to the *same*
/// hyperlink iff their `LinkKey`s are equal — mirroring [`PageEntry::eql`]
/// (implicit compared by counter, explicit by id string, both plus the URI),
/// but comparable across pages without juggling page bases. Produced by
/// `Page::hyperlink_key`; carried through the snapshot so a renderer can match
/// the cells of a hovered link (R7).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LinkKey {
    /// An implicit link: the per-page counter value + the URI bytes.
    Implicit(OffsetInt, Vec<u8>),
    /// An explicit link: the `id=` string bytes + the URI bytes.
    Explicit(Vec<u8>, Vec<u8>),
}

/// A hyperlink committed to page memory. Port of `hyperlink.zig` `PageEntry`.
///
/// The strings (`uri`, explicit `id`) are offset slices into the owning page's
/// string allocator.
#[derive(Clone, Copy)]
pub struct PageEntry {
    pub id: EntryId,
    pub uri: OffsetSlice<u8>,
}

impl Default for PageEntry {
    fn default() -> Self {
        Self {
            id: EntryId::Implicit(0),
            uri: OffsetSlice::default(),
        }
    }
}

/// The bytes, then their length. Port of `PageEntry.hashBytes`.
fn hash_slice(hasher: &mut Wyhash, bytes: &[u8]) {
    hasher.update(bytes);
    hasher.update(&(bytes.len() as u64).to_le_bytes());
}

impl PageEntry {
    /// Hash the entry, chasing string offsets against `base`. Port of
    /// `PageEntry.hash`.
    ///
    /// # Safety
    ///
    /// `base` must be the page base whose string allocator holds this entry's
    /// strings.
    pub unsafe fn hash(&self, base: *const u8) -> u64 {
        // The value has to match Zig's, because it decides when the set is full.
        let mut hasher = Wyhash::new(0);
        // SAFETY: string offsets valid against base per caller contract.
        unsafe {
            match self.id {
                EntryId::Implicit(v) => {
                    hasher.update(&[1]);
                    hasher.update(&v.to_le_bytes());
                }
                EntryId::Explicit(slice) => {
                    hasher.update(&[0]);
                    hash_slice(&mut hasher, slice.slice(base));
                }
            }
            hash_slice(&mut hasher, self.uri.slice(base));
        }
        hasher.finish()
    }

    /// Compare two entries; `self` lives against `self_base`, `other` against
    /// `other_base`. Port of `PageEntry.eql`.
    ///
    /// # Safety
    ///
    /// Each entry's string offsets must be valid against its respective base.
    pub unsafe fn eql(
        &self,
        self_base: *const u8,
        other: &PageEntry,
        other_base: *const u8,
    ) -> bool {
        // SAFETY: string offsets valid against their bases per caller contract.
        unsafe {
            match (self.id, other.id) {
                (EntryId::Implicit(a), EntryId::Implicit(b)) => {
                    if a != b {
                        return false;
                    }
                }
                (EntryId::Explicit(a), EntryId::Explicit(b)) => {
                    if a.slice(self_base) != b.slice(other_base) {
                        return false;
                    }
                }
                _ => return false,
            }
            self.uri.slice(self_base) == other.uri.slice(other_base)
        }
    }

    /// Duplicate this entry's strings from `src_base` into `dst_base`, using
    /// `dst_alloc` (the destination page's string allocator). Port of
    /// `PageEntry.dupe`. A shallow copy is returned if the bases are equal.
    ///
    /// # Safety
    ///
    /// Bases and allocator must be valid; `self`'s strings live at `src_base`,
    /// and `dst_alloc` owns `dst_base`'s string region.
    pub unsafe fn dupe(
        &self,
        src_base: *const u8,
        dst_base: *mut u8,
        dst_alloc: *mut StringAlloc,
    ) -> Result<PageEntry, OutOfMemory> {
        // SAFETY: bases/alloc valid per caller contract.
        unsafe {
            let mut copy = *self;
            if std::ptr::eq(src_base, dst_base) {
                return Ok(copy);
            }

            // Copy the URI.
            let uri = self.uri.slice(src_base);
            let buf = (*dst_alloc).alloc::<u8>(dst_base, uri.len())?;
            buf.slice_mut(dst_base).copy_from_slice(uri);
            copy.uri = buf;

            // Copy the explicit ID string, if any.
            if let EntryId::Explicit(slice) = self.id {
                let id = slice.slice(src_base);
                let idbuf = (*dst_alloc)
                    .alloc::<u8>(dst_base, id.len())
                    .inspect_err(|_| {
                        (*dst_alloc).free(dst_base, buf);
                    })?;
                idbuf.slice_mut(dst_base).copy_from_slice(id);
                copy.id = EntryId::Explicit(idbuf);
            }

            Ok(copy)
        }
    }

    /// Free this entry's strings from the page's string allocator. Port of
    /// `PageEntry.free`.
    ///
    /// # Safety
    ///
    /// `alloc` owns the string region at `base`, and this entry's strings live
    /// there.
    pub unsafe fn free(&self, base: *mut u8, alloc: *mut StringAlloc) {
        // SAFETY: alloc owns the strings per caller contract.
        unsafe {
            if let EntryId::Explicit(slice) = self.id {
                (*alloc).free(base, slice);
            }
            (*alloc).free(base, self.uri);
        }
    }
}

/// The [`SetContext`] for hyperlinks. Port of `hyperlink.zig` `Set`'s context.
///
/// Rather than a self-aliasing `*mut Page` (which Stacked Borrows rejects when
/// the set is a field of that same page), the context holds the disjoint raw
/// pieces the callbacks need: the destination page's memory base and string
/// allocator (which own resident values' strings) and the source memory base
/// for probe values. These are pointers to the page's *backing buffer* and its
/// `string_alloc` *field* — neither aliases the hyperlink set being borrowed.
pub struct HyperlinkContext {
    /// Destination page memory (owns resident strings).
    pub dst_base: *mut u8,
    /// Destination string allocator (a pointer to the page's field).
    pub dst_alloc: *mut StringAlloc,
    /// Source page memory for probe values (equals `dst_base` for same-page).
    pub src_base: *const u8,
}

impl HyperlinkContext {
    /// A null context, replaced before each set operation via the page's
    /// `bind_hyperlink_ctx`.
    pub fn null() -> Self {
        Self {
            dst_base: std::ptr::null_mut(),
            dst_alloc: std::ptr::null_mut(),
            src_base: std::ptr::null(),
        }
    }
}

impl SetContext<PageEntry> for HyperlinkContext {
    fn hash(&self, _base: *const u8, value: &PageEntry) -> u64 {
        // Probe values live against `src_base`.
        // SAFETY: src_base valid per the binding contract.
        unsafe { value.hash(self.src_base) }
    }

    fn eql(&self, _base: *const u8, a: &PageEntry, b: &PageEntry) -> bool {
        // `a` is the probe (src_base), `b` is resident (dst_base).
        // SAFETY: offsets valid against their respective bases.
        unsafe { a.eql(self.src_base, b, self.dst_base) }
    }

    fn deleted(&self, _base: *mut u8, value: &PageEntry) {
        // SAFETY: resident strings live in the destination allocator.
        unsafe { value.free(self.dst_base, self.dst_alloc) }
    }

    fn has_deleted() -> bool {
        true
    }
}

/// The ref-counted set of hyperlinks. Port of `hyperlink.zig` `Set`.
pub type HyperlinkSet = RefCountedSet<PageEntry, Id, HyperlinkContext>;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::page::size::{Offset, OffsetBuf};

    #[test]
    fn duplicate_rolls_back_uri_when_id_does_not_fit() {
        let layout = StringAlloc::layout(2048);
        let mut backing = vec![0u64; layout.total_size.div_ceil(8)];
        let base = backing.as_mut_ptr().cast();
        let src = [1u8; 2048];
        let entry = PageEntry {
            uri: OffsetSlice {
                len: src.len(),
                ..Default::default()
            },
            id: EntryId::Explicit(OffsetSlice {
                len: 1,
                ..Default::default()
            }),
        };
        // SAFETY: both slices lie within src, and backing is the aligned,
        // disjoint allocation for the destination.
        unsafe {
            let mut alloc = StringAlloc::init(OffsetBuf::new(base), &layout);
            assert!(entry.dupe(src.as_ptr(), base, &mut alloc).is_err());
            let empty_id = PageEntry {
                id: EntryId::Explicit(OffsetSlice::default()),
                ..entry
            };
            let copy = empty_id.dupe(src.as_ptr(), base, &mut alloc).unwrap();
            assert!(copy.eql(base, &empty_id, src.as_ptr()));
            assert_eq!(copy.hash(base), empty_id.hash(src.as_ptr()));
            copy.free(base, &mut alloc);
        }
    }

    /// Not upstream. The set is full sooner or later depending on which hashes collide. The page
    /// then grows and every row is redrawn, so another hash redraws at other times than 1.1.0.
    #[test]
    fn hash_is_the_same_as_in_zig() {
        let text = b"idhttps://example.com/a/fairly/long/path?with=a&query=string";
        let slice = |start, len| OffsetSlice {
            offset: Offset::new(start),
            len,
        };
        let uri = slice(2, text.len() - 2);
        let implicit = PageEntry {
            id: EntryId::Implicit(7),
            uri,
        };
        let explicit = PageEntry {
            id: EntryId::Explicit(slice(0, 2)),
            uri,
        };
        // From a program that calls Zig 0.17.1's `std.hash` as `PageEntry.hash` does.
        // SAFETY: the slices are within `text`.
        unsafe {
            assert_eq!(implicit.hash(text.as_ptr()), 0x255f_d61d_9234_68ab);
            assert_eq!(explicit.hash(text.as_ptr()), 0x404d_0207_0d66_577f);
        }
    }
}
