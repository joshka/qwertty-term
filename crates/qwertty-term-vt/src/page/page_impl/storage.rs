//! The only path to a page's bytes. Size, capacity and serial remain readable
//! while cold. A shared read may warm a page, but only exclusive use may cool it.
use std::cell::RefCell;
use std::ops::Deref;
use std::ptr;

use super::*;
use crate::compress::{lz4, mem};

#[cfg(test)]
#[derive(Clone, Copy, PartialEq)]
enum Failure {
    Allocation,
    Decommit,
}

/// Only the compressed state owns encoded bytes. Keep the discriminant
/// separate so resolving an ordinary row never borrows the encoded buffer.
#[derive(Clone, Copy, PartialEq)]
enum Residency {
    Resident,
    Compressed,
    Idle,
}

pub(super) struct Backing {
    base: *mut u8,
    residency: std::cell::Cell<Residency>,
    #[cfg(test)]
    failure: Option<Failure>,
    raw_len: usize,
    encoded: RefCell<Box<[u8]>>,
}

impl Backing {
    pub(super) fn new(base: *mut u8, raw_len: usize) -> Self {
        Self {
            base,
            residency: std::cell::Cell::new(Residency::Resident),
            #[cfg(test)]
            failure: None,
            raw_len,
            encoded: RefCell::default(),
        }
    }

    #[inline]
    pub(super) fn ptr(&self) -> *mut u8 {
        if self.residency.get() != Residency::Resident {
            self.restore(self.raw_len);
        }
        self.base
    }

    #[cold]
    fn restore(&self, len: usize) {
        assert!(self.residency.get() == Residency::Compressed);
        let mut slot = self.encoded.borrow_mut();
        // SAFETY: only compress() creates this state, with an owned retained
        // allocation. No bytes were exposed since compression. Keep the
        // encoded block until the entire output has been validated.
        unsafe {
            mem::recommit(self.base, len);
            let out = std::slice::from_raw_parts_mut(self.base, len);
            lz4::decompress(&slot, out).expect("corrupt private page block");
        }
        *slot = Box::default();
        self.residency.set(Residency::Resident);
    }

    /// Only pool release in zero mode can put a mapping in this state.
    pub(super) fn is_idle(&self) -> bool {
        self.residency.get() == Residency::Idle
    }

    pub(super) fn discard(&mut self, len: usize) -> *mut u8 {
        let len = match self.residency.replace(Residency::Resident) {
            Residency::Resident => return self.base,
            Residency::Idle => len,
            Residency::Compressed => {
                *self.encoded.get_mut() = Box::default();
                self.raw_len
            }
        };
        // SAFETY: the mapping is retained until the owner frees it.
        unsafe { mem::recommit(self.base, len) };
        self.base
    }
}

// Copy initialized fields at their actual offsets into a zeroed scratch slot.
// Both enums use repr(u8), so byte zero is always the discriminant.
unsafe fn field<T, F>(value: &T, out: *mut u8, f: &F) {
    unsafe {
        let offset = ptr::from_ref(f)
            .cast::<u8>()
            .offset_from_unsigned(ptr::from_ref(value).cast());
        ptr::copy_nonoverlapping(
            ptr::from_ref(f).cast::<u8>(),
            out.add(offset),
            size_of::<F>(),
        );
    }
}

unsafe fn slice_fields<T, U>(value: &T, out: *mut u8, s: &OffsetSlice<U>) {
    unsafe {
        field(value, out, &s.offset);
        field(value, out, &s.len);
    }
}

enum View<'a> {
    Resident(&'a Page),
    Temporary(Box<Page>),
}
impl Deref for View<'_> {
    type Target = Page;
    fn deref(&self) -> &Page {
        match self {
            Self::Resident(p) => p,
            Self::Temporary(p) => p,
        }
    }
}

impl Page {
    pub(crate) fn raw_len(&self) -> usize {
        self.backing.raw_len
    }

    pub(crate) fn compressed_len(&self) -> Option<usize> {
        (self.backing.residency.get() == Residency::Compressed)
            .then(|| self.backing.encoded.borrow().len())
    }

