//! Positions that follow their cell, for code outside the engine.
//!
//! Not upstream, which hands out the pointers of [`PageList::track_pin`] and trusts the caller to
//! return each one exactly once.

use std::sync::{Arc, Mutex, PoisonError};

use super::{PageList, Pin};

/// A position that the page list keeps on its cell while the contents move.
///
/// Get one from [`PageList::track`], and read it with [`PageList::resolve`]. Dropping it stops the
/// tracking. It may outlive its page list, and then no longer resolves.
#[derive(Debug)]
#[must_use = "dropping this stops tracking the position"]
pub struct TrackedPin {
    /// Only followed by the list that shares `released`, which frees it after this is dropped.
    pin: *mut Pin,
    released: Arc<Released>,
}

/// The addresses of pins whose [`TrackedPin`] was dropped. Each page list has its own, which also
/// tells the lists apart.
#[derive(Debug, Default)]
pub(super) struct Released(Mutex<Vec<usize>>);

impl Released {
    fn with<T>(&self, f: impl FnOnce(&mut Vec<usize>) -> T) -> T {
        f(&mut self.0.lock().unwrap_or_else(PoisonError::into_inner))
    }

    pub(super) fn len(&self) -> usize {
        self.with(|pins| pins.len())
    }
}

impl Drop for TrackedPin {
    fn drop(&mut self) {
        // The list may be in use elsewhere, or gone, so it frees the pin itself later.
        self.released.with(|pins| pins.push(self.pin.addr()));
    }
}

impl PageList {
    /// Follow `pin` as the contents move, or `None` if it is not in this list.
    pub fn track(&mut self, pin: Pin) -> Option<TrackedPin> {
        self.free_released();
        let pin = self.find_pin(pin)?;
        Some(TrackedPin {
            pin: self.track_pin(pin),
            released: self.released.clone(),
        })
    }

    /// Where a tracked position is now, or `None` if another list tracks it.
    ///
    /// If its cell was discarded, the result is somewhere else in the list and [`Pin::garbage`] is
    /// set.
    pub fn resolve(&self, tracked: &TrackedPin) -> Option<Pin> {
        // SAFETY: This list allocated the pin, and frees it only after `tracked` is dropped.
        self.owns(tracked).then(|| unsafe { *tracked.pin })
    }

    /// Move a tracked position. Does nothing if another list tracks it.
    pub(crate) fn retarget(&self, tracked: &TrackedPin, to: Pin) {
        if self.owns(tracked) {
            // SAFETY: As in `resolve`. No reference to a tracked pin is kept between calls.
            unsafe { *tracked.pin = to };
        }
    }

    fn owns(&self, tracked: &TrackedPin) -> bool {
        Arc::ptr_eq(&self.released, &tracked.released)
    }

    /// Free the pins whose [`TrackedPin`] was dropped.
    ///
    /// Has to run before anything whose result depends on which cells are tracked, which is resizing.
    /// Elsewhere they only cost some time, so it also runs where the list does more work anyway.
    pub(super) fn free_released(&mut self) {
        for address in self.released.with(std::mem::take) {
            let pin = self.tracked_pins.iter().find(|p| p.addr() == address);
            if let Some(&pin) = pin {
                self.untrack_pin(pin);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pagelist::Resize;
    use crate::point::{Point, Tag};

    fn list() -> PageList {
        PageList::init(10, 3, None)
    }

    #[test]
    fn follows_the_cell_until_dropped() {
        let mut s = list();
        let before = s.count_tracked_pins();
        let tracked = s.track(s.pin(Point::active(4, 1)).unwrap()).unwrap();
        assert_eq!(s.count_tracked_pins(), before + 1);
        s.grow();
        let pin = s.resolve(&tracked).unwrap();
        let point = s.point_from_pin(Tag::Active, pin).unwrap();
        assert_eq!((point.coord.x, point.coord.y), (4, 0));

        drop(tracked);
        assert_eq!(s.count_tracked_pins(), before);
        // The slot is reused, not leaked.
        let raw = s.tracked_pins.len();
        let _next = s.track(s.pin(Point::active(0, 0)).unwrap()).unwrap();
        assert_eq!(s.tracked_pins.len(), raw);
    }

    #[test]
    fn dropped_pins_do_not_keep_blank_rows() {
        let rows_after_shrinking = |keep: bool| {
            let mut s = list();
            let tracked = s.track(s.pin(Point::active(0, 2)).unwrap()).unwrap();
            let kept = keep.then_some(tracked);
            s.resize(Resize {
                rows: Some(1),
                ..Default::default()
            });
            drop(kept);
            s.total_rows()
        };
        assert_eq!(rows_after_shrinking(true), 3);
        assert_eq!(rows_after_shrinking(false), 1);
    }

    #[test]
    fn growing_by_a_page_frees_dropped_pins() {
        let mut s = list();
        let raw = s.tracked_pins.len();
        drop(s.track(s.pin(Point::active(0, 0)).unwrap()));
        assert_eq!(s.tracked_pins.len(), raw + 1);
        while !s.grow() {}
        assert_eq!(s.tracked_pins.len(), raw);
    }

    #[test]
    fn other_lists_do_not_resolve_it() {
        let (mut a, mut b) = (list(), list());
        let tracked = a.track(a.pin(Point::active(1, 1)).unwrap()).unwrap();
        assert!(b.resolve(&tracked).is_none());
        // A pin of another list is refused.
        assert!(b.track(a.pin(Point::active(0, 0)).unwrap()).is_none());
        drop(a);
        assert!(b.resolve(&tracked).is_none());
        drop(tracked);
        assert_eq!(b.count_tracked_pins(), 1);
    }
}
