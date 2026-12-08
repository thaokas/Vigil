use crate::ui::theme::{Rgba, ThemeTokens};
use crate::ui::widgets::{blend_over, D2DCanvas};
use crate::ui::RectF;

/// Single core cell width in logical DIPs (`6×12 px`, 0 border radius).
pub const CELL_WIDTH: f32 = 6.0;
/// Single core cell height in logical DIPs (`6×12 px`, 0 border radius).
pub const CELL_HEIGHT: f32 = 12.0;
/// Inter-cell horizontal and vertical gap in logical DIPs (`2 px`).
pub const CELL_GAP: f32 = 2.0;
/// Maximum number of logical cores rendered in the heatmap grid.
pub const MAX_HEATMAP_CORES: usize = 64;

/// Low-brightness cyan blend factor for the `10~40%` tier (`blend_over(accent, track, 0.35)`).
const LOW_CYAN_BLEND_FACTOR: f32 = 0.35;

/// Computes the `(rows, cols)` grid dimensions for `core_count` logical cores (capped at 64):
///
/// - `0` -> `(0, 0)`
/// - `1..=16` -> `(1, core_count)` (`1 × N`)
/// - `17..=32` -> `(2, 16)` (`2 × 16`)
/// - `33..=64` (and `> 64`, capped to 64) -> `(4, 16)` (`4 × 16`)
pub fn heatmap_grid_dims(core_count: u8) -> (usize, usize) {
    let n = (core_count as usize).min(MAX_HEATMAP_CORES);
    if n == 0 {
        (0, 0)
    } else if n <= 16 {
        (1, n)
    } else if n <= 32 {
        (2, 16)
    } else {
        (4, 16)
    }
}

/// Pure layout calculation returning `(width, height)` in logical DIPs for a per-core heatmap
/// with `core_count` logical cores (`6×12 px` cells with `2 px` gaps).
///
/// Examples:
/// - `16` cores (`1×16`) -> `(126.0, 12.0)`
/// - `32` cores (`2×16`) -> `(126.0, 26.0)`
/// - `64` cores (`4×16`) -> `(126.0, 54.0)`
pub fn heatmap_grid_size(core_count: u8) -> (f32, f32) {
    let (rows, cols) = heatmap_grid_dims(core_count);
    if rows == 0 || cols == 0 {
        return (0.0, 0.0);
    }
    let width = (cols as f32) * CELL_WIDTH + ((cols - 1) as f32) * CELL_GAP;
    let height = (rows as f32) * CELL_HEIGHT + ((rows - 1) as f32) * CELL_GAP;
    (width, height)
}

/// Maps a single core utilization percentage (`0.0..=100.0`) onto the 5-tier heatmap palette:
///
/// - `0~10%` (`< 10.0`) -> `theme.track` (`#14161A` in default steel)
/// - `10~40%` (`10.0..40.0`) -> low-brightness cyan (`blend_over(theme.accent, theme.track, 0.35)`)
/// - `40~70%` (`40.0..70.0`) -> `theme.accent` (`#22D3EE`)
/// - `70~90%` (`70.0..=90.0`) -> `theme.warn` (`#F5A524`)
/// - `>90%` (`> 90.0`) -> `theme.danger` (`#FF5A3C`)
pub fn core_heat_color(pct: f32, theme: &ThemeTokens) -> Rgba {
    let v = if pct.is_finite() {
        pct.clamp(0.0, 100.0)
    } else {
        0.0
    };

    if v < 10.0 {
        theme.track
    } else if v < 40.0 {
        blend_over(theme.accent, theme.track, LOW_CYAN_BLEND_FACTOR)
    } else if v < 70.0 {
        theme.accent
    } else if v <= 90.0 {
        theme.warn
    } else {
        theme.danger
    }
}

/// Computes the hard-edged bounding rectangle for core index `core_idx` within a grid anchored
/// at `(origin_x, origin_y)`.
pub fn core_cell_rect(origin_x: f32, origin_y: f32, cols: usize, core_idx: usize) -> RectF {
    let safe_cols = cols.max(1);
    let row = core_idx / safe_cols;
    let col = core_idx % safe_cols;
    let x = origin_x + (col as f32) * (CELL_WIDTH + CELL_GAP);
    let y = origin_y + (row as f32) * (CELL_HEIGHT + CELL_GAP);
    RectF::new(x, y, CELL_WIDTH, CELL_HEIGHT)
}

/// Draws the hard-edged per-core CPU heatmap (0 border radius) at `(origin_x, origin_y)`
/// onto `canvas`. Automatically adapts to `core_count` up to 64 logical cores.
pub fn draw_cpu_heatmap(
    canvas: &D2DCanvas<'_>,
    origin_x: f32,
    origin_y: f32,
    per_core: &[f32],
    core_count: u8,
) {
    let n = (core_count as usize).min(MAX_HEATMAP_CORES);
    let (rows, cols) = heatmap_grid_dims(core_count);
    if n == 0 || rows == 0 || cols == 0 {
        return;
    }

    for idx in 0..n {
        let pct = per_core.get(idx).copied().unwrap_or(0.0);
        let color = core_heat_color(pct, canvas.theme);
        let rect = core_cell_rect(origin_x, origin_y, cols, idx);
        canvas.fill_rect(rect, color);
    }
}

