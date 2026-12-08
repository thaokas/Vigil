use crate::config::LayoutPreset;
use crate::ui::{BlockKind, RectF};

/// Vertical 5-row baselines within the standard 200 px strip (Scheme A).
pub const ROW_L1_LABEL_Y: f32 = 18.0;
pub const ROW_L2_VALUE_Y: f32 = 34.0;
pub const ROW_L3_BAR_TOP_Y: f32 = 92.0;
pub const ROW_L3_BAR_BOTTOM_Y: f32 = 96.0;
pub const ROW_L3_BAR_HEIGHT: f32 = 4.0;
pub const ROW_L4_SPARK_TOP_Y: f32 = 102.0;
pub const ROW_L4_SPARK_BOTTOM_Y: f32 = 142.0;
pub const ROW_L4_SPARK_HEIGHT: f32 = 40.0;
pub const ROW_L5_SUB_Y: f32 = 152.0;

/// Standard 1 px vertical divider bounds (y = 24..176 at 200 px height).
pub const DIVIDER_TOP_Y: f32 = 24.0;
pub const DIVIDER_BOTTOM_Y: f32 = 176.0;

/// Horizontal and vertical margins / inter-block gaps per preset.
pub const FULL_PAD_X: f32 = 24.0;
pub const FULL_PAD_Y: f32 = 16.0;
pub const FULL_GAP: f32 = 12.0;

pub const MINIMAL_PAD_X: f32 = 28.0;
pub const MINIMAL_PAD_Y: f32 = 20.0;
pub const MINIMAL_GAP: f32 = 16.0;

pub const STREAM_PAD_X: f32 = 28.0;
pub const STREAM_PAD_Y: f32 = 20.0;
pub const STREAM_GAP: f32 = 26.0;
pub const STREAM_DIVIDER_HEIGHT: f32 = 44.0;

/// Layout slot assigned to a single block within the strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BlockSlot {
    pub kind: BlockKind,
    pub rect: RectF,
    /// Optional x-coordinate of the 1 px vertical divider preceding this slot.
    pub divider_x: Option<f32>,
}

/// Full geometric layout of the status strip.
#[derive(Clone, Debug, PartialEq)]
pub struct StripLayout {
    pub width: f32,
    pub height: f32,
    pub slots: Vec<BlockSlot>,
}

/// Computes the vertical span `(top_y, bottom_y)` for inter-block dividers at `height`.
/// At the baseline height of `200.0`, this returns `(24.0, 176.0)`.
pub fn divider_y_range(height: f32) -> (f32, f32) {
    if !height.is_finite() || height <= 0.0 {
        return (0.0, 0.0);
    }
    let inset = DIVIDER_TOP_Y.min(height * 0.25);
    (inset, (height - inset).max(inset))
}

/// Computes the centered vertical span `(top_y, bottom_y)` for Scheme C (`Stream`) dividers.
pub fn stream_divider_y_range(height: f32) -> (f32, f32) {
    if !height.is_finite() || height <= 0.0 {
        return (0.0, 0.0);
    }
    let half = (STREAM_DIVIDER_HEIGHT * 0.5).min(height * 0.4);
    let mid = height * 0.5;
    ((mid - half).floor(), (mid + half).floor())
}

/// Computes pixel-aligned geometric slots for the requested `preset` and `active_blocks`.
pub fn compute_layout(
    width: f32,
    height: f32,
    preset: LayoutPreset,
    active_blocks: &[BlockKind],
) -> StripLayout {
    let safe_w = if width.is_finite() && width > 0.0 {
        width
    } else {
        0.0
    };
    let safe_h = if height.is_finite() && height > 0.0 {
        height
    } else {
        0.0
    };

    if safe_w == 0.0 || safe_h == 0.0 || active_blocks.is_empty() {
        return StripLayout {
            width: safe_w,
            height: safe_h,
            slots: Vec::new(),
        };
    }

    match preset {
        LayoutPreset::Full => compute_full(safe_w, safe_h, active_blocks),
        LayoutPreset::Minimal => compute_minimal(safe_w, safe_h, active_blocks),
        LayoutPreset::Stream => compute_stream(safe_w, safe_h, active_blocks),
    }
}

