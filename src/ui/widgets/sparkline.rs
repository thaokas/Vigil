use crate::ui::format::normalize_sparkline;
use crate::ui::theme::Rgba;
use crate::ui::widgets::{blend_over, scale_alpha, D2DCanvas};
use crate::ui::{AlertLevel, RectF, YAxisScale};

/// Vertical padding inside the sparkline box so 0% and 100% strokes/end-dots never clip.
pub const SPARKLINE_PAD_Y: f32 = 3.0;

/// Size (width and height in DIPs) of the solid square drawn at the newest data point.
pub const SPARKLINE_END_DOT_SIZE: f32 = 2.0;

/// Converts raw history samples into screen-space `(x, y)` points inside `rect` using `T10`'s
/// [`normalize_sparkline`] Y-axis scaling contract.
pub fn compute_sparkline_points(values: &[f32], scale: YAxisScale, rect: RectF) -> Vec<(f32, f32)> {
    if values.is_empty() || rect.w <= 0.0 || rect.h <= 0.0 {
        return Vec::new();
    }

    let normalized = normalize_sparkline(values, scale);
    let pad = SPARKLINE_PAD_Y.min(rect.h * 0.25);
    let usable_h = (rect.h - 2.0 * pad).max(1.0);
    let bottom_y = rect.bottom() - pad;

    // Reserve 1 px on right for the 2x2 end square so it stays cleanly inside `rect`.
    let usable_w = (rect.w - 1.0).max(1.0);
    let denom = (normalized.len().saturating_sub(1)).max(1) as f32;

    normalized
        .into_iter()
        .enumerate()
        .map(|(idx, norm)| {
            let x = if values.len() == 1 {
                rect.x + usable_w
            } else {
                rect.x + (idx as f32 / denom) * usable_w
            };
            let y = bottom_y - norm.clamp(0.0, 1.0) * usable_h;
            (x, y)
        })
        .collect()
}

/// Draws a 60-point 1 px polyline (zero area fill) with a 2×2 solid square at the newest sample.
pub fn draw_sparkline(
    canvas: &D2DCanvas<'_>,
    rect: RectF,
    values: &[f32],
    scale: YAxisScale,
    alert: AlertLevel,
) {
    let points = compute_sparkline_points(values, scale, rect);
    if points.is_empty() {
        return;
    }

    let (line_color, dot_color) = resolve_sparkline_colors(canvas, alert);

    if points.len() >= 2 {
        canvas.draw_polyline(&points, canvas.one_px(), line_color);
    }

    if let Some(&(lx, ly)) = points.last() {
        let half = SPARKLINE_END_DOT_SIZE * 0.5;
        let dot_rect = RectF::new(
            (lx - half).clamp(rect.x, (rect.right() - SPARKLINE_END_DOT_SIZE).max(rect.x)),
            (ly - half).clamp(rect.y, (rect.bottom() - SPARKLINE_END_DOT_SIZE).max(rect.y)),
            SPARKLINE_END_DOT_SIZE,
            SPARKLINE_END_DOT_SIZE,
        );
        canvas.fill_rect(dot_rect, dot_color);
    }
}

/// Draws a Pi-style editorial area chart with faint horizontal reference rules, translucent area
/// fill, crisp 1.4 px polyline, and a 3×3 endpoint marker.
pub fn draw_pi_area_chart(
    canvas: &D2DCanvas<'_>,
    rect: RectF,
    values: &[f32],
    scale: YAxisScale,
    alert: AlertLevel,
    card_bg: Rgba,
) {
    if rect.w <= 8.0 || rect.h <= 8.0 {
        return;
    }

    // Subtle horizontal chart gridlines (matching pi.dev `--chart-grid-line`).
    let grid_color = blend_over(canvas.theme.line_hair, card_bg, 0.48);
    for frac in [0.25f32, 0.50, 0.75] {
        let gy = rect.y + rect.h * frac;
        canvas.draw_hline(rect.x, rect.right(), gy, grid_color);
    }
    // Baseline rule.
    canvas.draw_hline(
        rect.x,
        rect.right(),
        rect.bottom() - canvas.one_px(),
        canvas.theme.line_hair,
    );

    let points = compute_sparkline_points(values, scale, rect);
    if points.is_empty() {
        return;
    }

    let (stroke_base, dot_color) = resolve_sparkline_colors(canvas, alert);
    let stroke_color = match alert {
        AlertLevel::Normal => canvas.theme.accent,
        _ => stroke_base,
    };
    let fill_alpha = if canvas.theme.is_light { 0.14 } else { 0.18 };
    let area_color = scale_alpha(stroke_color, fill_alpha);

    if points.len() >= 2 {
        let baseline_y = (rect.bottom() - 1.0).max(rect.y);
        canvas.fill_area_under_polyline(&points, baseline_y, area_color);
        canvas.draw_polyline(&points, (1.4 * canvas.one_px()).max(1.3), stroke_color);
    }

    if let Some(&(lx, ly)) = points.last() {
        let sz = 3.0;
        let half = sz * 0.5;
        let dot_rect = RectF::new(
            (lx - half).clamp(rect.x, (rect.right() - sz).max(rect.x)),
            (ly - half).clamp(rect.y, (rect.bottom() - sz).max(rect.y)),
            sz,
            sz,
        );
        canvas.fill_rect(dot_rect, dot_color);
    }
}

