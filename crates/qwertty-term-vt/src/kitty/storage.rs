//! Per-screen Kitty image storage and placement tracking (graphics_storage.zig, vt-1.1.0).
//!
//! Each pin-backed placement owns one tracked pin in the screen's page list.
//! Release it on every removal path, including eviction and replacement.
//! Relative placements reference keys, so removing a parent also requires
//! pruning its orphaned descendants.

use super::LOG_SCOPE;
use crate::log::Log;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use super::image::{Image, Rect};
use super::{TerminalGeometry, command};
use crate::page::size::CellCountInt;
use crate::pagelist::{PageList, Pin};
use crate::point::{Point, Tag};
mod pending;
pub use pending::PendingImage;
pub(crate) const PARENT_CHAIN_LIMIT: usize = 8;

/// Process-global counter backing all generation stamps (see [`ImageStorage::generation`] and
/// [`Image::generation`]). Global rather than per-storage so stamps are unique across every
/// storage in the process: two mutation events never produce the same value, even across
/// separate screens (main vs. alt), storage resets, or separate terminals. This lets consumers
/// use a generation value alone as a cache key without ambiguity. Port of the
/// `generation_counter` in `graphics_storage.zig`.
static GENERATION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns the next generation stamp. Stamps are unique and strictly monotonically increasing
/// process-wide, starting at 1 (0 is reserved to mean "never stamped"). Port of
/// `nextGeneration`.
pub fn next_generation() -> u64 {
    GENERATION_COUNTER.fetch_add(1, Ordering::Relaxed) + 1
}

/// Failure adding an image to storage: it (alone or after eviction) does not fit the byte
/// limit. Port of the `error.OutOfMemory` that `addImage` returns in these cases.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddImageError {
    /// The image does not fit the byte limit and eviction could not free enough space.
    OutOfMemory,
}

impl std::fmt::Display for AddImageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for AddImageError {}

/// Default per-storage byte limit (320MB). Port of `total_limit`'s default.
pub const DEFAULT_TOTAL_LIMIT: usize = 320 * 1000 * 1000;

/// The initial auto-assigned image ID. Starts mid-way through the u32 range to avoid collisions
/// with buggy programs. Port of `next_image_id`'s default.
pub const INITIAL_IMAGE_ID: u32 = 2147483647;

/// A placement is uniquely identified by its image ID and placement ID. A `p=0` transmit gets
/// an auto-incremented **internal** id (so multiple placements can exist for one image); a
/// `p>0` transmit uses an **external** id (one placement per `(image_id, p)`). Port of
/// `ImageStorage.PlacementKey`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlacementKey {
    pub image_id: u32,
    pub placement_id: PlacementId,
}

/// The placement-id half of a [`PlacementKey`]. Port of the `placement_id` packed struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PlacementId {
    pub tag: PlacementTag,
    pub id: u32,
}

/// Whether a placement id was auto-assigned (`p=0`) or client-chosen (`p>0`). Port of the
/// `enum(u1) { internal, external }`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PlacementTag {
    Internal,
    External,
}

impl PlacementId {
    /// Resolve ambiguous identifiers deterministically, preferring client IDs.
    pub fn preferred_over(self, other: Self) -> bool {
        if self.tag == other.tag {
            self.id < other.id
        } else {
            self.tag == PlacementTag::External
        }
    }
}

/// A placement anchored to a concrete parent, with signed offsets in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Relative {
    pub parent: PlacementKey,
    pub horizontal_offset: i32,
    pub vertical_offset: i32,
}

/// The intersection of a requested source rectangle and the image, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

mod scroll;
pub use scroll::{ScrollMargins, ScrollOp};

/// Where a placement is drawn. Port of `Placement.Location`.
///
/// `Pin` holds a `*mut Pin` tracked in the [`PageList`] (see the pin-lifecycle note on the
/// module). This is the one place the storage model leaks a `qwertty-term-vt` type; see the analysis
/// doc's extraction notes.
#[derive(Debug, Clone, Copy)]
pub enum Location {
    /// Exactly placed on a screen pin (a `*mut Pin` tracked by the [`PageList`]).
    Pin(*mut Pin),
    /// Virtual placement (`U=1`) for unicode placeholders; no rect.
    Virtual,
    /// Follows its parent at render time, without an independent pin.
    Relative(Relative),
}

/// A placement of an image on the screen. Port of `ImageStorage.Placement`.
#[derive(Debug, Clone, Copy)]
pub struct Placement {
    /// Where this placement should be drawn.
    pub location: Location,

    /// Offset of the x/y from the top-left of the cell.
    pub x_offset: u32,
    pub y_offset: u32,

    /// Source rectangle to pull from the image.
    pub source_x: u32,
    pub source_y: u32,
    pub source_width: u32,
    pub source_height: u32,

    /// The columns/rows this image occupies.
    pub columns: u32,
    pub rows: u32,

    /// The z-index for this placement.
    pub z: i32,
}

impl Placement {
    /// A placement at `location` with all other fields defaulted. Convenience mirroring the Zig
    /// struct-literal `.{ .location = ... }` used throughout the tests.
    pub fn new(location: Location) -> Placement {
        Placement {
            location,
            x_offset: 0,
            y_offset: 0,
            source_x: 0,
            source_y: 0,
            source_width: 0,
            source_height: 0,
            columns: 0,
            rows: 0,
            z: 0,
        }
    }

    /// Untrack the placement's pin exactly once on removal.
    pub(crate) fn deinit(&self, pages: &mut PageList) {
        if let Location::Pin(p) = self.location {
            pages.untrack_pin(p);
        }
    }

    /// Intersect before scaling. Zero dimensions select the remaining extent.
    pub fn source_rect(&self, image: &Image) -> SourceRect {
        let x = self.source_x.min(image.width);
        let y = self.source_y.min(image.height);
        let extent = |requested: u32, available: u32| {
            if requested == 0 {
                available
            } else {
                requested.min(available)
            }
        };
        SourceRect {
            x,
            y,
            width: extent(self.source_width, image.width - x),
            height: extent(self.source_height, image.height - y),
        }
    }

    /// Offsets cannot move the near edge past the first cell.
    pub fn cell_offset(&self, geo: &TerminalGeometry) -> (u32, u32) {
        let (w, h) = geo.cell_size();
        (
            self.x_offset.min(w.saturating_sub(1)),
            self.y_offset.min(h.saturating_sub(1)),
        )
    }

    /// Destination pixels. Explicit counts fix the far cell boundary, so the
    /// offset reduces the corresponding dimension before aspect-ratio scaling.
    pub fn pixel_size(&self, image: &Image, geo: &TerminalGeometry) -> (u32, u32) {
        let src = self.source_rect(image);
        if (self.columns == 0 && self.rows == 0) || geo.cols == 0 || geo.rows == 0 {
            return (src.width, src.height);
        }

        let (w, h) = geo.cell_size();
        let (x, y) = self.cell_offset(geo);
        let width = w.saturating_mul(self.columns).saturating_sub(x);
        let height = h.saturating_mul(self.rows).saturating_sub(y);
        if self.rows == 0 {
            (width, scale_dimension(width, src.height, src.width))
        } else if self.columns == 0 {
            (scale_dimension(height, src.width, src.height), height)
        } else {
            (width, height)
        }
    }

    /// Grid footprint including the leading offsets, or zero along any axis
    /// whose cell size is unknown.
    pub fn grid_size(&self, image: &Image, geo: &TerminalGeometry) -> (u32, u32) {
        if self.columns > 0 && self.rows > 0 {
            return (self.columns, self.rows);
        }
        let (width, height) = self.pixel_size(image, geo);
        let (x, y) = self.cell_offset(geo);
        let (w, h) = geo.cell_size();
        let cells = |px: u32, cell| if cell == 0 { 0 } else { px.div_ceil(cell) };
        (
            cells(width.saturating_add(x), w),
            cells(height.saturating_add(y), h),
        )
    }

    /// Only live, nonempty, pin-backed placements participate in geometric deletes.
    pub fn rect(&self, pages: &PageList, image: &Image, geo: &TerminalGeometry) -> Option<Rect> {
        self.indexed_rect(&PinIndex::new(pages, 1), image, geo)
    }

