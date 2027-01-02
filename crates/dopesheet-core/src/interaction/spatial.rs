//! Flat, reusable, zero-allocation steady-state 2D screen-tile CSR spatial index
//! for Graph Editor hit-testing over keys and cubic Bézier curve segments.

use alloc::vec::Vec;

use crate::id::{DocumentStamp, KeyId, TrackId};
use crate::model::preview::ReadView;
use crate::time::Tick;
use crate::view::{CurveIsolationMode, Viewport2D};

/// Horizontal tile subdivisions across the Graph Editor canvas width.
pub const GRID_COLS: usize = 32;
/// Vertical tile subdivisions across the Graph Editor pane height.
pub const GRID_ROWS: usize = 16;
/// Total flat CSR tile bucket count (`32 × 16 = 512`).
pub const TILE_COUNT: usize = GRID_COLS * GRID_ROWS;

/// Maximum pixel margin around `[0, canvas_width]` indexed into edge tiles.
pub(crate) const EDGE_MARGIN_PX: f64 = 64.0;

/// Compact POD record for one projected Graph Editor key (scalar or quaternion series).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialKeyEntry {
    pub track: TrackId,
    pub key: KeyId,
    pub tick: Tick,
    pub x_px: f64,
    pub y_px: f64,
    /// Monotonic traversal order matching brute-force tie-breaking.
    pub order: u32,
}

/// Compact POD record for one committed cubic Bézier span in the Graph Editor.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SpatialSegmentEntry {
    pub track: TrackId,
    pub left_idx: u32,
    pub right_idx: u32,
    pub min_x_px: f32,
    pub max_x_px: f32,
    pub min_y_px: f32,
    pub max_y_px: f32,
    /// Monotonic traversal order matching brute-force tie-breaking.
    pub order: u32,
}

/// Complete invalidation identity for cached [`GraphSpatialIndex`] contents.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SpatialCacheKey {
    pub stamp: DocumentStamp,
    pub preview_seq: Option<u64>,
    pub read_view: ReadView,
    pub viewport: Viewport2D,
    pub row_versions: (u64, u64, Option<u64>, Option<u64>, bool),
    pub pinned_curves: u64,
    pub curve_isolation: CurveIsolationMode,
    pub extremum_lock: Option<(u64, u64)>,
}

/// Flat `32×16` screen-tile CSR spatial index over Graph Editor keys and cubic Bézier spans.
///
/// Reuses all internal `Vec` storage across rebuilds so steady-state rebuilds and hit queries
/// allocate `0 B` on the Rust heap.
#[derive(Debug)]
pub struct GraphSpatialIndex {
    width_px: f32,
    pane_top: f32,
    pane_bottom: f32,
    keys: Vec<SpatialKeyEntry>,
    key_counts: [u32; TILE_COUNT],
    key_offsets: [u32; TILE_COUNT + 1],
    key_cursor: [u32; TILE_COUNT],
    key_tile_items: Vec<u32>,
    segments: Vec<SpatialSegmentEntry>,
    seg_counts: [u32; TILE_COUNT],
    seg_offsets: [u32; TILE_COUNT + 1],
    seg_cursor: [u32; TILE_COUNT],
    seg_tile_items: Vec<u32>,
    query_epoch: u32,
    seg_seen_epoch: Vec<u32>,
    cache_key: Option<SpatialCacheKey>,
}

impl Default for GraphSpatialIndex {
    fn default() -> Self {
        Self::new()
    }
}

impl GraphSpatialIndex {
    /// Creates an empty index with zero initial heap allocations.
    pub fn new() -> Self {
        Self {
            width_px: 0.0,
            pane_top: 0.0,
            pane_bottom: 0.0,
            keys: Vec::new(),
            key_counts: [0; TILE_COUNT],
            key_offsets: [0; TILE_COUNT + 1],
            key_cursor: [0; TILE_COUNT],
            key_tile_items: Vec::new(),
            segments: Vec::new(),
            seg_counts: [0; TILE_COUNT],
            seg_offsets: [0; TILE_COUNT + 1],
            seg_cursor: [0; TILE_COUNT],
            seg_tile_items: Vec::new(),
            query_epoch: 0,
            seg_seen_epoch: Vec::new(),
            cache_key: None,
        }
    }