/// Draws a Pi-style dual-series chart (e.g. Network Rx in `color1` + Tx in `color2`) sharing one
/// dynamic Y-axis scale so both channels are directly comparable.
#[allow(clippy::too_many_arguments)]
pub fn draw_pi_dual_chart(
    canvas: &D2DCanvas<'_>,
    rect: RectF,
    series1: &[f32],
    series2: &[f32],
    min_floor: f32,
    color1: Rgba,
    color2: Rgba,
    card_bg: Rgba,
) {
    if rect.w <= 8.0 || rect.h <= 8.0 {
        return;
    }

    let grid_color = blend_over(canvas.theme.line_hair, card_bg, 0.48);
    for frac in [0.33f32, 0.66] {
        let gy = rect.y + rect.h * frac;
        canvas.draw_hline(rect.x, rect.right(), gy, grid_color);
    }
    canvas.draw_hline(
        rect.x,
        rect.right(),
        rect.bottom() - canvas.one_px(),
        canvas.theme.line_hair,
    );

    let max1 = series1
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .fold(0.0f32, f32::max);
    let max2 = series2
        .iter()
        .copied()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .fold(0.0f32, f32::max);
    let shared_peak = (max1.max(max2) * 1.15).max(min_floor.max(1.0));

    let pad = SPARKLINE_PAD_Y.min(rect.h * 0.25);
    let usable_h = (rect.h - 2.0 * pad).max(1.0);
    let bottom_y = rect.bottom() - pad;
    let usable_w = (rect.w - 1.0).max(1.0);

    let to_points = |vals: &[f32]| -> Vec<(f32, f32)> {
        if vals.is_empty() {
            return Vec::new();
        }
        let denom = (vals.len().saturating_sub(1)).max(1) as f32;
        vals.iter()
            .enumerate()
            .map(|(i, &v)| {
                let norm = if v.is_finite() && v > 0.0 {
                    (v / shared_peak).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let x = if vals.len() == 1 {
                    rect.x + usable_w
                } else {
                    rect.x + (i as f32 / denom) * usable_w
                };
                let y = bottom_y - norm * usable_h;
                (x, y)
            })
            .collect()
    };

    let pts2 = to_points(series2);
    let pts1 = to_points(series1);
    let baseline_y = (rect.bottom() - 1.0).max(rect.y);

    if pts2.len() >= 2 {
        canvas.fill_area_under_polyline(&pts2, baseline_y, scale_alpha(color2, 0.12));
        canvas.draw_polyline(&pts2, 1.2, color2);
    }
    if pts1.len() >= 2 {
        canvas.fill_area_under_polyline(&pts1, baseline_y, scale_alpha(color1, 0.16));
        canvas.draw_polyline(&pts1, 1.5, color1);
    }

    for (pts, col) in [(&pts2, color2), (&pts1, color1)] {
        if let Some(&(lx, ly)) = pts.last() {
            let sz = 2.5;
            let half = sz * 0.5;
            canvas.fill_rect(
                RectF::new(
                    (lx - half).clamp(rect.x, (rect.right() - sz).max(rect.x)),
                    (ly - half).clamp(rect.y, (rect.bottom() - sz).max(rect.y)),
                    sz,
                    sz,
                ),
                col,
            );
        }
    }
}

fn resolve_sparkline_colors(canvas: &D2DCanvas<'_>, alert: AlertLevel) -> (Rgba, Rgba) {
    let bg = canvas.theme.bg_base;
    match alert {
        AlertLevel::Normal => (scale_alpha(canvas.theme.accent, 0.62), canvas.theme.accent),
        AlertLevel::Warn => (scale_alpha(canvas.theme.warn, 0.72), canvas.theme.warn),
        AlertLevel::Danger => (scale_alpha(canvas.theme.danger, 0.90), canvas.theme.danger),
        AlertLevel::Stale => {
            let dot = blend_over(canvas.theme.accent, bg, 0.40);
            let line = blend_over(canvas.theme.accent, bg, 0.40 * 0.62);
            (line, dot)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparkline_fixed_pct_preserves_absolute_vertical_scale() {
        let rect = RectF::new(0.0, 102.0, 140.0, 40.0);
        let pts = compute_sparkline_points(&[50.0, 100.0, 0.0], YAxisScale::FixedPct, rect);
        assert_eq!(pts.len(), 3);
        // x spans from 0 to ~139
        assert!((pts[0].0 - 0.0).abs() < 1e-4);
        assert!((pts[2].0 - 139.0).abs() < 1e-4);
        // 100% -> top + pad = 105.0, 0% -> bottom - pad = 139.0, 50% -> midpoint = 122.0
        assert!((pts[1].1 - 105.0).abs() < 1e-4);
        assert!((pts[2].1 - 139.0).abs() < 1e-4);
        assert!((pts[0].1 - 122.0).abs() < 1e-4);
    }

    #[test]
    fn sparkline_handles_empty_and_single_point() {
        let rect = RectF::new(10.0, 100.0, 100.0, 36.0);
        assert!(compute_sparkline_points(&[], YAxisScale::FixedPct, rect).is_empty());

        let single = compute_sparkline_points(&[65.0], YAxisScale::FixedTemp, rect);
        assert_eq!(single.len(), 1);
        assert!((single[0].0 - 109.0).abs() < 1e-4);
        assert!((single[0].1 - 118.0).abs() < 1e-4);
    }
}