/// Returns the block whose slot rectangle contains `(x, y)`, or `None` in gaps/margins.
pub fn hit_test(layout: &StripLayout, x: f32, y: f32) -> Option<BlockKind> {
    if !x.is_finite() || !y.is_finite() {
        return None;
    }
    layout
        .slots
        .iter()
        .find(|slot| slot.rect.contains(x, y))
        .map(|slot| slot.kind)
}

fn compute_full(width: f32, height: f32, active_blocks: &[BlockKind]) -> StripLayout {
    let has_temp = active_blocks.contains(&BlockKind::Temp);
    let weights: Vec<f32> = active_blocks
        .iter()
        .map(|kind| full_block_weight(*kind, has_temp))
        .collect();

    build_horizontal_slots(
        width,
        height,
        active_blocks,
        &weights,
        FULL_PAD_X,
        FULL_PAD_Y,
        FULL_GAP,
        true,
    )
}

fn full_block_weight(kind: BlockKind, has_temp: bool) -> f32 {
    if has_temp {
        match kind {
            BlockKind::Clock => 160.0,
            BlockKind::Cpu | BlockKind::Mem | BlockKind::Gpu | BlockKind::Net | BlockKind::Disk => {
                124.0
            }
            BlockKind::Temp => 112.0,
            BlockKind::Proc => 416.0,
        }
    } else {
        match kind {
            BlockKind::Clock => 160.0,
            BlockKind::Cpu | BlockKind::Mem | BlockKind::Gpu | BlockKind::Net | BlockKind::Disk => {
                140.0
            }
            BlockKind::Temp => 112.0,
            BlockKind::Proc => 460.0,
        }
    }
}

fn compute_minimal(width: f32, height: f32, active_blocks: &[BlockKind]) -> StripLayout {
    let mut blocks: Vec<BlockKind> = active_blocks
        .iter()
        .copied()
        .filter(|k| {
            matches!(
                k,
                BlockKind::Clock
                    | BlockKind::Cpu
                    | BlockKind::Mem
                    | BlockKind::Gpu
                    | BlockKind::Proc
            )
        })
        .collect();
    if blocks.is_empty() {
        blocks.extend_from_slice(active_blocks);
    }

    let weights: Vec<f32> = blocks
        .iter()
        .map(|kind| match kind {
            BlockKind::Clock => 196.0,
            BlockKind::Cpu | BlockKind::Mem | BlockKind::Gpu => 262.0,
            BlockKind::Proc => 338.0,
            BlockKind::Net | BlockKind::Disk | BlockKind::Temp => 262.0,
        })
        .collect();

    build_horizontal_slots(
        width,
        height,
        &blocks,
        &weights,
        MINIMAL_PAD_X,
        MINIMAL_PAD_Y,
        MINIMAL_GAP,
        true,
    )
}