    fn indexed_rect(
        &self,
        pins: &PinIndex<'_>,
        image: &Image,
        geo: &TerminalGeometry,
    ) -> Option<Rect> {
        let pin = pins.get(self)?;
        let (cols, rows) = self.grid_size(image, geo);
        if pin.garbage || cols == 0 || rows == 0 || geo.cols == 0 {
            return None;
        }
        // SAFETY: the pin is live and the page chain is intact.
        let mut br = unsafe { pin.down_overflow_clamped((rows - 1) as usize) };
        br.x = u32::from(pin.x())
            .saturating_add(cols - 1)
            .min(u32::from(geo.cols - 1)) as CellCountInt;
        Some(Rect {
            top_left: pin,
            bottom_right: br,
        })
    }
}

/// Resolve public placement pointers through the owning list. Index once
/// for large walks, keeping small operations allocation-free.
pub(super) struct PinIndex<'a> {
    tracked: &'a [*mut Pin],
    index: Option<HashSet<*mut Pin>>,
}

impl<'a> PinIndex<'a> {
    pub(super) fn new(pages: &'a PageList, count: usize) -> Self {
        let tracked = pages.tracked_pins();
        let index = (tracked.len() > 32 && count > 32).then(|| tracked.iter().copied().collect());
        Self { tracked, index }
    }

    fn pointer(&self, placement: &Placement) -> Option<*mut Pin> {
        let Location::Pin(ptr) = placement.location else {
            return None;
        };
        self.index
            .as_ref()
            .map_or_else(
                || self.tracked.iter().find(|&&p| p == ptr),
                |index| index.get(&ptr),
            )
            .copied()
    }

    pub(super) fn get(&self, placement: &Placement) -> Option<Pin> {
        let ptr = self.pointer(placement)?;
        // SAFETY: the borrowed list owns this pin for the entire walk.
        Some(unsafe { *ptr })
    }
}

impl TerminalGeometry {
    fn cell_size(&self) -> (u32, u32) {
        (
            self.width_px.checked_div(u32::from(self.cols)).unwrap_or(0),
            self.height_px
                .checked_div(u32::from(self.rows))
                .unwrap_or(0),
        )
    }
}

/// The product of two u32s plus half the denominator still fits in u64.
fn scale_dimension(value: u32, numerator: u32, denominator: u32) -> u32 {
    let denominator = u64::from(denominator);
    if denominator == 0 {
        return 0;
    }
    let rounded = (u64::from(value) * u64::from(numerator) + denominator / 2) / denominator;
    u32::try_from(rounded).unwrap_or(u32::MAX)
}

/// An image storage, associated with a terminal screen (main or alt). Holds all transmitted
/// images and their placements. Port of `graphics_storage.ImageStorage`.
pub struct ImageStorage {
    /// Changes on content mutations and geometry-only moves.
    pub dirty: u64,
    pub(super) animation_idle_generation: Option<u64>,
    pub png_decoder: Option<super::image::PngDecoder>,

    /// Generation stamp of the last **content** mutation (transmit/replace/placement/delete).
    /// Zero means never mutated. NOT bumped by geometry events, so an unchanged generation means
    /// identical content. Written only via [`ImageStorage::mark_mutated`].
    pub generation: u64,

    /// Next auto-assigned image ID.
    pub next_image_id: u32,

    /// Next auto-assigned internal placement ID (`p=0`).
    pub next_internal_placement_id: u32,

    /// The known images, keyed by image id.
    pub images: HashMap<u32, Image>,

    /// The placements for loaded images.
    pub placements: HashMap<PlacementKey, Placement>,

    /// The allowed transmission mediums for image loading.
    pub image_limits: super::image::Limits,

    /// Total loaded image bytes and the eviction limit. `enabled()` is `total_limit != 0`.
    pub total_bytes: usize,
    pub total_limit: usize,

    /// The terminal's log.
    pub(crate) log: Log,
}

impl Default for ImageStorage {
    fn default() -> Self {
        ImageStorage {
            dirty: 0,
            animation_idle_generation: None,
            png_decoder: None,
            generation: 0,
            next_image_id: INITIAL_IMAGE_ID,
            next_internal_placement_id: 0,
            images: HashMap::new(),
            placements: HashMap::new(),
            image_limits: super::image::Limits::DIRECT,
            total_bytes: 0,
            total_limit: DEFAULT_TOTAL_LIMIT,
            log: Log::default(),
        }
    }
}

impl ImageStorage {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn deinit(&mut self, pages: &mut PageList) {
        for (_, p) in self.placements.drain() {
            p.deinit(pages);
        }
        self.images.clear();
        self.total_bytes = 0;
    }

    pub fn enabled(&self) -> bool {
        self.total_limit != 0
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = self.dirty.wrapping_add(1);
    }

    pub(crate) fn mark_mutated(&mut self) {
        Self::stamp_mutation(&mut self.dirty, &mut self.generation);
    }

    pub(super) fn stamp_mutation(dirty: &mut u64, generation: &mut u64) {
        *dirty = dirty.wrapping_add(1);
        *generation = next_generation();
    }

    pub fn set_limit(&mut self, pages: &mut PageList, limit: usize) {
        if limit == 0 {
            self.deinit(pages);
            self.next_image_id = INITIAL_IMAGE_ID;
            self.next_internal_placement_id = 0;
            self.mark_mutated();
        } else if limit < self.total_bytes {
            let required = self.total_bytes - limit;
            self.log.info(
                LOG_SCOPE,
                format_args!("evicting images to lower limit, evicting={required}"),
            );
            if !self.evict(pages, required, None) {
                self.log.warn(
                    LOG_SCOPE,
                    format_args!("failed to evict enough images for required bytes"),
                );
            }
        }
        self.total_limit = limit;
    }

    /// Numbered transmissions get the smallest free client ID. Anonymous
    /// transmissions share a separate, wrapping high-water mark.
    pub fn next_image_id(&mut self, implicit: bool) -> u32 {
        let mut id = if implicit { self.next_image_id } else { 1 };
        while id == 0 || self.images.contains_key(&id) {
            id = id.wrapping_add(1);
        }
        if implicit {
            self.next_image_id = id.wrapping_add(1);
        }
        id
    }

    pub fn add_image(&mut self, pages: &mut PageList, mut img: Image) -> Result<(), AddImageError> {
        let len = img.storage_size();
        if len > self.total_limit {
            return Err(AddImageError::OutOfMemory);
        }
        let old = self.images.get(&img.id).map(Image::storage_size);
        if old.is_none() {
            self.images
                .try_reserve(1)
                .map_err(|_| AddImageError::OutOfMemory)?;
        }
        // Reuse the previous reservation, including still-pending pixels.
        let retained = self.total_bytes - old.unwrap_or_default();
        let required = retained.saturating_sub(self.total_limit - len);
        if required > 0 {
            self.log.info(
                LOG_SCOPE,
                format_args!("evicting images to make space for {required} bytes"),
            );
        }
        if !self.evict(pages, required, Some(img.id)) {
            self.log.warn(
                LOG_SCOPE,
                format_args!("failed to evict enough images for required bytes"),
            );
            return Err(AddImageError::OutOfMemory);
        }
        if let Some(old) = old {
            self.delete_by_id(pages, img.id, 0, false);
            self.remove_orphans(pages, false);
            self.total_bytes -= old;
        }
        self.mark_mutated();
        img.generation = self.generation;
        img.transmission = self.generation;
        img.placement_count = 0;
        self.total_bytes += len;
        self.images.insert(img.id, img);
        Ok(())
    }

    pub(crate) fn reserve_animation_bytes(
        &mut self,
        pages: &mut PageList,
        id: u32,
        bytes: usize,
    ) -> Result<(), AddImageError> {
        let remaining = self
            .total_limit
            .checked_sub(bytes)
            .ok_or(AddImageError::OutOfMemory)?;
        let required = self.total_bytes.saturating_sub(remaining);
        if required > 0 {
            self.log.info(
                LOG_SCOPE,
                format_args!("evicting images for animation frame, evicting={required}"),
            );
        }
        if !self.evict(pages, required, Some(id)) {
            self.log.warn(
                LOG_SCOPE,
                format_args!("failed to evict enough images for animation frame"),
            );
            return Err(AddImageError::OutOfMemory);
        }
        self.total_bytes += bytes;
        Ok(())
    }

