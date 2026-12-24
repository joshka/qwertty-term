//! Snapshot payload reservations, ported from graphics_storage.zig at vt-1.1.0.

use super::{AddImageError, Image, ImageStorage, PageList};

/// A ticket bound to one image transmission. Reusing its ID invalidates the
/// ticket, but changing the displayed frame does not.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PendingImage {
    pub id: u32,
    pub transmission: u64,
}

impl ImageStorage {
    /// Charge a pending image against the same budget as decoded pixels.
    /// The base image must have a reserved length and no decoded data yet.
    pub fn add_pending_image(
        &mut self,
        pages: &mut PageList,
        image: Image,
    ) -> Result<PendingImage, AddImageError> {
        assert!(image.pending_len.is_some() && image.data.is_empty());
        let id = image.id;
        self.add_image(pages, image)?;
        Ok(PendingImage {
            id,
            transmission: self.images[&id].transmission,
        })
    }

    /// Invalidate cached pixels without changing the transmission's age.
    pub(in crate::kitty) fn mark_image_content_changed(&mut self, id: u32) {
        self.mark_mutated();
        self.images.get_mut(&id).expect("stored image").generation = self.generation;
    }
}

impl PendingImage {
    fn image(self, storage: &mut ImageStorage) -> Option<&mut Image> {
        storage
            .images
            .get_mut(&self.id)
            .filter(|img| img.transmission == self.transmission)
    }

    /// Attach the base pixels once, preserving the original image generation.
    /// A stale ticket or length mismatch returns the untouched buffer.
    pub fn complete(self, storage: &mut ImageStorage, data: Vec<u8>) -> Result<(), Vec<u8>> {
        let Some(image) = self.image(storage) else {
            return Err(data);
        };
        if image.pending_len != Some(data.len()) {
            return Err(data);
        }
        image.data = data;
        image.pending_len = None;
        storage.mark_mutated();
        Ok(())
    }

    /// Complete a non-root frame, using the protocol's one-based numbering.
    pub fn complete_frame(
        self,
        storage: &mut ImageStorage,
        number: u32,
        data: Vec<u8>,
    ) -> Result<(), Vec<u8>> {
        let Some(anim) = self.image(storage).and_then(|img| img.animation.as_mut()) else {
            return Err(data);
        };
        let Some(frame) = number
            .checked_sub(2)
            .and_then(|i| anim.frames.get_mut(i as usize))
        else {
            return Err(data);
        };
        if !frame.is_pending() || frame.pending_len != data.len() {
            return Err(data);
        }
        frame.data = data;
        frame.pending_len = 0;
        if anim.current_index == number - 1 {
            storage.mark_image_content_changed(self.id);
        } else {
            storage.mark_mutated();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::kitty::animation::{Animation, Frame, State};
    use crate::kitty::command::{Delete, Format};
    use crate::kitty::{Location, Placement, TerminalGeometry};
    use crate::point::Point;

    fn pending(id: u32, len: usize) -> Image {
        Image {
            id,
            width: 1,
            height: 1,
            format: Format::Rgba,
            pending_len: Some(len),
            ..Default::default()
        }
    }

    fn place(s: &mut ImageStorage, pages: &mut PageList, id: u32) {
        let pin = pages.pin(Point::active(1, 1)).unwrap();
        let p = Placement::new(Location::Pin(pages.track_pin(pin)));
        s.add_placement(pages, id, 1, p).unwrap();
    }

    #[test]
    fn pending_image_completes_once_and_preserves_age() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        s.set_limit(&mut pages, 16);
        let ticket = s
            .add_pending_image(
                &mut pages,
                Image {
                    number: 7,
                    width: 2,
                    height: 2,
                    ..pending(1, 16)
                },
            )
            .unwrap();
        assert_eq!(s.image_by_number(7).unwrap().id, 1);
        assert!(s.images[&1].render_data().is_none());
        place(&mut s, &mut pages, 1);
        let generation = s.generation;
        assert_eq!(
            ticket.complete(&mut s, b"short".to_vec()),
            Err(b"short".to_vec())
        );
        assert_eq!(s.generation, generation);
        ticket.complete(&mut s, vec![42; 16]).unwrap();
        assert!(s.generation > generation);
        assert_eq!(s.images[&1].generation, ticket.transmission);
        assert_eq!(s.total_bytes, 16);
        assert!(ticket.complete(&mut s, vec![0; 16]).is_err());
        assert_eq!(s.images[&1].render_data(), Some([42; 16].as_slice()));
    }

    #[test]
    fn stale_pending_completion_loses_to_delete_replacement_and_eviction() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        s.set_limit(&mut pages, 8);
        let deleted = s.add_pending_image(&mut pages, pending(1, 4)).unwrap();
        s.delete(
            &mut pages,
            &TerminalGeometry::new(3, 3, 3, 3),
            (0, 0),
            Delete::Id {
                delete: true,
                image_id: 1,
                placement_id: 0,
            },
        );
        assert!(deleted.complete(&mut s, vec![1; 4]).is_err());
        let replaced = s.add_pending_image(&mut pages, pending(2, 4)).unwrap();
        s.add_image(
            &mut pages,
            Image {
                id: 2,
                data: b"live".to_vec(),
                ..Default::default()
            },
        )
        .unwrap();
        assert!(replaced.complete(&mut s, vec![2; 4]).is_err());
        assert_eq!(s.images[&2].data, b"live");
        let evicted = s.add_pending_image(&mut pages, pending(3, 4)).unwrap();
        s.add_image(
            &mut pages,
            Image {
                id: 4,
                data: vec![4; 8],
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!s.images.contains_key(&3));
        assert!(evicted.complete(&mut s, vec![3; 4]).is_err());
    }

    #[test]
    fn replacement_reuses_pending_reservation_and_removes_placements() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        s.set_limit(&mut pages, 12);
        let count = pages.count_tracked_pins();
        let ticket = s.add_pending_image(&mut pages, pending(1, 8)).unwrap();
        place(&mut s, &mut pages, 1);
        s.add_image(
            &mut pages,
            Image {
                id: 2,
                data: vec![2; 4],
                ..Default::default()
            },
        )
        .unwrap();
        s.add_image(
            &mut pages,
            Image {
                id: 1,
                data: vec![1; 8],
                ..Default::default()
            },
        )
        .unwrap();
        assert!(s.images.contains_key(&2));
        assert!(s.placements.is_empty());
        assert_eq!(s.images[&1].placement_count, 0);
        assert_eq!(s.total_bytes, 12);
        assert_eq!(pages.count_tracked_pins(), count);
        assert!(ticket.complete(&mut s, vec![0; 8]).is_err());
        s.add_image(
            &mut pages,
            Image {
                id: 1,
                data: vec![1; 10],
                ..Default::default()
            },
        )
        .unwrap();
        assert!(s.images.contains_key(&1));
        assert!(!s.images.contains_key(&2));
        assert_eq!(s.total_bytes, 10);
    }

