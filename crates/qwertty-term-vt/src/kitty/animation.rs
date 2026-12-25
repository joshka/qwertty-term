//! Kitty animation model, playback and frame deletion. Port of
//! `graphics_animation.zig` and `graphics_storage.zig` at vt-1.1.0.
//!
//! The root frame lives in the image itself. Each additional frame is a
//! full, eagerly composed RGBA canvas, counted against the image byte limit.

mod commands;
pub(super) use commands::{complete_frame, compose, control, start_frame};
#[cfg(test)]
mod tests;

use super::storage::ImageStorage;
use crate::pagelist::PageList;

pub const DEFAULT_GAP_MS: u32 = 40;

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum State {
    #[default]
    Stopped,
    /// Wait at the end until another frame arrives.
    Loading,
    Running,
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Frame {
    pub data: Vec<u8>,
    /// A gapless frame is skipped during playback.
    pub gap_ms: u32,
    /// Reserved bytes for a snapshot frame whose pixels haven't arrived.
    pub pending_len: usize,
}

impl Frame {
    pub fn is_pending(&self) -> bool {
        self.pending_len != 0
    }

    pub fn storage_size(&self) -> usize {
        if self.is_pending() {
            self.pending_len
        } else {
            self.data.len()
        }
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Animation {
    /// Protocol frame 2 is frames[0].
    pub frames: Vec<Frame>,
    pub root_gap_ms: u32,
    /// Zero-based, including the root.
    pub current_index: u32,
    pub state: State,
    /// Zero means infinite.
    pub max_loops: u32,
    pub current_loop: u32,
    pub frame_shown_at_ms: Option<u64>,
}

impl Animation {
    pub fn frame_count(&self) -> u32 {
        self.frames.len() as u32 + 1
    }

    pub fn gap_at(&self, index: u32) -> u32 {
        if index == 0 {
            self.root_gap_ms
        } else {
            self.frames[index as usize - 1].gap_ms
        }
    }

    pub fn set_gap_at(&mut self, index: u32, gap_ms: u32) {
        if index == 0 {
            self.root_gap_ms = gap_ms;
        } else {
            self.frames[index as usize - 1].gap_ms = gap_ms;
        }
    }

    pub fn duration_ms(&self) -> u64 {
        u64::from(self.root_gap_ms) + self.frames.iter().map(|f| u64::from(f.gap_ms)).sum::<u64>()
    }

    pub fn frame_bytes(&self) -> usize {
        self.frames
            .iter()
            .fold(0, |n: usize, f| n.saturating_add(f.storage_size()))
    }

    pub fn has_pending_frames(&self) -> bool {
        self.frames.iter().any(Frame::is_pending)
    }

    fn exhausted(&self) -> bool {
        self.max_loops != 0 && self.current_loop >= self.max_loops
    }

    /// Return the next deadline and whether the displayed pixels changed.
    /// Like Kitty, a late tick advances just one visible frame.
    fn tick(&mut self, now: u64) -> Option<(u64, bool)> {
        if self.state == State::Stopped
            || self.frames.is_empty()
            || self.has_pending_frames()
            || self.duration_ms() == 0
            || self.exhausted()
        {
            return None;
        }
        let shown_at = self.frame_shown_at_ms.unwrap_or(now).min(now);
        self.frame_shown_at_ms = Some(shown_at);
        let deadline = shown_at.saturating_add(self.gap_at(self.current_index).into());
        if deadline > now {
            return Some((deadline, false));
        }

        // The nonzero duration above guarantees a visible frame.
        let mut index = self.current_index;
        loop {
            index = (index + 1) % self.frame_count();
            if index == 0 {
                if self.state == State::Loading {
                    return None;
                }
                self.current_loop = self.current_loop.saturating_add(1);
                if self.exhausted() {
                    return None;
                }
            }
            let gap = self.gap_at(index);
            if gap != 0 {
                self.current_index = index;
                self.frame_shown_at_ms = Some(now);
                return Some((now.saturating_add(gap.into()), true));
            }
        }
    }
}

impl ImageStorage {
    /// Advance placed animations on the caller's monotonic millisecond clock.
    /// Returns the minimum delay to the next change, or None while idle.
    pub fn animation_tick(&mut self, now_ms: u64) -> Option<u64> {
        if self.animation_idle_generation == Some(self.generation) {
            return None;
        }

        let mut delay: Option<u64> = None;
        for img in self.images.values_mut() {
            if img.placement_count == 0 || img.pending_len.is_some() {
                continue;
            }
            let Some((deadline, advanced)) = img.animation.as_mut().and_then(|a| a.tick(now_ms))
            else {
                continue;
            };
            if advanced {
                Self::stamp_mutation(&mut self.dirty, &mut self.generation);
                img.generation = self.generation;
            }
            if deadline > now_ms {
                let remaining = deadline - now_ms;
                delay = Some(delay.map_or(remaining, |d| d.min(remaining)));
            }
        }
        self.animation_idle_generation = delay.is_none().then_some(self.generation);
        delay
    }

    fn animation_id(&self, id: u32, number: u32) -> Option<u32> {
        if id != 0 {
            self.image_by_id(id).map(|img| img.id)
        } else if number != 0 {
            self.image_by_number(number).map(|img| img.id)
        } else {
            None
        }
    }

    pub(super) fn delete_animation_frame(
        &mut self,
        pages: &mut PageList,
        id: u32,
        number: u32,
        frame: u32,
        delete: bool,
    ) {
        if id == 0 && number == 0 {
            self.log.warn(
                super::LOG_SCOPE,
                format_args!("delete animation frames requires image id or number"),
            );
            return;
        }
        let Some(id) = self.animation_id(id, number) else {
            self.log.warn(
                super::LOG_SCOPE,
                format_args!("delete animation frames for unknown image id={id} number={number}"),
            );
            return;
        };
        let img = self.images.get_mut(&id).unwrap();
        let Some(anim) = img.animation.as_mut().filter(|a| !a.frames.is_empty()) else {
            if delete {
                self.delete_by_id(pages, id, 0, true);
            }
            return;
        };
        let frame = frame.clamp(1, anim.frame_count());
        // Upstream compares the removed *extra frame* slot with the current
        // index, even though that index includes the root.
        let slot = frame.saturating_sub(2);
        let removed = anim.frames.remove(slot as usize);
        if frame == 1 {
            self.total_bytes -= img.pending_len.unwrap_or(img.data.len());
            img.pending_len = removed.is_pending().then_some(removed.pending_len);
            img.data = removed.data;
            anim.root_gap_ms = removed.gap_ms;
        } else {
            self.total_bytes -= removed.storage_size();
        }

        let remaining = anim.frames.len() as u32;
        if anim.current_index > remaining || slot == anim.current_index {
            anim.current_index = anim.current_index.min(remaining);
            anim.frame_shown_at_ms = None;
            self.mark_image_content_changed(id);
        } else {
            if slot < anim.current_index {
                anim.current_index -= 1;
            }
            self.mark_mutated();
        }
    }
}
