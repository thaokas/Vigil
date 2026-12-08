use crate::ui::theme::Rgba;
use crate::ui::widgets::{blend_over, scale_alpha, D2DCanvas};
use crate::ui::{AlertLevel, RectF};

/// Opacity of the lower/shared-system commit segment in the `MEM` two-segment bar
/// (matches `design/mockup.html` `.bar i.seg-shared { opacity: .38 }`).
pub const SHARED_SEGMENT_OPACITY: f32 = 0.38;

/// Width of the left solid edge marker added on `AlertLevel::Danger` for colorblind redundancy.
pub const DANGER_EDGE_MARKER_WIDTH: f32 = 3.0;

/// Spacing between 45° diagonal hatch lines added on `AlertLevel::Warn` for colorblind redundancy.
const WARN_HATCH_STEP_PX: f32 = 6.0;

/// Computes normalized `(total_commit_ratio, private_commit_ratio)` in `0.0..=1.0`
/// for the `MEM` two-segment commit pressure bar (`private <= total`).
pub fn compute_mem_commit_ratios(
    commit: u64,
    private_commit: u64,
    commit_limit: u64,
) -> (f32, f32) {
    if commit_limit == 0 {
        return (0.0, 0.0);
    }
    let denom = commit_limit as f64;
    let total = ((commit as f64) / denom).clamp(0.0, 1.0) as f32;
    let private = ((private_commit as f64) / denom).clamp(0.0, total as f64) as f32;
    (total, private)
}

/// Computes pixel width of a single bar fill clamped to `0.0..=rect_width`.
pub fn compute_bar_fill_width(ratio: f32, rect_width: f32) -> f32 {
    if !ratio.is_finite() || !rect_width.is_finite() || rect_width <= 0.0 {
        return 0.0;
    }
    (ratio.clamp(0.0, 1.0) * rect_width).clamp(0.0, rect_width)
}

/// Draws a 4 px sharp-edged single-segment progress bar (0 border radius, 1 Hz hard-cut).
///
/// Includes colorblind-redundant encoding:
/// - `AlertLevel::Warn`: 45° diagonal hatch overlay across the filled region.
/// - `AlertLevel::Danger`: 3 px solid left edge marker (+ optional pulse border).
/// - `AlertLevel::Stale`: dimmed to 40% opacity.
pub fn draw_single_bar(
    canvas: &D2DCanvas<'_>,
    rect: RectF,
    ratio: f32,
    alert: AlertLevel,
    danger_pulse_alpha: Option<f32>,
) {
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }

    let bg = canvas.theme.bg_base;
    let track_color = apply_stale(canvas.theme.track, bg, alert);
    let fill_color = resolve_bar_color(canvas, alert);

    // 1. Track background (0 border radius).
    canvas.fill_rect(rect, track_color);

    // 2. Active fill segment.
    let fill_w = compute_bar_fill_width(ratio, rect.w);
    if fill_w > 0.0 {
        let fill_rect = RectF::new(rect.x, rect.y, fill_w, rect.h);
        canvas.fill_rect(fill_rect, fill_color);
        draw_alert_redundancy(
            canvas,
            rect,
            fill_rect,
            alert,
            fill_color,
            danger_pulse_alpha,
        );
    } else if matches!(alert, AlertLevel::Danger) {
        draw_danger_edge_marker(canvas, rect, fill_color, danger_pulse_alpha);
    }
}