    /// Pre-allocates flat backing vectors for up to `key_cap` keys and `seg_cap` segments.
    pub fn reserve(&mut self, key_cap: usize, seg_cap: usize) {
        self.keys.reserve(key_cap);
        self.key_tile_items.reserve(key_cap);
        self.segments.reserve(seg_cap);
        self.seg_tile_items.reserve(seg_cap.saturating_mul(4));
        self.seg_seen_epoch.reserve(seg_cap);
    }

    #[inline]
    pub fn key_count(&self) -> usize {
        self.keys.len()
    }

    #[inline]
    pub fn segment_count(&self) -> usize {
        self.segments.len()
    }

    #[inline]
    pub(crate) fn is_current(&self, key: &SpatialCacheKey) -> bool {
        self.cache_key.as_ref() == Some(key)
    }

    #[inline]
    pub(crate) fn set_cache_key(&mut self, key: Option<&SpatialCacheKey>) {
        self.cache_key = key.copied();
    }

    /// Clears all entries while preserving heap capacities for `0 B` steady-state rebuilds.
    pub fn begin_build(&mut self, width_px: f32, pane_top: f32, pane_bottom: f32) {
        self.width_px = width_px;
        self.pane_top = pane_top;
        self.pane_bottom = pane_bottom;
        self.keys.clear();
        self.key_counts.fill(0);
        self.segments.clear();
        self.seg_counts.fill(0);
        self.cache_key = None;
    }

    /// Appends a projected key and tallies its screen tile bucket.
    #[inline]
    pub fn push_key(&mut self, mut entry: SpatialKeyEntry) {
        if !entry.x_px.is_finite() || !entry.y_px.is_finite() {
            return;
        }
        entry.order = self.keys.len() as u32;
        let tile = self.point_tile(entry.x_px as f32, entry.y_px as f32);
        self.key_counts[tile] = self.key_counts[tile].saturating_add(1);
        self.keys.push(entry);
    }

    /// Appends a curve segment AABB and tallies every overlapped screen tile bucket.
    #[inline]
    pub fn push_segment(&mut self, mut entry: SpatialSegmentEntry) {
        if !entry.min_x_px.is_finite()
            || !entry.max_x_px.is_finite()
            || !entry.min_y_px.is_finite()
            || !entry.max_y_px.is_finite()
        {
            return;
        }
        entry.order = self.segments.len() as u32;
        let (c0, c1, r0, r1) = self.rect_tiles(
            entry.min_x_px,
            entry.max_x_px,
            entry.min_y_px,
            entry.max_y_px,
        );
        for row in r0..=r1 {
            let base = row * GRID_COLS;
            for col in c0..=c1 {
                self.seg_counts[base + col] = self.seg_counts[base + col].saturating_add(1);
            }
        }
        self.segments.push(entry);
    }

    /// Finalizes the two-pass CSR prefix-sum layout without allocating once capacities are warm.
    pub fn finish_build(&mut self) {
        // Keys CSR
        let mut total_keys = 0u32;
        for tile in 0..TILE_COUNT {
            self.key_offsets[tile] = total_keys;
            self.key_cursor[tile] = total_keys;
            total_keys = total_keys.saturating_add(self.key_counts[tile]);
        }
        self.key_offsets[TILE_COUNT] = total_keys;
        self.key_tile_items.resize(total_keys as usize, 0);
        for idx in 0..self.keys.len() {
            let k = self.keys[idx];
            let tile = self.point_tile(k.x_px as f32, k.y_px as f32);
            let slot = self.key_cursor[tile] as usize;
            if slot < self.key_tile_items.len() {
                self.key_tile_items[slot] = idx as u32;
                self.key_cursor[tile] += 1;
            }
        }

        // Segments CSR
        let mut total_segs = 0u32;
        for tile in 0..TILE_COUNT {
            self.seg_offsets[tile] = total_segs;
            self.seg_cursor[tile] = total_segs;
            total_segs = total_segs.saturating_add(self.seg_counts[tile]);
        }
        self.seg_offsets[TILE_COUNT] = total_segs;
        self.seg_tile_items.resize(total_segs as usize, 0);
        for idx in 0..self.segments.len() {
            let s = self.segments[idx];
            let (c0, c1, r0, r1) = self.rect_tiles(s.min_x_px, s.max_x_px, s.min_y_px, s.max_y_px);
            for row in r0..=r1 {
                let base = row * GRID_COLS;
                for col in c0..=c1 {
                    let tile = base + col;
                    let slot = self.seg_cursor[tile] as usize;
                    if slot < self.seg_tile_items.len() {
                        self.seg_tile_items[slot] = idx as u32;
                        self.seg_cursor[tile] += 1;
                    }
                }
            }
        }

        if self.seg_seen_epoch.len() < self.segments.len() {
            self.seg_seen_epoch.resize(self.segments.len(), 0);
        }
    }