    /// Select without allocating scratch space. A frame change must never
    /// make an old transmission younger for eviction purposes.
    fn evict(&mut self, pages: &mut PageList, mut required: usize, exclude: Option<u32>) -> bool {
        if required == 0 {
            return true;
        }
        let before = self.images.len();
        while required > 0 {
            let Some(id) = self
                .images
                .values()
                .filter(|i| Some(i.id) != exclude)
                .min_by_key(|i| (i.placement_count != 0, !i.transient, i.transmission, i.id))
                .map(|i| i.id)
            else {
                break;
            };
            let bytes = self.images[&id].storage_size();
            self.log.info(
                LOG_SCOPE,
                format_args!("evicting image id={id} bytes={bytes}"),
            );
            required = required.saturating_sub(bytes);
            self.delete_by_id(pages, id, 0, true);
        }
        if before != self.images.len() {
            self.remove_orphans(pages, false);
            self.mark_mutated();
        }
        required == 0
    }

    /// On success the storage takes ownership of the placement's tracked pin.
    pub(crate) fn add_placement(
        &mut self,
        pages: &mut PageList,
        image_id: u32,
        placement_id: u32,
        p: Placement,
    ) -> Result<(), AddImageError> {
        self.reap_garbage(pages);
        let key = if placement_id == 0 {
            let id = self.next_internal_placement_id;
            self.next_internal_placement_id = id.wrapping_add(1);
            PlacementKey {
                image_id,
                placement_id: PlacementId {
                    tag: PlacementTag::Internal,
                    id,
                },
            }
        } else {
            PlacementKey::external(image_id, placement_id)
        };
        if let Some(old) = self.placements.get_mut(&key) {
            old.deinit(pages);
            *old = p;
        } else {
            self.placements
                .try_reserve(1)
                .map_err(|_| AddImageError::OutOfMemory)?;
            let image = self
                .images
                .get_mut(&image_id)
                .expect("placement requires a stored image");
            image.placement_count = image
                .placement_count
                .checked_add(1)
                // Upstream stores the count in a packed u30.
                .filter(|&n| n < 1 << 30)
                .ok_or(AddImageError::OutOfMemory)?;
            self.placements.insert(key, p);
        }
        self.mark_mutated();
        Ok(())
    }

    fn remove_placement(&mut self, pages: &mut PageList, key: PlacementKey) {
        if let Some(p) = self.placements.remove(&key) {
            p.deinit(pages);
            self.images.get_mut(&key.image_id).unwrap().placement_count -= 1;
        }
    }

    fn remove_orphans(&mut self, pages: &mut PageList, delete: bool) {
        // Remove a whole generation at a time. Restarting the scan for
        // every sibling would make deleting a wide subtree quadratic.
        let mut orphans = Vec::new();
        loop {
            orphans.extend(
                self.placements
                    .iter()
                    .filter_map(|(&key, p)| match p.location {
                        Location::Relative(rel) if !self.placements.contains_key(&rel.parent) => {
                            Some(key)
                        }
                        _ => None,
                    }),
            );
            if orphans.is_empty() {
                break;
            }
            for key in orphans.drain(..) {
                self.remove_placement(pages, key);
                if delete {
                    self.delete_if_unused(key.image_id)
                }
            }
        }
    }

    fn reap_garbage(&mut self, pages: &mut PageList) {
        let before = self.placements.len();
        // Scan the owning list once, without a membership search for
        // every placement. The common case has no garbage and allocates nothing.
        let garbage: HashSet<_> = pages
            .tracked_pins()
            .iter()
            .copied()
            .filter(|&ptr| {
                // SAFETY: the borrowed list owns every pointer it returns.
                unsafe { (*ptr).garbage }
            })
            .collect();
        if garbage.is_empty() {
            return;
        }
        self.remove_matching(
            pages,
            false,
            |_, p, _, _| matches!(p.location, Location::Pin(pin) if garbage.contains(&pin)),
        );
        if self.placements.len() != before {
            self.remove_orphans(pages, false);
            self.mark_mutated();
        }
    }

