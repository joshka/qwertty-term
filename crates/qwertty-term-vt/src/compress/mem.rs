//! Retain the virtual address while returning physical pages (terminal/mem.zig).
use std::ptr;

/// Whether strict reclamation is available on this target.
pub const fn can_reclaim() -> bool {
    cfg!(any(
        miri,
        all(
            target_pointer_width = "64",
            any(
                target_vendor = "apple",
                target_os = "linux",
                target_os = "freebsd",
                windows
            )
        )
    ))
}

#[cfg(windows)]
#[link(name = "kernel32")]
unsafe extern "system" {
    fn VirtualAlloc(address: *mut u8, size: usize, allocation: u32, protect: u32) -> *mut u8;
    fn VirtualFree(address: *mut u8, size: usize, kind: u32) -> i32;
    fn DiscardVirtualMemory(address: *mut u8, size: usize) -> u32;
}

/// OS reclamation is only valid on dedicated anonymous mappings. Never
/// replace pages belonging to a caller-provided buffer or a custom allocator.
pub(crate) fn map(len: usize) -> Option<*mut u8> {
    if !can_reclaim() || cfg!(miri) {
        return None;
    }
    #[cfg(unix)]
    unsafe {
        let p = libc::mmap(
            ptr::null_mut(),
            len,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANON,
            -1,
            0,
        );
        (p != libc::MAP_FAILED).then_some(p.cast())
    }
    #[cfg(windows)]
    unsafe {
        // MEM_COMMIT | MEM_RESERVE, PAGE_READWRITE.
        let p = VirtualAlloc(ptr::null_mut(), len, 0x3000, 4);
        (!p.is_null()).then_some(p)
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = len;
        None
    }
}

/// Whether the system would give out `len` more bytes now.
pub(crate) fn is_available(len: usize) -> bool {
    if !can_reclaim() || cfg!(miri) {
        // `map` doesn't ask the system here, so there is no answer.
        return true;
    }
    let Some(base) = map(len) else {
        return false;
    };
    // SAFETY: mapped just now, with this length.
    unsafe { unmap(base, len) };
    true
}

/// # Safety
/// Exactly one call per successful map, with the same length.
pub(crate) unsafe fn unmap(base: *mut u8, len: usize) {
    #[cfg(unix)]
    unsafe {
        libc::munmap(base.cast(), len);
    }
    #[cfg(windows)]
    unsafe {
        let _ = len;
        VirtualFree(base, 0, 0x8000);
    }
    #[cfg(not(any(unix, windows)))]
    let _ = (base, len);
}

/// # Safety
/// The range must consist exclusively of complete pages owned by the caller.
/// Strict failure leaves the live bytes intact. Zero mode always clears the prefix.
pub(crate) unsafe fn decommit(base: *mut u8, len: usize, zero: Option<usize>) -> bool {
    if let Some(n) = zero {
        assert!(n <= len);
        if !can_reclaim() || cfg!(any(target_vendor = "apple", windows)) {
            unsafe { ptr::write_bytes(base, 0, n) };
        }
    }
    if cfg!(miri) {
        unsafe { ptr::write_bytes(base, 0, zero.unwrap_or(len)) };
        return true;
    }
    if !can_reclaim() {
        return false;
    }
    #[cfg(target_vendor = "apple")]
    unsafe {
        let ok = libc::madvise(base.cast(), len, libc::MADV_FREE_REUSABLE) == 0;
        if !ok && zero.is_some() {
            libc::madvise(base.cast(), len, libc::MADV_FREE);
        }
        ok
    }
    #[cfg(target_os = "linux")]
    unsafe {
        let ok = libc::madvise(base.cast(), len, libc::MADV_DONTNEED) == 0;
        if !ok && let Some(n) = zero {
            ptr::write_bytes(base, 0, n);
        }
        ok
    }
    #[cfg(target_os = "freebsd")]
    unsafe {
        let replace = || {
            libc::mmap(
                base.cast(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_FIXED | libc::MAP_PRIVATE | libc::MAP_ANON,
                -1,
                0,
            ) == base.cast()
        };
        if replace() {
            return true;
        }
        // MAP_FIXED can fail after removing the old mapping (mem.zig:278).
        // ENOMEM from mincore distinguishes this from an intact mapping.
        let mut byte = 0;
        if libc::mincore(base.cast(), 1, &mut byte) != 0
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOMEM)
        {
            assert!(replace(), "could not replace discarded page mapping");
            return true;
        }
        if let Some(n) = zero {
            ptr::write_bytes(base, 0, n);
        }
        false
    }
    #[cfg(windows)]
    unsafe {
        DiscardVirtualMemory(base, len) == 0
    }
    #[cfg(not(any(
        target_vendor = "apple",
        target_os = "linux",
        target_os = "freebsd",
        windows
    )))]
    false
}

/// # Safety
/// The range must be the same retained allocation passed to decommit.
pub(crate) unsafe fn recommit(_base: *mut u8, _len: usize) {
    #[cfg(target_vendor = "apple")]
    if !cfg!(miri) {
        unsafe {
            libc::madvise(_base.cast(), _len, libc::MADV_FREE_REUSE);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::{Layout, alloc_zeroed, dealloc};

    #[test]
    fn retained_mapping_and_zero_prefix() {
        let layout = Layout::from_size_align(65536, 65536).unwrap();
        unsafe {
            let mapping = map(layout.size());
            let ptr = mapping.unwrap_or_else(|| alloc_zeroed(layout));
            assert!(!ptr.is_null());
            for mode in [Some(4000), None] {
                ptr.write_bytes(0xfe, 4000);
                let released = decommit(ptr, layout.size(), mode);
                assert_eq!(released, can_reclaim());
                if released {
                    recommit(ptr, layout.size());
                }
                if mode.is_some() || cfg!(target_os = "freebsd") {
                    assert!((0..4000).all(|i| *ptr.add(i) == 0));
                }
                ptr.write(42);
                assert_eq!(ptr.read(), 42);
            }
            if mapping.is_some() {
                unmap(ptr, layout.size());
            } else {
                dealloc(ptr, layout);
            }
        }
    }
}