/// Draws the `MEM` two-segment commit pressure bar:
/// - Track = `theme.track`
/// - Lower dim segment (38% opacity) = `total_ratio` (`commit / commit_limit`, shared/system + private)
/// - Upper bright segment (100% opacity) = `private_ratio` (`private_commit_sum / commit_limit`)
pub fn draw_dual_commit_bar(
    canvas: &D2DCanvas<'_>,
    rect: RectF,
    total_ratio: f32,
    private_ratio: f32,
    alert: AlertLevel,
    danger_pulse_alpha: Option<f32>,
) {
    if rect.w <= 0.0 || rect.h <= 0.0 {
        return;
    }

    let bg = canvas.theme.bg_base;
    let track_color = apply_stale(canvas.theme.track, bg, alert);
    let bright_color = resolve_bar_color(canvas, alert);
    let shared_color = blend_over(bright_color, canvas.theme.track, SHARED_SEGMENT_OPACITY);
    let shared_color = apply_stale(shared_color, bg, alert);

    // 1. Track background.
    canvas.fill_rect(rect, track_color);

    // 2. Shared + system total commit segment (dimmer base).
    let clamped_total = if total_ratio.is_finite() {
        total_ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let clamped_private = if private_ratio.is_finite() {
        private_ratio.clamp(0.0, clamped_total)
    } else {
        0.0
    };

    let total_w = compute_bar_fill_width(clamped_total, rect.w);
    let private_w = compute_bar_fill_width(clamped_private, rect.w);

    if total_w > 0.0 {
        let total_rect = RectF::new(rect.x, rect.y, total_w, rect.h);
        canvas.fill_rect(total_rect, shared_color);
    }
    if private_w > 0.0 {
        let priv_rect = RectF::new(rect.x, rect.y, private_w, rect.h);
        canvas.fill_rect(priv_rect, bright_color);
    }

    let active_w = total_w.max(private_w);
    if active_w > 0.0 {
        let active_rect = RectF::new(rect.x, rect.y, active_w, rect.h);
        draw_alert_redundancy(
            canvas,
            rect,
            active_rect,
            alert,
            bright_color,
            danger_pulse_alpha,
        );
    } else if matches!(alert, AlertLevel::Danger) {
        draw_danger_edge_marker(canvas, rect, bright_color, danger_pulse_alpha);
    }
}

fn resolve_bar_color(canvas: &D2DCanvas<'_>, alert: AlertLevel) -> Rgba {
    let base = match alert {
        AlertLevel::Normal | AlertLevel::Stale => canvas.theme.accent,
        AlertLevel::Warn => canvas.theme.warn,
        AlertLevel::Danger => canvas.theme.danger,
    };
    apply_stale(base, canvas.theme.bg_base, alert)
}

#[inline]
fn apply_stale(color: Rgba, bg: Rgba, alert: AlertLevel) -> Rgba {
    if matches!(alert, AlertLevel::Stale) {
        blend_over(color, bg, 0.40)
    } else {
        color
    }
}

fn draw_alert_redundancy(
    canvas: &D2DCanvas<'_>,
    bar_rect: RectF,
    fill_rect: RectF,
    alert: AlertLevel,
    fill_color: Rgba,
    danger_pulse_alpha: Option<f32>,
) {
    match alert {
        AlertLevel::Warn => {
            // Colorblind redundancy: 45° diagonal hatch lines clipped strictly to the filled bar.
            canvas.push_clip(fill_rect);
            let hatch_color = scale_alpha(canvas.theme.bg_base, 0.55);
            let h = fill_rect.h;
            let mut x = fill_rect.x - h;
            let end_x = fill_rect.right() + h;
            while x < end_x {
                canvas.draw_line_aa(x, fill_rect.bottom(), x + h, fill_rect.y, 1.0, hatch_color);
                x += WARN_HATCH_STEP_PX;
            }
            canvas.pop_clip();
        }
        AlertLevel::Danger => {
            draw_danger_edge_marker(canvas, bar_rect, fill_color, danger_pulse_alpha);
        }
        AlertLevel::Normal | AlertLevel::Stale => {}
    }
}

fn draw_danger_edge_marker(
    canvas: &D2DCanvas<'_>,
    bar_rect: RectF,
    danger_color: Rgba,
    danger_pulse_alpha: Option<f32>,
) {
    let alpha = danger_pulse_alpha.unwrap_or(1.0).clamp(0.55, 1.0);
    let marker_color = blend_over(danger_color, canvas.theme.bg_base, alpha);

    // 3 px solid left edge marker (slightly proud vertically so it reads distinctly even at 97%+ fill).
    let marker_w = DANGER_EDGE_MARKER_WIDTH.min(bar_rect.w);
    let marker_rect = RectF::new(bar_rect.x, bar_rect.y - 2.0, marker_w, bar_rect.h + 4.0);
    canvas.fill_rect(marker_rect, marker_color);

    // 1 px subtle dark notch immediately right of the 3 px cap so the marker separates cleanly
    // from a near-full danger bar.
    if bar_rect.w > marker_w + 2.0 {
        canvas.draw_vline(
            bar_rect.x + marker_w,
            bar_rect.y,
            bar_rect.bottom(),
            canvas.theme.bg_base,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mem_commit_ratios_match_mockup_example() {
        const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
        let commit = (29.1 * GIB) as u64;
        let private_commit = (21.2 * GIB) as u64;
        let commit_limit = (38.6 * GIB) as u64;
        let (total, priv_ratio) = compute_mem_commit_ratios(commit, private_commit, commit_limit);
        assert!((total - 0.753886).abs() < 0.002);
        assert!((priv_ratio - 0.549223).abs() < 0.002);
        assert!(priv_ratio <= total);
    }

    #[test]
    fn mem_commit_ratios_clamp_and_handle_zero_limit() {
        assert_eq!(compute_mem_commit_ratios(100, 50, 0), (0.0, 0.0));
        let (total, priv_ratio) = compute_mem_commit_ratios(200, 300, 100);
        assert_eq!(total, 1.0);
        assert_eq!(priv_ratio, 1.0);
    }

    #[test]
    fn single_bar_fill_width_clamps_bounds() {
        assert_eq!(compute_bar_fill_width(0.5, 140.0), 70.0);
        assert_eq!(compute_bar_fill_width(1.5, 140.0), 140.0);
        assert_eq!(compute_bar_fill_width(-0.2, 140.0), 0.0);
        assert_eq!(compute_bar_fill_width(f32::NAN, 140.0), 0.0);
    }
}