    pub(super) fn resolve_parent(
        &mut self,
        pages: &mut PageList,
        child: Option<PlacementKey>,
        id: u32,
        pid: u32,
    ) -> Result<PlacementKey, &'static str> {
        self.reap_garbage(pages);
        if !self.images.contains_key(&id) {
            return Err("ENOPARENT: parent image not found");
        }
        let parent = if pid != 0 {
            let key = PlacementKey::external(id, pid);
            self.placements.contains_key(&key).then_some(key)
        } else {
            self.placements
                .keys()
                .filter(|k| k.image_id == id)
                .copied()
                .reduce(|a, b| {
                    if a.placement_id.preferred_over(b.placement_id) {
                        a
                    } else {
                        b
                    }
                })
        }
        .ok_or("ENOPARENT: parent placement not found")?;
        if Some(parent) == child {
            return Err("EINVAL: placement cannot be its own parent");
        }
        let mut key = parent;
        for _ in 0..PARENT_CHAIN_LIMIT {
            if Some(key) == child {
                return Err("ECYCLE: parent chain creates a cycle");
            }
            let p = self
                .placements
                .get(&key)
                .ok_or("ENOENT: parent chain ancestor not found")?;
            let Location::Relative(rel) = p.location else {
                return Ok(parent);
            };
            key = rel.parent;
        }
        Err("ETOODEEP: parent chain too deep")
    }

    pub fn image_by_id(&self, id: u32) -> Option<&Image> {
        self.images.get(&id)
    }

    pub fn image_by_number(&self, number: u32) -> Option<&Image> {
        self.images
            .values()
            .filter(|img| img.number == number)
            .max_by_key(|img| img.transmission)
    }

    fn delete_if_unused(&mut self, id: u32) {
        if self.images.get(&id).is_some_and(|i| i.placement_count == 0) {
            self.total_bytes -= self.images.remove(&id).unwrap().storage_size();
        }
    }

    pub(super) fn delete_by_id(&mut self, pages: &mut PageList, id: u32, pid: u32, delete: bool) {
        if pid == 0 {
            self.remove_matching(pages, false, |k, _, _, _| k.image_id == id);
        } else {
            let key = PlacementKey::external(id, pid);
            if !self.placements.contains_key(&key) {
                return;
            }
            self.remove_placement(pages, key);
        }
        if delete {
            self.delete_if_unused(id)
        }
    }

    fn remove_matching(
        &mut self,
        pages: &mut PageList,
        delete: bool,
        mut matches: impl FnMut(&PlacementKey, &Placement, &Image, &PageList) -> bool,
    ) {
        self.placements.retain(|k, p| {
            let img = self.images.get_mut(&k.image_id).unwrap();
            if !matches(k, p, img, pages) {
                return true;
            }
            p.deinit(pages);
            img.placement_count -= 1;
            if delete && img.placement_count == 0 {
                self.total_bytes -= img.storage_size();
                self.images.remove(&k.image_id);
            }
            false
        });
    }

    /// Resolve geometry under a shared page-list borrow, then release
    /// matching pins after the walk, when the index is no longer in use.
    fn remove_pinned(
        &mut self,
        pages: &mut PageList,
        delete: bool,
        mut matches: impl FnMut(&Placement, &Image, &PageList, &PinIndex<'_>) -> bool,
    ) {
        if self.placements.is_empty() {
            return;
        }
        let pins = PinIndex::new(pages, self.placements.len());
        let keys: Vec<_> = self
            .placements
            .iter()
            .filter_map(|(&key, p)| {
                matches(p, &self.images[&key.image_id], pages, &pins).then_some(key)
            })
            .collect();
        for key in keys {
            self.remove_placement(pages, key);
            if delete {
                self.delete_if_unused(key.image_id)
            }
        }
    }

    /// Run before removing rows, while pins still identify erased history.
    pub fn erase_history(&mut self, pages: &mut PageList, bl: Option<Point>) {
        let history = pages.total_rows().saturating_sub(usize::from(pages.rows()));
        if history == 0 {
            return;
        }
        let limit = if let Some(pt) = bl {
            let Some(pt) = pages
                .pin(pt)
                .and_then(|pin| pages.point_from_pin(Tag::History, pin))
            else {
                return;
            };
            pt.coord().y
        } else {
            (history - 1) as u32
        };
        let before = self.placements.len();
        self.remove_pinned(pages, false, |p, _, pages, pins| {
            pins.get(p)
                .and_then(|pin| pages.point_from_pin(Tag::History, pin))
                .is_some_and(|p| p.coord().y <= limit)
        });
        if before != self.placements.len() {
            self.remove_orphans(pages, false);
            self.mark_mutated();
        }
    }

    fn delete_visible_placements(
        &mut self,
        pages: &mut PageList,
        geo: &TerminalGeometry,
        delete: bool,
    ) {
        self.remove_pinned(pages, delete, |p, img, pages, pins| {
            let Some(pin) = pins.get(p) else {
                return false;
            };
            !pin.garbage
                && (pages.point_from_pin(Tag::Active, pin).is_some()
                    || p.indexed_rect(pins, img, geo).is_some_and(|r| {
                        pages.point_from_pin(Tag::Active, r.bottom_right).is_some()
                    }))
        })
    }

    pub fn clear_screen(&mut self, pages: &mut PageList, geo: &TerminalGeometry) {
        let before = (self.placements.len(), self.images.len());
        self.delete_visible_placements(pages, geo, true);
        self.remove_orphans(pages, false);
        self.images.retain(|_, img| {
            if img.placement_count != 0 {
                return true;
            }
            self.total_bytes -= img.storage_size();
            false
        });
        if before != (self.placements.len(), self.images.len()) {
            self.mark_mutated()
        }
    }

    pub fn delete(
        &mut self,
        pages: &mut PageList,
        geo: &TerminalGeometry,
        cursor: (CellCountInt, CellCountInt),
        cmd: command::Delete,
    ) {
        use command::Delete::*;
        let before = (self.placements.len(), self.images.len());
        let delete = match cmd {
            All(d) | IntersectCursor(d) => d,
            Id { delete, .. }
            | Newest { delete, .. }
            | IntersectCell { delete, .. }
            | IntersectCellZ { delete, .. }
            | Column { delete, .. }
            | Row { delete, .. }
            | Z { delete, .. }
            | Range { delete, .. } => delete,
            AnimationFrames(v) => v.delete,
        };
        match cmd {
            Id {
                image_id,
                placement_id,
                ..
            } => self.delete_by_id(pages, image_id, placement_id, delete),
            Newest {
                image_number,
                placement_id,
                ..
            } => {
                if let Some(img) = self.image_by_number(image_number) {
                    self.delete_by_id(pages, img.id, placement_id, delete)
                }
            }
            AnimationFrames(v) => {
                self.delete_animation_frame(pages, v.image_id, v.image_number, v.frame, delete)
            }
            Range { last: 0, .. } => {}
            Range { first, last, .. } => {
                self.remove_matching(pages, false, |k, _, _, _| {
                    (first..=last).contains(&k.image_id)
                });
                if delete {
                    self.images.retain(|id, img| {
                        if !(first..=last).contains(id) {
                            return true;
                        }
                        self.total_bytes -= img.storage_size();
                        false
                    });
                }
            }
            Z { z, .. } => self.remove_matching(pages, delete, |_, p, _, _| {
                !matches!(p.location, Location::Virtual) && p.z == z
            }),
            All(_) => self.delete_visible_placements(pages, geo, delete),
            _ => {
                let invalid = match cmd {
                    IntersectCell { x, y, .. } | IntersectCellZ { x, y, .. } => {
                        (x == 0 || y == 0).then_some("intersect cell coords must be at least 1")
                    }
                    Column { x: 0, .. } => Some("column must be greater than zero"),
                    Row { y: 0, .. } => Some("row must be greater than zero"),
                    _ => None,
                };
                if let Some(invalid) = invalid {
                    self.log.warn(LOG_SCOPE, format_args!("delete {invalid}"));
                }
                let target = match cmd {
                    IntersectCursor(_) => pages.pin(Point::active(cursor.0, cursor.1.into())),
                    IntersectCell { x, y, .. } | IntersectCellZ { x, y, .. } => x
                        .checked_sub(1)
                        .and_then(|x| CellCountInt::try_from(x).ok())
                        .and_then(|x| pages.pin(Point::active(x, y.checked_sub(1)?))),
                    Row { y, .. } => y
                        .checked_sub(1)
                        .and_then(|y| pages.pin(Point::active(0, y))),
                    _ => None,
                };
                self.remove_pinned(pages, delete, |p, img, _, pins| {
                    // SAFETY: the rectangle and target refer to this same live page list.
                    let Some(r) = p.indexed_rect(pins, img, geo) else {
                        return false;
                    };
                    if let Column { x, .. } = cmd {
                        return x > u32::from(r.top_left.x())
                            && x <= u32::from(r.bottom_right.x()) + 1;
                    }
                    let Some(mut cell) = target else { return false };
                    match cmd {
                        Row { .. } => cell.x = r.top_left.x(),
                        IntersectCellZ { z, .. } if p.z != z => return false,
                        _ => {}
                    }
                    unsafe { r.contains(cell) }
                });
            }
        }
        self.remove_orphans(pages, delete);
        if before != (self.placements.len(), self.images.len()) {
            self.mark_mutated();
        }
    }
}