fn compute_stream(width: f32, height: f32, active_blocks: &[BlockKind]) -> StripLayout {
    let has_clock = active_blocks.contains(&BlockKind::Clock);
    let mut blocks: Vec<BlockKind> = active_blocks
        .iter()
        .copied()
        .filter(|k| {
            matches!(
                k,
                BlockKind::Cpu
                    | BlockKind::Mem
                    | BlockKind::Gpu
                    | BlockKind::Net
                    | BlockKind::Disk
                    | BlockKind::Temp
            )
        })
        .collect();

    if has_clock {
        blocks.push(BlockKind::Clock);
    }
    if blocks.is_empty() {
        blocks.extend_from_slice(active_blocks);
    }

    let weights: Vec<f32> = blocks
        .iter()
        .map(|kind| match kind {
            BlockKind::Clock => 204.0,
            _ => 210.0,
        })
        .collect();

    build_horizontal_slots(
        width,
        height,
        &blocks,
        &weights,
        STREAM_PAD_X,
        STREAM_PAD_Y,
        STREAM_GAP,
        false,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_horizontal_slots(
    width: f32,
    height: f32,
    blocks: &[BlockKind],
    weights: &[f32],
    nominal_pad_x: f32,
    nominal_pad_y: f32,
    nominal_gap: f32,
    divider_before_clock: bool,
) -> StripLayout {
    let n = blocks.len();
    let total_width_px = width.floor() as i32;
    let total_height_px = height.floor() as i32;

    if n == 0 || total_width_px <= 0 || total_height_px <= 0 {
        return StripLayout {
            width,
            height,
            slots: Vec::new(),
        };
    }

    let gap_count = (n.saturating_sub(1)) as i32;
    let mut pad_x = nominal_pad_x.round() as i32;
    let mut gap = nominal_gap.round() as i32;

    // Gracefully shrink margins/gaps if the viewport is extremely narrow so widths never turn negative.
    if total_width_px < 2 * pad_x + gap_count * gap + n as i32 {
        pad_x = ((total_width_px - n as i32) / 20).clamp(0, pad_x);
        let remaining_after_pad = (total_width_px - 2 * pad_x - n as i32).max(0);
        gap = if gap_count > 0 {
            (remaining_after_pad / gap_count).min(gap)
        } else {
            0
        };
    }

    let avail_px = (total_width_px - 2 * pad_x - gap_count * gap).max(0);
    let widths = distribute_integer_widths(avail_px, weights);

    let pad_y = (nominal_pad_y.round() as i32).min(total_height_px / 4);
    let slot_y = pad_y as f32;
    let slot_h = (total_height_px - 2 * pad_y).max(0) as f32;

    let mut slots = Vec::with_capacity(n);
    let mut cursor_x = pad_x;

    for (idx, (&kind, &slot_w)) in blocks.iter().zip(widths.iter()).enumerate() {
        let divider_x = if idx == 0 || (!divider_before_clock && kind == BlockKind::Clock) {
            None
        } else if gap > 0 {
            let prev_right = (cursor_x - gap) as f32;
            Some((prev_right + cursor_x as f32) * 0.5)
        } else {
            Some(cursor_x as f32)
        };

        slots.push(BlockSlot {
            kind,
            rect: RectF::new(cursor_x as f32, slot_y, slot_w as f32, slot_h),
            divider_x,
        });

        cursor_x += slot_w + gap;
    }

    StripLayout {
        width,
        height,
        slots,
    }
}

/// Allocates `total_px` into non-negative integer widths proportional to `weights`
/// using largest-remainder (Hamilton) rounding so the sum equals `total_px` exactly.
fn distribute_integer_widths(total_px: i32, weights: &[f32]) -> Vec<i32> {
    let n = weights.len();
    if n == 0 || total_px <= 0 {
        return vec![0; n];
    }

    let weight_sum: f64 = weights
        .iter()
        .map(|&w| {
            if w.is_finite() && w > 0.0 {
                w as f64
            } else {
                0.0
            }
        })
        .sum();

    let use_equal = weight_sum <= 0.0;
    let denom = if use_equal { n as f64 } else { weight_sum };

    let mut floors = Vec::with_capacity(n);
    let mut remainders = Vec::with_capacity(n);
    let mut allocated = 0i32;

    for (idx, &w) in weights.iter().enumerate() {
        let eff_w = if use_equal {
            1.0
        } else if w.is_finite() && w > 0.0 {
            w as f64
        } else {
            0.0
        };
        let exact = (total_px as f64) * eff_w / denom;
        let fl = exact.floor() as i32;
        floors.push(fl);
        remainders.push((idx, exact - fl as f64));
        allocated += fl;
    }

    let leftover = (total_px - allocated).max(0) as usize;
    remainders.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });

    for &(idx, _) in remainders.iter().take(leftover) {
        floors[idx] += 1;
    }

    floors
}
