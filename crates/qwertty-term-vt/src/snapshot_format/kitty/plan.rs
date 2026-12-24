//! Payload priority from snapshot/kitty.zig:870. Keep only references while
//! planning; a large animation should not require another copy of every frame.
use super::*;
use crate::snapshot_format::record;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(in crate::snapshot_format) enum Stage {
    Viewport,
    History(usize),
    Remaining,
}

struct Payload<'a> {
    screen: u16,
    image: u32,
    frame: u32,
    data: &'a [u8],
}

impl Payload<'_> {
    fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(18 + self.data.len());
        self.screen.write(&mut out);
        self.image.write(&mut out);
        self.frame.write(&mut out);
        (self.data.len() as u64).write(&mut out);
        out.extend_from_slice(self.data);
        out
    }
}

#[derive(Default)]
pub(in crate::snapshot_format) struct Plan<'a>(BTreeMap<Stage, Vec<Payload<'a>>>);

impl<'a> Plan<'a> {
    pub(in crate::snapshot_format) fn new(
        graphics: &'a Graphics,
        active: &[u16],
        rows: u16,
    ) -> Self {
        let mut result = Self::default();
        let Some(s) = graphics.state() else {
            return result;
        };
        let mut stages = BTreeMap::new();
        let mut roots = BTreeMap::new();
        let mut resident = Vec::new();
        let mut offset = 0;
        for &n in active {
            resident.push(offset);
            offset += usize::from(n);
        }
        let top = offset.saturating_sub(usize::from(rows));
        // Parents precede children. A relative placement follows its own
        // parent, even if that parent's image also has another placement.
        for p in &s.placements {
            let stage = match p.location {
                Location::Virtual => Stage::Viewport,
                Location::Relative { parent, .. } => {
                    roots.get(&parent).copied().unwrap_or(Stage::Remaining)
                }
                Location::Pin { page, y, .. } => {
                    if resident
                        .get(usize::from(page))
                        .is_some_and(|&base| base + usize::from(y) >= top)
                    {
                        Stage::Viewport
                    } else {
                        Stage::Remaining
                    }
                }
            };
            roots.insert(p.key, stage);
            let slot = stages.entry(p.key.image_id).or_insert(stage);
            *slot = (*slot).min(stage);
        }
        for (&index, group) in &s.history {
            for p in group {
                let stage = Stage::History(index);
                let slot = stages.entry(p.key.image_id).or_insert(stage);
                *slot = (*slot).min(stage);
            }
        }
        // All displayed frames precede the other frames at each stage.
        for displayed in [true, false] {
            for image in &s.images {
                let id = image.info.id;
                let stage = stages.get(&id).copied().unwrap_or(Stage::Remaining);
                let current = image.animation.as_ref().map_or(0, |a| a.current_index);
                let frames = image
                    .animation
                    .iter()
                    .flat_map(|a| &a.frames)
                    .map(|f| &f.pixels);
                for (index, pixels) in std::iter::once(&image.pixels).chain(frames).enumerate() {
                    if (index as u32 == current) == displayed
                        && let Some(data) = &pixels.data
                    {
                        result.0.entry(stage).or_default().push(Payload {
                            screen: s.key,
                            image: id,
                            frame: index as u32 + 1,
                            data,
                        });
                    }
                }
            }
        }
        result
    }

    pub(in crate::snapshot_format) fn write(&self, out: &mut Vec<u8>, stage: Stage) -> Result<()> {
        if let Some(payloads) = self.0.get(&stage) {
            for payload in payloads {
                record::write(out, 9, &payload.encode())?;
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(super) fn all(&self) -> Vec<Vec<u8>> {
        self.0.values().flatten().map(Payload::encode).collect()
    }
}