impl PlacementKey {
    pub(super) fn external(image_id: u32, id: u32) -> Self {
        Self {
            image_id,
            placement_id: PlacementId {
                tag: PlacementTag::External,
                id,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pagelist::PageList;
    use crate::point::{Point, Tag};

    /// Track a pin at active coordinates `(x, y)`.
    fn track_pin(pages: &mut PageList, x: CellCountInt, y: CellCountInt) -> *mut Pin {
        let pin = pages.pin(Point::active(x, y as u32)).unwrap();
        pages.track_pin(pin)
    }

    /// A pinned placement at `(x, y)`.
    fn pin_placement(pages: &mut PageList, x: CellCountInt, y: CellCountInt) -> Placement {
        Placement::new(Location::Pin(track_pin(pages, x, y)))
    }

    /// An image with the given id and dimensions (other fields defaulted).
    fn image(id: u32, width: u32, height: u32) -> Image {
        Image {
            id,
            width,
            height,
            ..Image::default()
        }
    }

    /// Geometry in cells and pixels, with zero pixels for an unknown cell size.
    fn geo(
        cols: CellCountInt,
        rows: CellCountInt,
        width_px: u32,
        height_px: u32,
    ) -> TerminalGeometry {
        TerminalGeometry::new(cols, rows, width_px, height_px)
    }

    #[test]
    fn foreign_and_released_pins_have_no_rectangle() {
        let mut pages = PageList::init(3, 3, None);
        let foreign = PageList::init(3, 3, None);
        let p = pin_placement(&mut pages, 1, 1);
        let img = image(1, 1, 1);
        let g = geo(3, 3, 3, 3);
        assert!(p.rect(&foreign, &img, &g).is_none());
        assert!(p.rect(&pages, &img, &g).is_some());
        p.deinit(&mut pages);
        assert!(p.rect(&pages, &img, &g).is_none());
    }

    #[test]
    fn replacing_placement_releases_tracked_pin() {
        let mut pages = PageList::init(3, 3, None);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();
        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        let first = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, first).unwrap();
        assert_eq!(pages.count_tracked_pins(), tracked + 1);

        let replacement = track_pin(&mut pages, 2, 2);
        s.add_placement(&mut pages, 1, 1, Placement::new(Location::Pin(replacement)))
            .unwrap();
        assert_eq!(s.placements.len(), 1);
        assert_eq!(pages.count_tracked_pins(), tracked + 1);
        assert!(
            matches!(s.placements[&PlacementKey::external(1, 1)].location, Location::Pin(pin) if pin == replacement)
        );
        s.deinit(&mut pages);
    }

    #[test]
    fn adding_placement_reclaims_garbage_placements() {
        let mut pages = PageList::init(3, 3, None);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();
        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        let old = track_pin(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 0, Placement::new(Location::Pin(old)))
            .unwrap();
        // SAFETY: pages still owns this tracked pin. Simulate history pruning it.
        unsafe { (*old).garbage = true };
        let new = track_pin(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 0, Placement::new(Location::Pin(new)))
            .unwrap();
        assert_eq!(s.placements.len(), 1);
        assert_eq!(pages.count_tracked_pins(), tracked + 1);
        let key = PlacementKey {
            image_id: 1,
            placement_id: PlacementId {
                tag: PlacementTag::Internal,
                id: 1,
            },
        };
        assert!(matches!(s.placements[&key].location, Location::Pin(pin) if pin == new));
        s.deinit(&mut pages);
    }

    #[test]
    fn placement_count_limit_permits_replacement() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        let p = Placement::new(Location::Virtual);
        s.add_placement(&mut pages, 1, 1, p).unwrap();
        s.images.get_mut(&1).unwrap().placement_count = (1 << 30) - 1;
        s.add_placement(&mut pages, 1, 1, p).unwrap();
        assert_eq!(
            s.add_placement(&mut pages, 1, 2, p),
            Err(AddImageError::OutOfMemory)
        );
        assert_eq!(s.placements.len(), 1);
        s.deinit(&mut pages);
    }

    #[test]
    fn uppercase_id_delete_requires_a_match_when_placement_specified() {
        // No placement, matching placement, and no placement filter respectively.
        for (placement_id, placed, removed) in
            [(7, false, false), (9, true, true), (0, false, true)]
        {
            let mut pages = PageList::init(3, 3, None);
            let tracked = pages.count_tracked_pins();
            let mut s = ImageStorage::new();
            s.add_image(&mut pages, image(1, 0, 0)).unwrap();
            if placed {
                let p = pin_placement(&mut pages, 1, 1);
                s.add_placement(&mut pages, 1, 9, p).unwrap();
            }
            let dirty = s.dirty;
            let generation = s.generation;
            s.delete(
                &mut pages,
                &geo(3, 3, 0, 0),
                (0, 0),
                command::Delete::Id {
                    delete: true,
                    image_id: 1,
                    placement_id,
                },
            );
            assert_eq!(s.images.is_empty(), removed);
            assert!(s.placements.is_empty());
            assert_eq!(pages.count_tracked_pins(), tracked);
            assert_eq!(s.dirty != dirty, removed);
            assert_eq!(s.generation != generation, removed);
        }
    }

    #[test]
    fn intersecting_cursor_and_cell_check_columns_on_interior_rows() {
        for (cursor, action) in [
            ((21, 5), command::Delete::IntersectCursor(false)),
            (
                (0, 0),
                command::Delete::IntersectCell {
                    delete: false,
                    x: 22,
                    y: 6,
                },
            ),
        ] {
            let mut pages = PageList::init(100, 100, None);
            let mut s = ImageStorage::new();
            s.add_image(&mut pages, image(1, 10, 10)).unwrap();
            for (id, x) in [(1, 0), (2, 20)] {
                let p = pin_placement(&mut pages, x, 0);
                s.add_placement(&mut pages, 1, id, p).unwrap();
            }
            // The target is on a row shared by both images, but in the right image only.
            s.delete(&mut pages, &geo(100, 100, 100, 100), cursor, action);
            assert_eq!(s.placements.len(), 1);
            assert!(s.placements.contains_key(&PlacementKey::external(1, 1)));
            s.deinit(&mut pages);
        }
    }

    #[test]
    fn uppercase_range_deletes_unplaced_image_data() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        for id in 1..=3 {
            s.add_image(&mut pages, image(id, 0, 0)).unwrap();
        }
        s.delete(
            &mut pages,
            &geo(3, 3, 0, 0),
            (0, 0),
            command::Delete::Range {
                delete: true,
                first: 0,
                last: 2,
            },
        );
        assert_eq!(s.images.len(), 1);
        assert!(s.images.contains_key(&3));
    }

    #[test]
    fn delete_images_by_empty_range() {
        let mut pages = PageList::init(3, 3, None);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();
        for id in 1..=2 {
            s.add_image(&mut pages, image(id, 0, 0)).unwrap();
            let p = pin_placement(&mut pages, 1, 1);
            s.add_placement(&mut pages, id, 1, p).unwrap();
        }
        let dirty = s.dirty;
        for (first, last) in [(5, 4), (5, 0), (0, 0)] {
            s.delete(
                &mut pages,
                &geo(3, 3, 0, 0),
                (0, 0),
                command::Delete::Range {
                    delete: true,
                    first,
                    last,
                },
            );
            assert_eq!(s.images.len(), 2);
            assert_eq!(s.placements.len(), 2);
            assert_eq!(s.dirty, dirty);
        }
        assert_eq!(pages.count_tracked_pins(), tracked + 2);
        s.deinit(&mut pages);
    }