    #[test]
    fn pending_completion_survives_a_change_of_displayed_frame() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        let ticket = s.add_pending_image(&mut pages, pending(1, 4)).unwrap();
        s.mark_image_content_changed(1);
        assert_ne!(s.images[&1].generation, ticket.transmission);
        ticket.complete(&mut s, b"rgba".to_vec()).unwrap();
    }

    #[test]
    fn pending_animation_frames() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        let image = Image {
            animation: Some(Box::new(Animation {
                frames: vec![
                    Frame {
                        pending_len: 4,
                        gap_ms: 10,
                        ..Default::default()
                    };
                    2
                ],
                current_index: 2,
                state: State::Running,
                ..Default::default()
            })),
            ..pending(1, 4)
        };
        let ticket = s.add_pending_image(&mut pages, image).unwrap();
        place(&mut s, &mut pages, 1);
        assert_eq!(s.total_bytes, 12);
        ticket.complete(&mut s, b"base".to_vec()).unwrap();
        assert!(s.images[&1].render_data().is_none());
        assert_eq!(s.animation_tick(0), None);
        for (number, len) in [(1, 4), (2, 5), (4, 4)] {
            assert!(ticket.complete_frame(&mut s, number, vec![0; len]).is_err());
        }
        let generation = s.images[&1].generation;
        ticket.complete_frame(&mut s, 3, b"two!".to_vec()).unwrap();
        assert_ne!(s.images[&1].generation, generation);
        assert_eq!(s.images[&1].render_data(), Some(b"two!".as_slice()));
        assert_eq!(s.animation_tick(0), None);
        s.delete_animation_frame(&mut pages, 1, 0, 2, false);
        assert_eq!(s.total_bytes, 8);
        assert!(s.animation_tick(0).is_some());
    }

    #[test]
    fn pending_images_share_exact_eviction_ordering() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        s.set_limit(&mut pages, 192);
        s.add_pending_image(&mut pages, pending(1, 64)).unwrap();
        s.add_pending_image(
            &mut pages,
            Image {
                transient: true,
                ..pending(2, 64)
            },
        )
        .unwrap();
        s.add_image(
            &mut pages,
            Image {
                id: 3,
                transient: true,
                data: vec![0; 64],
                ..Default::default()
            },
        )
        .unwrap();
        place(&mut s, &mut pages, 2);
        s.set_limit(&mut pages, 128);
        assert!(s.images.contains_key(&1));
        assert!(s.images.contains_key(&2));
        assert!(!s.images.contains_key(&3));
        assert_eq!(s.total_bytes, 128);
    }
}