/// Draws a responsive inline per-core CPU heatmap scaled to fill `rect` cleanly (used inside the
/// windowed Pi-style CPU card).
pub fn draw_cpu_heatmap_fitted(
    canvas: &D2DCanvas<'_>,
    rect: RectF,
    per_core: &[f32],
    core_count: u8,
) {
    let n = (core_count as usize).min(MAX_HEATMAP_CORES);
    let (rows, cols) = heatmap_grid_dims(core_count);
    if n == 0 || rows == 0 || cols == 0 || rect.w <= 8.0 || rect.h <= 6.0 {
        return;
    }

    let gap = 2.0f32;
    let cell_w = ((rect.w - ((cols - 1) as f32) * gap) / (cols as f32)).max(2.0);
    let cell_h = ((rect.h - ((rows - 1) as f32) * gap) / (rows as f32)).clamp(4.0, 14.0);
    let total_h = (rows as f32) * cell_h + ((rows - 1) as f32) * gap;
    let start_y = rect.y + ((rect.h - total_h) * 0.5).max(0.0);

    for idx in 0..n {
        let row = idx / cols;
        let col = idx % cols;
        let x = rect.x + (col as f32) * (cell_w + gap);
        let y = start_y + (row as f32) * (cell_h + gap);
        let pct = per_core.get(idx).copied().unwrap_or(0.0);
        let color = core_heat_color(pct, canvas.theme);
        canvas.fill_rect(RectF::new(x, y, cell_w, cell_h), color);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heatmap_grid_size_matches_16_32_and_64_cores() {
        assert_eq!(heatmap_grid_dims(0), (0, 0));
        assert_eq!(heatmap_grid_size(0), (0.0, 0.0));

        // <= 16 cores: 1 x N
        assert_eq!(heatmap_grid_dims(8), (1, 8));
        assert_eq!(heatmap_grid_size(8), (8.0 * 6.0 + 7.0 * 2.0, 12.0));

        assert_eq!(heatmap_grid_dims(16), (1, 16));
        assert_eq!(heatmap_grid_size(16), (126.0, 12.0));

        // 17..=32 cores: 2 x 16
        assert_eq!(heatmap_grid_dims(24), (2, 16));
        assert_eq!(heatmap_grid_size(24), (126.0, 26.0));

        assert_eq!(heatmap_grid_dims(32), (2, 16));
        assert_eq!(heatmap_grid_size(32), (126.0, 26.0));

        // > 32 cores (capped at 64): 4 x 16
        assert_eq!(heatmap_grid_dims(48), (4, 16));
        assert_eq!(heatmap_grid_size(48), (126.0, 54.0));

        assert_eq!(heatmap_grid_dims(64), (4, 16));
        assert_eq!(heatmap_grid_size(64), (126.0, 54.0));

        // > 64 cores clamps to 64 (4 x 16)
        assert_eq!(heatmap_grid_dims(128), (4, 16));
        assert_eq!(heatmap_grid_size(128), (126.0, 54.0));
    }

    #[test]
    fn core_heat_color_covers_all_five_tiers() {
        let theme = ThemeTokens::steel();
        let low_cyan = blend_over(theme.accent, theme.track, LOW_CYAN_BLEND_FACTOR);

        // Tier 0: 0..10% -> #14161A (track)
        assert_eq!(core_heat_color(0.0, &theme), Rgba::rgb(0x14, 0x16, 0x1A));
        assert_eq!(core_heat_color(9.9, &theme), theme.track);
        assert_eq!(core_heat_color(f32::NAN, &theme), theme.track);
        assert_eq!(core_heat_color(-5.0, &theme), theme.track);

        // Tier 1: 10..40% -> dim cyan
        assert_eq!(core_heat_color(10.0, &theme), low_cyan);
        assert_eq!(core_heat_color(39.9, &theme), low_cyan);
        assert_ne!(low_cyan, theme.track);
        assert_ne!(low_cyan, theme.accent);

        // Tier 2: 40..70% -> #22D3EE (accent)
        assert_eq!(core_heat_color(40.0, &theme), Rgba::rgb(0x22, 0xD3, 0xEE));
        assert_eq!(core_heat_color(69.9, &theme), theme.accent);

        // Tier 3: 70..=90% -> #F5A524 (warn)
        assert_eq!(core_heat_color(70.0, &theme), Rgba::rgb(0xF5, 0xA5, 0x24));
        assert_eq!(core_heat_color(90.0, &theme), theme.warn);

        // Tier 4: >90% -> #FF5A3C (danger)
        assert_eq!(core_heat_color(90.1, &theme), Rgba::rgb(0xFF, 0x5A, 0x3C));
        assert_eq!(core_heat_color(100.0, &theme), theme.danger);
    }

    #[test]
    fn core_cell_rect_positions_row_major_with_2px_gap() {
        let r0 = core_cell_rect(10.0, 20.0, 16, 0);
        assert_eq!(r0, RectF::new(10.0, 20.0, 6.0, 12.0));

        let r1 = core_cell_rect(10.0, 20.0, 16, 1);
        assert_eq!(r1, RectF::new(18.0, 20.0, 6.0, 12.0));

        let r16 = core_cell_rect(10.0, 20.0, 16, 16);
        assert_eq!(r16, RectF::new(10.0, 34.0, 6.0, 12.0));

        let r31 = core_cell_rect(10.0, 20.0, 16, 31);
        assert_eq!(r31.right() - 10.0, 126.0);
        assert_eq!(r31.bottom() - 20.0, 26.0);
    }
}