    /// Scroll the first placement into history, leaving its bottom visible when height > 1.
    fn history_placement(height: u32) -> (PageList, ImageStorage) {
        let mut pages = PageList::init(2, 2, Some(4096));
        let mut s = ImageStorage::new();
        s.add_image(&mut pages, image(1, 1, height)).unwrap();
        let p = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 1, p).unwrap();
        pages.grow();
        let Location::Pin(pin) = p.location else {
            unreachable!()
        };
        // SAFETY: the placement is still tracked by pages.
        assert_eq!(
            pages.point_from_pin(Tag::History, unsafe { *pin }),
            Some(Point::history(0, 0))
        );
        (pages, s)
    }

    #[test]
    fn delete_all_visible_placements_preserves_scrollback() {
        let (mut pages, mut s) = history_placement(1);
        let p = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 2, p).unwrap();
        s.delete(
            &mut pages,
            &geo(2, 2, 2, 2),
            (0, 0),
            command::Delete::All(true),
        );
        assert_eq!(s.placements.len(), 1);
        assert!(s.placements.contains_key(&PlacementKey::external(1, 1)));
        assert!(s.images.contains_key(&1));
        s.deinit(&mut pages);
    }

    #[test]
    fn delete_all_includes_placements_spanning_into_active_area() {
        let (mut pages, mut s) = history_placement(2);
        s.delete(
            &mut pages,
            &geo(2, 2, 2, 2),
            (0, 0),
            command::Delete::All(true),
        );
        assert!(s.placements.is_empty());
        assert!(s.images.is_empty());
    }

    #[test]
    fn erase_display_preserves_scrollback_and_reclaims_unplaced_images() {
        let (mut pages, mut s) = history_placement(1);
        s.add_image(&mut pages, image(2, 1, 1)).unwrap();
        let p = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 2, 1, p).unwrap();
        s.add_image(&mut pages, image(3, 1, 1)).unwrap();
        let dirty = s.dirty;
        s.clear_screen(&mut pages, &geo(2, 2, 2, 2));
        assert_eq!(s.dirty, dirty + 1);
        assert_eq!(s.placements.len(), 1);
        assert!(s.placements.contains_key(&PlacementKey::external(1, 1)));
        assert_eq!(s.images.len(), 1);
        assert!(s.images.contains_key(&1));
        s.deinit(&mut pages);
    }

    #[test]
    fn erase_scrollback_removes_placements_in_history() {
        let (mut pages, mut s) = history_placement(1);
        s.add_image(&mut pages, image(2, 1, 1)).unwrap();
        let p = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 2, 1, p).unwrap();
        s.erase_history(&mut pages, None);
        pages.erase_history(None);
        assert_eq!(s.placements.len(), 1);
        assert!(s.placements.contains_key(&PlacementKey::external(2, 1)));
        s.deinit(&mut pages);
    }

    #[test]
    fn erasing_empty_history_leaves_active_placements_alone() {
        let mut pages = PageList::init(2, 2, None);
        let mut s = ImageStorage::new();
        s.add_image(&mut pages, image(1, 1, 1)).unwrap();
        let p = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 1, p).unwrap();
        let dirty = s.dirty;
        s.erase_history(&mut pages, None);
        assert_eq!(s.dirty, dirty);
        assert!(s.placements.contains_key(&PlacementKey::external(1, 1)));
        s.deinit(&mut pages);
    }

    #[test]
    fn partial_history_erase_keeps_later_history_placements() {
        let (mut pages, mut s) = history_placement(1);
        s.add_image(&mut pages, image(2, 1, 1)).unwrap();
        let p = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 2, 1, p).unwrap();
        pages.grow();
        let through = Some(Point::history(0, 0));
        s.erase_history(&mut pages, through);
        pages.erase_history(through);
        assert_eq!(s.placements.len(), 1);
        let Location::Pin(pin) = s.placements[&PlacementKey::external(2, 1)].location else {
            unreachable!()
        };
        // SAFETY: the surviving placement is still tracked by pages.
        assert_eq!(
            pages.point_from_pin(Tag::History, unsafe { *pin }),
            Some(Point::history(0, 0))
        );
        s.deinit(&mut pages);
    }

    fn stored_image(id: u32) -> Image {
        Image {
            data: vec![b'*'; 64],
            ..image(id, 4, 4)
        }
    }

    #[test]
    fn evicts_images_in_priority_order() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        s.set_limit(&mut pages, 192);
        for id in 1..=3 {
            let mut img = stored_image(id);
            img.transient = id != 1;
            s.add_image(&mut pages, img).unwrap();
        }
        let p = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 2, 1, p).unwrap();
        let generation = s.generation;
        let dirty = s.dirty;

        // Evict the unplaced transient image before the older unplaced image.
        s.set_limit(&mut pages, 128);
        assert!(!s.images.contains_key(&3));
        assert!(s.images.contains_key(&1));
        s.set_limit(&mut pages, 96);
        assert_ne!(s.dirty, dirty);
        assert!(s.generation > generation);
        assert_eq!(s.total_bytes, 64);
        assert_eq!(s.images.len(), 1);
        assert!(s.images.contains_key(&2));
        s.deinit(&mut pages);
    }

    #[test]
    fn eviction_releases_placement_pins() {
        let mut pages = PageList::init(3, 3, None);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();
        s.set_limit(&mut pages, 128);
        for (id, xy) in [(1, 0), (2, 1)] {
            s.add_image(&mut pages, stored_image(id)).unwrap();
            let p = pin_placement(&mut pages, xy, xy);
            s.add_placement(&mut pages, id, 1, p).unwrap();
        }
        assert_eq!(pages.count_tracked_pins(), tracked + 2);

        // A frame change does not refresh the eviction age.
        s.mark_image_content_changed(1);
        s.add_image(&mut pages, stored_image(3)).unwrap();
        assert!(!s.images.contains_key(&1));
        assert!(s.images.contains_key(&2));
        assert!(s.images.contains_key(&3));
        assert_eq!(s.placements.len(), 1);
        assert!(s.placements.contains_key(&PlacementKey::external(2, 1)));
        assert_eq!(pages.count_tracked_pins(), tracked + 1);
        s.deinit(&mut pages);
    }

    #[test]
    fn eviction_removes_orphaned_relative_placements() {
        let mut pages = PageList::init(5, 5, None);
        let mut s = ImageStorage::new();
        s.set_limit(&mut pages, 8);
        let rgb = |id| Image {
            data: vec![0; 6],
            ..image(id, 2, 1)
        };
        s.add_image(&mut pages, rgb(1)).unwrap();
        let p = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p).unwrap();
        s.add_image(&mut pages, image(2, 0, 0)).unwrap();
        let child = Placement::new(Location::Relative(Relative {
            parent: PlacementKey::external(1, 1),
            horizontal_offset: 0,
            vertical_offset: 0,
        }));
        s.add_placement(&mut pages, 2, 1, child).unwrap();

        s.add_image(&mut pages, rgb(3)).unwrap();
        assert!(!s.images.contains_key(&1));
        assert!(s.placements.is_empty());
        assert_eq!(s.images[&2].placement_count, 0);
        assert_eq!(s.total_bytes, 6);
    }

    #[test]
    fn next_image_id_number_uses_smallest_free_id() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        assert_eq!(s.next_image_id(false), 1);
        for id in [1, 2, 3, 100] {
            s.add_image(&mut pages, image(id, 0, 0)).unwrap();
        }
        assert_eq!(s.next_image_id(false), 4);
        for image_id in [2, 1] {
            s.delete(
                &mut pages,
                &geo(3, 3, 0, 0),
                (0, 0),
                command::Delete::Id {
                    delete: true,
                    image_id,
                    placement_id: 0,
                },
            );
            assert_eq!(s.next_image_id(false), image_id);
        }
    }

    #[test]
    fn next_image_id_implicit_skips_in_use_ids_and_zero() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        for id in [2_147_483_647, 2_147_483_648] {
            s.add_image(&mut pages, image(id, 0, 0)).unwrap();
        }
        assert_eq!(s.next_image_id(true), 2_147_483_649);
        assert_eq!(s.next_image_id(true), 2_147_483_650);
        s.next_image_id = u32::MAX;
        assert_eq!(s.next_image_id(true), u32::MAX);
        assert_eq!(s.next_image_id(true), 1);
    }

    #[test]
    fn pixel_size_guards_zero_geometry() {
        // A live `Terminal` never has zero cols/rows, but `pixel_size` takes
        // `geo` as a plain param, so a zero divisor must fall back to native
        // size rather than divide-by-zero panic. `columns`/`rows` are set so we
        // get past the "no specified cols/rows → native" early return and reach
        // the guarded division path.
        let mut p = Placement::new(Location::Virtual);
        p.columns = 2;
        p.rows = 2;
        let img = image(1, 40, 20);
        assert_eq!(p.pixel_size(&img, &geo(0, 0, 0, 0)), (40, 20));
        // A single zero divisor is enough to trip the guard.
        assert_eq!(p.pixel_size(&img, &geo(0, 10, 0, 100)), (40, 20));
        assert_eq!(p.pixel_size(&img, &geo(10, 0, 100, 0)), (40, 20));
    }

    #[test]
    fn add_placement_with_zero_placement_id() {
        let mut pages = PageList::init(100, 100, None);
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 50, 50)).unwrap();
        s.add_image(&mut pages, image(2, 25, 25)).unwrap();
        let p1 = pin_placement(&mut pages, 25, 25);
        s.add_placement(&mut pages, 1, 0, p1).unwrap();
        let p2 = pin_placement(&mut pages, 25, 25);
        s.add_placement(&mut pages, 1, 0, p2).unwrap();

        assert_eq!(s.placements.len(), 2);
        assert_eq!(s.images.len(), 2);

        assert!(s.placements.contains_key(&PlacementKey {
            image_id: 1,
            placement_id: PlacementId {
                tag: PlacementTag::Internal,
                id: 0
            },
        }));
        assert!(s.placements.contains_key(&PlacementKey {
            image_id: 1,
            placement_id: PlacementId {
                tag: PlacementTag::Internal,
                id: 1
            },
        }));

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_all_visible_placements_and_matching_images() {
        let mut pages = PageList::init(3, 3, None);
        let g = geo(3, 3, 0, 0);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        s.add_image(&mut pages, image(2, 0, 0)).unwrap();
        s.add_image(&mut pages, image(3, 0, 0)).unwrap();
        let p1 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 2, 1, p2).unwrap();

        let dirty = s.dirty;
        s.delete(&mut pages, &g, (0, 0), command::Delete::All(true));
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.images.len(), 1);
        assert!(s.images.contains_key(&3));
        assert_eq!(s.placements.len(), 0);
        assert_eq!(pages.count_tracked_pins(), tracked);

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_all_placements_and_images_preserves_limit() {
        let mut pages = PageList::init(3, 3, None);
        let g = geo(3, 3, 0, 0);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();
        s.total_limit = 5000;

        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        s.add_image(&mut pages, image(2, 0, 0)).unwrap();
        s.add_image(&mut pages, image(3, 0, 0)).unwrap();
        let p1 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 2, 1, p2).unwrap();

        let dirty = s.dirty;
        s.delete(&mut pages, &g, (0, 0), command::Delete::All(true));
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.images.len(), 1);
        assert!(s.images.contains_key(&3));
        assert_eq!(s.placements.len(), 0);
        assert_eq!(s.total_limit, 5000);
        assert_eq!(pages.count_tracked_pins(), tracked);

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_all_placements() {
        let mut pages = PageList::init(3, 3, None);
        let g = geo(3, 3, 0, 0);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        s.add_image(&mut pages, image(2, 0, 0)).unwrap();
        s.add_image(&mut pages, image(3, 0, 0)).unwrap();
        let p1 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 2, 1, p2).unwrap();

        let dirty = s.dirty;
        s.delete(&mut pages, &g, (0, 0), command::Delete::All(false));
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.placements.len(), 0);
        assert_eq!(s.images.len(), 3);
        assert_eq!(pages.count_tracked_pins(), tracked);

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_all_placements_by_image_id() {
        let mut pages = PageList::init(3, 3, None);
        let g = geo(3, 3, 0, 0);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        s.add_image(&mut pages, image(2, 0, 0)).unwrap();
        s.add_image(&mut pages, image(3, 0, 0)).unwrap();
        let p1 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 2, 1, p2).unwrap();

        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Id {
                delete: false,
                image_id: 2,
                placement_id: 0,
            },
        );
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.placements.len(), 1);
        assert_eq!(s.images.len(), 3);
        assert_eq!(pages.count_tracked_pins(), tracked + 1);

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_all_placements_by_image_id_and_unused_images() {
        let mut pages = PageList::init(3, 3, None);
        let g = geo(3, 3, 0, 0);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        s.add_image(&mut pages, image(2, 0, 0)).unwrap();
        s.add_image(&mut pages, image(3, 0, 0)).unwrap();
        let p1 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 2, 1, p2).unwrap();

        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Id {
                delete: true,
                image_id: 2,
                placement_id: 0,
            },
        );
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.placements.len(), 1);
        assert_eq!(s.images.len(), 2);
        assert_eq!(pages.count_tracked_pins(), tracked + 1);

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_placement_by_specific_id() {
        let mut pages = PageList::init(3, 3, None);
        let g = geo(3, 3, 0, 0);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        s.add_image(&mut pages, image(2, 0, 0)).unwrap();
        s.add_image(&mut pages, image(3, 0, 0)).unwrap();
        let p1 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 2, p2).unwrap();
        let p3 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 2, 1, p3).unwrap();

        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Id {
                delete: true,
                image_id: 1,
                placement_id: 2,
            },
        );
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.placements.len(), 2);
        assert_eq!(s.images.len(), 3);
        assert_eq!(pages.count_tracked_pins(), tracked + 2);

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_intersecting_cursor() {
        let mut pages = PageList::init(100, 100, None);
        let g = geo(100, 100, 100, 100);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 50, 50)).unwrap();
        s.add_image(&mut pages, image(2, 25, 25)).unwrap();
        let p1 = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 25, 25);
        s.add_placement(&mut pages, 1, 2, p2).unwrap();

        // cursor at (12, 12)
        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (12, 12),
            command::Delete::IntersectCursor(false),
        );
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.placements.len(), 1);
        assert_eq!(s.images.len(), 2);
        assert_eq!(pages.count_tracked_pins(), tracked + 1);

        assert!(s.placements.contains_key(&PlacementKey::external(1, 2)));

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_intersecting_cursor_plus_unused() {
        let mut pages = PageList::init(100, 100, None);
        let g = geo(100, 100, 100, 100);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 50, 50)).unwrap();
        s.add_image(&mut pages, image(2, 25, 25)).unwrap();
        let p1 = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 25, 25);
        s.add_placement(&mut pages, 1, 2, p2).unwrap();

        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (12, 12),
            command::Delete::IntersectCursor(true),
        );
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.placements.len(), 1);
        assert_eq!(s.images.len(), 2);
        assert_eq!(pages.count_tracked_pins(), tracked + 1);

        assert!(s.placements.contains_key(&PlacementKey::external(1, 2)));

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_intersecting_cursor_hits_multiple() {
        let mut pages = PageList::init(100, 100, None);
        let g = geo(100, 100, 100, 100);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 50, 50)).unwrap();
        s.add_image(&mut pages, image(2, 25, 25)).unwrap();
        let p1 = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 25, 25);
        s.add_placement(&mut pages, 1, 2, p2).unwrap();

        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (26, 26),
            command::Delete::IntersectCursor(true),
        );
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.placements.len(), 0);
        assert_eq!(s.images.len(), 1);
        assert_eq!(pages.count_tracked_pins(), tracked);

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_by_column() {
        let mut pages = PageList::init(100, 100, None);
        let g = geo(100, 100, 100, 100);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 50, 50)).unwrap();
        s.add_image(&mut pages, image(2, 25, 25)).unwrap();
        let p1 = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 25, 25);
        s.add_placement(&mut pages, 1, 2, p2).unwrap();

        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Column {
                delete: false,
                x: 60,
            },
        );
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.placements.len(), 1);
        assert_eq!(s.images.len(), 2);
        assert_eq!(pages.count_tracked_pins(), tracked + 1);

        assert!(s.placements.contains_key(&PlacementKey::external(1, 1)));

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_by_column_1x1() {
        let mut pages = PageList::init(100, 100, None);
        let g = geo(100, 100, 100, 100);
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 1, 1)).unwrap();
        let p1 = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 1, 0);
        s.add_placement(&mut pages, 1, 2, p2).unwrap();
        let p3 = pin_placement(&mut pages, 2, 0);
        s.add_placement(&mut pages, 1, 3, p3).unwrap();

        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Column {
                delete: false,
                x: 2,
            },
        );
        assert_eq!(s.placements.len(), 2);
        assert_eq!(s.images.len(), 1);

        assert!(s.placements.contains_key(&PlacementKey::external(1, 1)));
        assert!(s.placements.contains_key(&PlacementKey::external(1, 3)));

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_by_row() {
        let mut pages = PageList::init(100, 100, None);
        let g = geo(100, 100, 100, 100);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 50, 50)).unwrap();
        s.add_image(&mut pages, image(2, 25, 25)).unwrap();
        let p1 = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 25, 25);
        s.add_placement(&mut pages, 1, 2, p2).unwrap();

        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Row {
                delete: false,
                y: 60,
            },
        );
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.placements.len(), 1);
        assert_eq!(s.images.len(), 2);
        assert_eq!(pages.count_tracked_pins(), tracked + 1);

        assert!(s.placements.contains_key(&PlacementKey::external(1, 1)));

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_by_row_1x1() {
        let mut pages = PageList::init(100, 100, None);
        let g = geo(100, 100, 100, 100);
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 1, 1)).unwrap();
        let p1 = pin_placement(&mut pages, 0, 0);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 0, 1);
        s.add_placement(&mut pages, 1, 2, p2).unwrap();
        let p3 = pin_placement(&mut pages, 0, 2);
        s.add_placement(&mut pages, 1, 3, p3).unwrap();

        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Row {
                delete: false,
                y: 2,
            },
        );
        assert_eq!(s.placements.len(), 2);
        assert_eq!(s.images.len(), 1);

        assert!(s.placements.contains_key(&PlacementKey::external(1, 1)));
        assert!(s.placements.contains_key(&PlacementKey::external(1, 3)));

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_images_by_range_1() {
        let mut pages = PageList::init(3, 3, None);
        let g = geo(3, 3, 0, 0);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        s.add_image(&mut pages, image(2, 0, 0)).unwrap();
        s.add_image(&mut pages, image(3, 0, 0)).unwrap();
        let p1 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 2, 1, p2).unwrap();
        assert_eq!(s.images.len(), 3);
        assert_eq!(s.placements.len(), 2);

        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Range {
                delete: false,
                first: 1,
                last: 2,
            },
        );
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.images.len(), 3);
        assert_eq!(s.placements.len(), 0);
        assert_eq!(pages.count_tracked_pins(), tracked);

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_images_by_range_2() {
        let mut pages = PageList::init(3, 3, None);
        let g = geo(3, 3, 0, 0);
        let tracked = pages.count_tracked_pins();
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        s.add_image(&mut pages, image(2, 0, 0)).unwrap();
        s.add_image(&mut pages, image(3, 0, 0)).unwrap();
        let p1 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let p2 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 2, 1, p2).unwrap();
        assert_eq!(s.images.len(), 3);
        assert_eq!(s.placements.len(), 2);

        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Range {
                delete: true,
                first: 1,
                last: 2,
            },
        );
        assert_ne!(s.dirty, dirty);
        assert_eq!(s.images.len(), 1);
        assert_eq!(s.placements.len(), 0);
        assert_eq!(pages.count_tracked_pins(), tracked);

        s.deinit(&mut pages);
    }

    #[test]
    fn delete_single_image_range_preserves_both_neighbors() {
        for delete in [false, true] {
            let mut pages = PageList::init(3, 3, None);
            let tracked = pages.count_tracked_pins();
            let mut s = ImageStorage::new();
            for id in 1..=3 {
                s.add_image(&mut pages, image(id, 0, 0)).unwrap();
                let p = pin_placement(&mut pages, 1, 1);
                s.add_placement(&mut pages, id, 1, p).unwrap();
            }
            let dirty = s.dirty;
            s.delete(
                &mut pages,
                &geo(3, 3, 0, 0),
                (0, 0),
                command::Delete::Range {
                    delete,
                    first: 2,
                    last: 2,
                },
            );
            assert_ne!(s.dirty, dirty);
            assert_eq!(s.images.len(), if delete { 2 } else { 3 });
            assert_eq!(s.images.contains_key(&2), !delete);
            assert_eq!(s.placements.len(), 2);
            assert!(s.placements.contains_key(&PlacementKey::external(1, 1)));
            assert!(s.placements.contains_key(&PlacementKey::external(3, 1)));
            assert_eq!(pages.count_tracked_pins(), tracked + 2);
            s.deinit(&mut pages);
        }
    }

    #[test]
    fn aspect_ratio_calculation_when_only_columns_or_rows_specified() {
        // 100x100 grid, 1000px wide (10 px/col), 2000px tall (20 px/row).
        let g = geo(100, 100, 1000, 2000);

        // Case 1: only columns specified.
        {
            let img = image(1, 16, 9);
            let placement = Placement {
                columns: 10,
                rows: 0,
                ..Placement::new(Location::Virtual)
            };
            // 10 cols * 10px = 100px width. 100 * (9/16) = 56.25 -> 56.
            let (w, h) = placement.pixel_size(&img, &g);
            assert_eq!(w, 100);
            assert_eq!(h, 56);
        }

        // Case 2: only rows specified.
        {
            let img = image(2, 16, 9);
            let placement = Placement {
                columns: 0,
                rows: 5,
                ..Placement::new(Location::Virtual)
            };
            // 5 rows * 20px = 100px height. 100 * (16/9) = 177.77... -> 178.
            let (w, h) = placement.pixel_size(&img, &g);
            assert_eq!(w, 178);
            assert_eq!(h, 100);
        }
    }

    #[test]
    fn geometry_changes_only_advance_the_dirty_counter() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();
        s.add_image(&mut pages, image(1, 1, 1)).unwrap();
        let generation = s.generation;
        let dirty = s.dirty;
        s.mark_dirty();
        s.mark_dirty();
        assert_eq!(s.dirty, dirty + 2);
        assert_eq!(s.generation, generation);
        assert_eq!(s.images[&1].generation, generation);

        s.dirty = u64::MAX;
        s.mark_dirty();
        assert_eq!(s.dirty, 0);
        assert_eq!(s.generation, generation);
    }

    #[test]
    fn generation_stamps_on_image_add_and_replace() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();

        // Fresh storage has generation zero.
        assert_eq!(s.generation, 0);

        s.add_image(&mut pages, image(1, 1, 1)).unwrap();
        let gen1 = s.generation;
        assert!(gen1 > 0);
        assert_eq!(s.image_by_id(1).unwrap().generation, gen1);

        // A second image gets a strictly greater stamp.
        s.add_image(&mut pages, image(2, 1, 1)).unwrap();
        let gen2 = s.generation;
        assert!(gen2 > gen1);
        assert_eq!(s.image_by_id(2).unwrap().generation, gen2);

        // Retransmit same id (identical dims) gets a fresh stamp.
        s.add_image(&mut pages, image(1, 1, 1)).unwrap();
        let gen3 = s.generation;
        assert!(gen3 > gen2);
        assert_eq!(s.image_by_id(1).unwrap().generation, gen3);

        // Image 2 kept its stamp.
        assert_eq!(s.image_by_id(2).unwrap().generation, gen2);

        s.deinit(&mut pages);
    }

    #[test]
    fn generation_bumps_on_placement_and_delete() {
        let mut pages = PageList::init(3, 3, None);
        let g = geo(3, 3, 0, 0);
        let mut s = ImageStorage::new();

        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        let gen_add = s.generation;

        let p1 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let gen_place = s.generation;
        assert!(gen_place > gen_add);

        // Reads don't change the generation.
        let _ = s.image_by_id(1);
        let _ = s.image_by_number(1);
        assert_eq!(s.generation, gen_place);

        s.delete(&mut pages, &g, (0, 0), command::Delete::All(true));
        assert!(s.generation > gen_place);

        s.deinit(&mut pages);
    }

    #[test]
    fn generation_bumps_when_set_limit_evicts_or_disables() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();

        let mut img = image(1, 1, 1);
        img.data = b"1234".to_vec();
        s.add_image(&mut pages, img).unwrap();
        let gen_add = s.generation;

        // Lowering the limit evicts the image and must mark a mutation.
        let dirty = s.dirty;
        s.set_limit(&mut pages, 1);
        assert_ne!(s.dirty, dirty);
        assert!(s.generation > gen_add);
        assert_eq!(s.images.len(), 0);
        let gen_evict = s.generation;

        // Disabling (limit=0) resets the storage and must mark a mutation.
        let dirty = s.dirty;
        s.set_limit(&mut pages, 0);
        assert_ne!(s.dirty, dirty);
        assert!(s.generation > gen_evict);

        s.deinit(&mut pages);
    }

    #[test]
    fn image_by_number_returns_most_recently_transmitted() {
        let mut pages = PageList::init(3, 3, None);
        let mut s = ImageStorage::new();

        // Two images sharing a number: the newest transmission wins.
        let mut i1 = image(1, 0, 0);
        i1.number = 7;
        s.add_image(&mut pages, i1).unwrap();
        let mut i2 = image(2, 0, 0);
        i2.number = 7;
        s.add_image(&mut pages, i2).unwrap();
        assert_eq!(s.image_by_number(7).unwrap().id, 2);

        // Retransmit the first: it becomes the newest.
        let mut i1b = image(1, 0, 0);
        i1b.number = 7;
        s.add_image(&mut pages, i1b).unwrap();
        assert_eq!(s.image_by_number(7).unwrap().id, 1);

        // A frame change updates the display generation, not the transmission order.
        s.mark_image_content_changed(2);
        assert_eq!(s.image_by_number(7).unwrap().id, 1);

        s.deinit(&mut pages);
    }

    #[test]
    fn next_generation_is_unique_and_monotonic() {
        let a = next_generation();
        let b = next_generation();
        assert!(b > a);
        assert!(a > 0);
    }

    #[test]
    fn no_op_delete_does_not_mark_a_mutation() {
        let mut pages = PageList::init(3, 3, None);
        let g = geo(3, 3, 0, 0);
        let mut s = ImageStorage::new();

        // A delete-all on empty storage must not dirty or bump the generation.
        s.delete(&mut pages, &g, (0, 0), command::Delete::All(true));
        assert_eq!(s.dirty, 0);
        assert_eq!(s.generation, 0);

        // Same for a delete that matches nothing.
        s.add_image(&mut pages, image(1, 0, 0)).unwrap();
        let p1 = pin_placement(&mut pages, 1, 1);
        s.add_placement(&mut pages, 1, 1, p1).unwrap();
        let gen_prev = s.generation;
        let dirty = s.dirty;
        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Id {
                delete: false,
                image_id: 42,
                placement_id: 0,
            },
        );
        assert_eq!(s.dirty, dirty);
        assert_eq!(s.generation, gen_prev);

        // But a delete that removes something does mark a mutation.
        s.delete(
            &mut pages,
            &g,
            (0, 0),
            command::Delete::Id {
                delete: false,
                image_id: 1,
                placement_id: 0,
            },
        );
        assert_ne!(s.dirty, dirty);
        assert!(s.generation > gen_prev);

        s.deinit(&mut pages);
    }
}