    /// Visits every indexed key inside tiles intersecting the square `radius_px` neighborhood.
    /// Allocates `0 B` and visits each key at most once.
    pub fn query_keys_in_radius(
        &self,
        x_px: f32,
        y_px: f32,
        radius_px: f32,
        mut visit: impl FnMut(&SpatialKeyEntry),
    ) {
        if self.keys.is_empty() || radius_px < 0.0 || !radius_px.is_finite() {
            return;
        }
        let r = radius_px.max(0.0);
        let (c0, c1, r0, r1) = self.rect_tiles(x_px - r, x_px + r, y_px - r, y_px + r);
        for row in r0..=r1 {
            let base = row * GRID_COLS;
            for col in c0..=c1 {
                let tile = base + col;
                let start = self.key_offsets[tile] as usize;
                let end = self.key_offsets[tile + 1] as usize;
                for &idx in &self.key_tile_items[start..end] {
                    visit(&self.keys[idx as usize]);
                }
            }
        }
    }

    /// Visits every indexed curve segment whose AABB overlaps tiles in the `radius_px` neighborhood.
    /// Deduplicates multi-tile segments via a zero-allocation epoch stamp.
    pub fn query_segments_in_radius(
        &mut self,
        x_px: f32,
        y_px: f32,
        radius_px: f32,
        mut visit: impl FnMut(&SpatialSegmentEntry),
    ) {
        if self.segments.is_empty() || radius_px < 0.0 || !radius_px.is_finite() {
            return;
        }
        self.query_epoch = self.query_epoch.wrapping_add(1);
        if self.query_epoch == 0 {
            self.seg_seen_epoch.fill(0);
            self.query_epoch = 1;
        }
        let epoch = self.query_epoch;
        let r = radius_px.max(0.0);
        let (c0, c1, r0, r1) = self.rect_tiles(x_px - r, x_px + r, y_px - r, y_px + r);
        for row in r0..=r1 {
            let base = row * GRID_COLS;
            for col in c0..=c1 {
                let tile = base + col;
                let start = self.seg_offsets[tile] as usize;
                let end = self.seg_offsets[tile + 1] as usize;
                for i in start..end {
                    let idx = self.seg_tile_items[i] as usize;
                    if self.seg_seen_epoch[idx] != epoch {
                        self.seg_seen_epoch[idx] = epoch;
                        visit(&self.segments[idx]);
                    }
                }
            }
        }
    }

    #[inline]
    fn col_of(&self, x: f32) -> usize {
        if self.width_px <= 0.0 || !x.is_finite() {
            return 0;
        }
        let norm = (x / self.width_px).clamp(0.0, 1.0);
        let c = (norm * GRID_COLS as f32) as usize;
        c.min(GRID_COLS - 1)
    }

    #[inline]
    fn row_of(&self, y: f32) -> usize {
        let h = self.pane_bottom - self.pane_top;
        if h <= 0.0 || !y.is_finite() {
            return 0;
        }
        let norm = ((y - self.pane_top) / h).clamp(0.0, 1.0);
        let r = (norm * GRID_ROWS as f32) as usize;
        r.min(GRID_ROWS - 1)
    }

    #[inline]
    fn point_tile(&self, x: f32, y: f32) -> usize {
        self.row_of(y) * GRID_COLS + self.col_of(x)
    }

    #[inline]
    fn rect_tiles(
        &self,
        min_x: f32,
        max_x: f32,
        min_y: f32,
        max_y: f32,
    ) -> (usize, usize, usize, usize) {
        let c0 = self.col_of(min_x.min(max_x));
        let c1 = self.col_of(min_x.max(max_x));
        let r0 = self.row_of(min_y.min(max_y));
        let r1 = self.row_of(min_y.max(max_y));
        (c0, c1, r0, r1)
    }
}
