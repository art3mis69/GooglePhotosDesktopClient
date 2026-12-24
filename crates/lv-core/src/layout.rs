use crate::media::{MediaItem, MonthKey};
use std::ops::Range;

/// Fixed vertical band height in pixels used to cull off-screen tiles.
pub const BAND_HEIGHT: f32 = 320.0;
pub const MIN_ASPECT: f32 = 0.5;
pub const MAX_ASPECT: f32 = 2.5;
pub const HEADER_HEIGHT: f32 = 36.0;

#[derive(Debug, Clone, PartialEq)]
pub struct PlacedTile {
    pub item_index: usize,
    pub item_id: i64,
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

#[derive(Debug, Clone, PartialEq)]
pub struct MonthAnchor {
    pub month: MonthKey,
    pub label: String,
    pub y: f32,
    pub count: usize,
}

#[derive(Debug, Clone, Default)]
pub struct WallLayout {
    pub total_height: f32,
    pub band_height: f32,
    pub months: Vec<MonthAnchor>,
    pub tiles: Vec<PlacedTile>,
    /// Indices into `tiles` bucketed by `floor(tile.y / band_height)..=floor((tile.y + tile.height) / band_height)`.
    pub bands: Vec<Vec<usize>>,
}

impl WallLayout {
    /// Returns deduplicated indices into `self.tiles` intersecting `[scroll_y - overscan, scroll_y + viewport_h + overscan]`.
    pub fn visible_tile_indices(
        &self,
        scroll_y: f32,
        viewport_h: f32,
        overscan: f32,
    ) -> Vec<usize> {
        let range = visible_band_range(
            scroll_y,
            viewport_h,
            overscan,
            self.band_height,
            self.bands.len(),
        );
        let mut seen = vec![false; self.tiles.len()];
        let mut out = Vec::new();
        for band_idx in range {
            for &tile_idx in &self.bands[band_idx] {
                if let Some(flag) = seen.get_mut(tile_idx)
                    && !*flag
                {
                    *flag = true;
                    out.push(tile_idx);
                }
            }
        }
        out
    }
}

pub fn visible_band_range(
    scroll_y: f32,
    viewport_h: f32,
    overscan: f32,
    band_height: f32,
    band_count: usize,
) -> Range<usize> {
    if band_count == 0 || band_height <= 0.0 {
        return 0..0;
    }
    let top = (scroll_y - overscan).max(0.0);
    let bottom = (scroll_y + viewport_h + overscan).max(0.0);
    let start = (top / band_height).floor() as usize;
    let end = (bottom / band_height).ceil() as usize;
    start.min(band_count)..end.min(band_count)
}

/// Computes a justified photo wall grouped by month descending.
/// Each item keeps its clamped aspect ratio so no tile becomes a sliver.
pub fn compute_wall_layout(
    items: &[MediaItem],
    container_width: f32,
    target_row_height: f32,
    gap: f32,
) -> WallLayout {
    let width = container_width.max(120.0);
    let row_h = target_row_height.max(80.0);
    let mut layout = WallLayout {
        total_height: 0.0,
        band_height: BAND_HEIGHT,
        months: Vec::new(),
        tiles: Vec::new(),
        bands: Vec::new(),
    };

    if items.is_empty() {
        return layout;
    }

    // Group contiguous items by MonthKey (items are sorted display_date DESC).
    let mut groups: Vec<(MonthKey, Vec<usize>)> = Vec::new();
    for (idx, item) in items.iter().enumerate() {
        let mk = item.month_key();
        if let Some((last_mk, idxs)) = groups.last_mut()
            && *last_mk == mk
        {
            idxs.push(idx);
            continue;
        }
        groups.push((mk, vec![idx]));
    }

    let mut cursor_y = 0.0_f32;

    for (mk, indices) in groups {
        layout.months.push(MonthAnchor {
            month: mk,
            label: mk.label(),
            y: cursor_y,
            count: indices.len(),
        });
        cursor_y += HEADER_HEIGHT;

        let mut row: Vec<(usize, f32)> = Vec::new();
        let mut aspect_sum = 0.0_f32;

        let flush_row = |row: &[(usize, f32)],
                         aspect_sum: f32,
                         is_last_row: bool,
                         cursor_y: &mut f32,
                         tiles: &mut Vec<PlacedTile>| {
            if row.is_empty() {
                return;
            }
            let total_gap = gap * (row.len().saturating_sub(1) as f32);
            let avail_w = (width - total_gap).max(1.0);
            let fit_h = (avail_w / aspect_sum.max(0.1)).max(1.0);
            let h = if is_last_row {
                fit_h.min(row_h)
            } else {
                let low = (row_h * 0.65).min(fit_h);
                fit_h.clamp(low, row_h * 1.45)
            };

            let mut x = 0.0_f32;
            for &(item_index, ar) in row {
                let tile_w = (h * ar).max(1.0);
                tiles.push(PlacedTile {
                    item_index,
                    item_id: items[item_index].id,
                    x,
                    y: *cursor_y,
                    width: tile_w,
                    height: h,
                });
                x += tile_w + gap;
            }
            *cursor_y += h + gap;
        };

        for item_index in indices {
            let ar = items[item_index]
                .aspect_ratio()
                .clamp(MIN_ASPECT, MAX_ASPECT);
            row.push((item_index, ar));
            aspect_sum += ar;

            let expected_w = aspect_sum * row_h + gap * (row.len().saturating_sub(1) as f32);
            if expected_w >= width {
                flush_row(&row, aspect_sum, false, &mut cursor_y, &mut layout.tiles);
                row.clear();
                aspect_sum = 0.0;
            }
        }

        if !row.is_empty() {
            flush_row(&row, aspect_sum, true, &mut cursor_y, &mut layout.tiles);
        }

        cursor_y += 12.0;
    }

    layout.total_height = cursor_y;
    let band_count = (cursor_y / layout.band_height).ceil().max(1.0) as usize;
    layout.bands = vec![Vec::new(); band_count];

    for (tile_idx, tile) in layout.tiles.iter().enumerate() {
        let start_band = (tile.y / layout.band_height).floor().max(0.0) as usize;
        let end_band = ((tile.y + tile.height) / layout.band_height)
            .floor()
            .max(0.0) as usize;
        let first_band = start_band.min(band_count - 1);
        let last_band = end_band.min(band_count - 1);
        for band in layout.bands.iter_mut().take(last_band + 1).skip(first_band) {
            band.push(tile_idx);
        }
    }

    layout
}