    pub(crate) fn preserved(&self) -> impl Deref<Target = Page> + '_ {
        if self.backing.residency.get() != Residency::Compressed {
            return View::Resident(self);
        }
        let mut temp = Box::new(Self::init_at_least(self.capacity, self.mem_len));
        temp.size = self.size;
        temp.dirty = self.dirty;
        temp.styles = self.styles.with_context(StyleContext);
        temp.hyperlink_set = self.hyperlink_set.with_context(HyperlinkContext::null());
        temp.string_alloc = self.string_alloc;
        temp.grapheme_alloc = self.grapheme_alloc;
        temp.grapheme_map = self.grapheme_map;
        temp.hyperlink_map = self.hyperlink_map;
        // SAFETY: independent allocation of the same length and layout.
        let out = unsafe { std::slice::from_raw_parts_mut(temp.memory_mut(), self.raw_len()) };
        lz4::decompress(&self.backing.encoded.borrow(), out).expect("corrupt private page block");
        View::Temporary(temp)
    }

    /// A typed assignment can leave padding undefined even in initially zeroed
    /// memory. Normalize all padded regions before creating a byte slice.
    fn normalized<'a>(&self, scratch: &'a mut [std::mem::MaybeUninit<u64>]) -> &'a [u8] {
        let src = self.mem();
        let dst = scratch.as_mut_ptr().cast::<u8>();
        assert_eq!(std::mem::size_of_val(scratch), self.raw_len());
        // SAFETY: both allocations have identical layouts. Raw copy preserves
        // uninitialized padding until the slot rewrites below. All other page
        // fields are primitive integers, bitmaps, bytes or transparent offsets.
        unsafe {
            ptr::copy_nonoverlapping(src, dst, self.raw_len());
            self.styles.normalize(src, dst, |v, out| {
                const {
                    assert!(size_of::<style::Flags>() == 9);
                }
                field(v, out, &v.flags);
                for color in [&v.fg_color, &v.bg_color, &v.underline_color] {
                    field(v, out, &*ptr::from_ref(color).cast::<u8>());
                    match color {
                        style::Color::None => {}
                        style::Color::Rgb(rgb) => field(v, out, rgb),
                        style::Color::Palette(index) => field(v, out, index),
                    }
                }
            });
            self.hyperlink_set.normalize(src, dst, |v, out| {
                slice_fields(v, out, &v.uri);
                field(v, out, &*ptr::from_ref(&v.id).cast::<u8>());
                match &v.id {
                    EntryId::Explicit(s) => slice_fields(v, out, s),
                    EntryId::Implicit(id) => field(v, out, id),
                }
            });
            let (values, count) = self.grapheme_map.value_slots();
            for i in 0..count {
                let s = &*values.ptr(src).add(i);
                let out = values.ptr(dst).add(i);
                out.write_bytes(0, 1);
                slice_fields(s, out.cast(), s);
            }
            std::slice::from_raw_parts(dst, self.raw_len())
        }
    }

    /// The node has left the list. Only reinitialization or drop may follow.
    pub(crate) fn release_to_pool(&mut self) {
        let ptr = self.backing.discard(self.mem_len);
        if self.mapped || cfg!(miri) {
            // SAFETY: the complete allocation is exclusively held by the pool.
            if unsafe { mem::decommit(ptr, self.mem_len, Some(self.mem_len)) } {
                self.backing.residency.set(Residency::Idle);
            }
        } else {
            unsafe {
                ptr.write_bytes(0, self.mem_len);
            }
        }
    }

    /// The scratch limit excludes the extra allocator and slice in Page.zig.
    /// Keep all allocations fallible until the last step, strict decommit.
    fn encode(&self, budget: usize) -> Option<Box<[u8]>> {
        let len = self.raw_len();
        let required = len.checked_sub(4 * size_of::<usize>() + 1)?;
        if budget < required {
            return None;
        }
        let mut scratch = Vec::<u64>::new();
        scratch.try_reserve_exact(len / 8).ok()?;
        let bytes = self.normalized(&mut scratch.spare_capacity_mut()[..len / 8]);
        let mut output = Vec::new();
        output.try_reserve_exact(required).ok()?;
        output.resize(required, 0);
        let n = lz4::compress(bytes, &mut output)?;
        let mut retained = Vec::new();
        retained.try_reserve_exact(n).ok()?;
        retained.extend_from_slice(&output[..n]);
        Some(retained.into_boxed_slice())
    }

    #[cfg(test)]
    pub(crate) fn fail_next_compression(&mut self, at_decommit: bool) {
        self.backing.failure = Some(if at_decommit {
            Failure::Decommit
        } else {
            Failure::Allocation
        });
    }

    #[cfg(test)]
    pub(crate) fn corrupt_block(&mut self) {
        assert!(self.backing.residency.get() == Residency::Compressed);
        *self.backing.encoded.get_mut() = Box::new([0xf0]);
    }

    pub(crate) fn compress(&mut self) -> bool {
        if (!self.mapped && !cfg!(miri))
            || !self.owned
            || !mem::can_reclaim()
            || self.compressed_len().is_some()
        {
            return false;
        }
        let len = self.raw_len();
        #[cfg(test)]
        let failure = self.backing.failure.take();
        #[cfg(test)]
        if failure == Some(Failure::Allocation) {
            return false;
        }
        let Some(encoded) = self.encode(len.saturating_sub(4 * size_of::<usize>() + 1)) else {
            return false;
        };
        #[cfg(test)]
        if failure == Some(Failure::Decommit) {
            return false;
        }
        // SAFETY: this is the aligned initialized prefix. All readers
        // must come through Backing::ptr before accessing it again.
        if !unsafe { mem::decommit(self.backing.base, len, None) } {
            return false;
        }
        *self.backing.encoded.get_mut() = encoded;
        self.backing.residency.set(Residency::Compressed);
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn compressed_page_roundtrip() {
        if !mem::can_reclaim() {
            return;
        }
        let mut page = Page::init(Capacity::new(10, 10));
        let base = page.memory_mut();
        let style = Style {
            fg_color: style::Color::Palette(8),
            bg_color: style::Color::Rgb(crate::color::Rgb::new(1, 2, 3)),
            ..Default::default()
        };
        let id = unsafe { page.styles().add(base, style).unwrap() };
        let link = page
            .insert_hyperlink(b"https://example.org", HyperlinkInsertId::Explicit(b"key"))
            .unwrap();
        unsafe {
            let (row, cell) = page.get_row_and_cell(0, 0);
            *cell = Cell::init(97);
            (*cell).set_style_id(id);
            (*row).set_styled(true);
            page.append_grapheme(row, cell, 0x301).unwrap();
            page.set_hyperlink(row, cell, link).unwrap();
        }
        assert!(page.compress());
        assert!(!page.compress());
        let verify = |p: &Page| unsafe {
            let (_, cell) = p.get_row_and_cell(0, 0);
            assert_eq!((*cell).codepoint(), 97);
            assert_eq!(*p.styles.get(p.mem(), id), style);
            assert_eq!(&*p.lookup_grapheme(cell).unwrap(), &[0x301]);
            assert_eq!(p.lookup_hyperlink(cell), Some(link));
            p.assert_integrity();
        };
        verify(&page.preserved());
        assert!(page.compressed_len().is_some());
        verify(&page);
        assert_eq!(base, page.memory_mut());
        assert_eq!(page.compressed_len(), None);
        assert!(page.compress());
        page.reinit();
        assert!(unsafe { (*page.get_row_and_cell(0, 0).1).is_zero() });
    }

    #[test]
    fn insufficient_scratch_and_malformed_retry() {
        if !mem::can_reclaim() {
            return;
        }
        let mut page = Page::init(Capacity::new(10, 2));
        assert!(
            page.encode(page.raw_len() - 4 * size_of::<usize>() - 2)
                .is_none()
        );
        assert!(page.compress());
        let original = page.backing.encoded.get_mut().clone();
        page.corrupt_block();
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| page.memory())).is_err());
        assert!(page.compressed_len().is_some());
        *page.backing.encoded.get_mut() = original;
        assert!(unsafe { (*page.get_row_and_cell(0, 0).1).is_zero() });
    }
}
