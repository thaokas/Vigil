use windows::Win32::Graphics::Direct2D::D2D1_BRUSH_PROPERTIES;

use crate::config::{Config, LayoutPreset};
use crate::metrics::{FrameData, NvmlStatus, Snapshot};
use crate::ui::format::{
    format_bytes_compact, format_gb_pair, format_rate_split, format_uptime, BlockAlerts,
    DEFAULT_RATE_MIN_FLOOR_BPS,
};
use crate::ui::layout::{divider_y_range, stream_divider_y_range, StripLayout, ROW_L3_BAR_HEIGHT};
use crate::ui::renderer::{draw_scheme_a_slots, D2DRenderer};
use crate::ui::theme::Rgba;
use crate::ui::widgets::bar::compute_mem_commit_ratios;
use crate::ui::widgets::metric_cell::{
    compute_net_bar_ratio, draw_standard_metric_cell, format_clock_date, format_cpu_sub,
    format_disk_sub, format_mem_sub, format_net_sub, format_pct_0dp, format_pct_1dp,
    format_temp_sub, BarKind, MetricCellStyle, MetricRowBaselines,
};
use crate::ui::widgets::proc_table::{draw_proc_table_with_options, ProcTableOptions};
use crate::ui::widgets::{blend_over, D2DCanvas, TextAlign, TextStyle, TextWeight};
use crate::ui::{AlertLevel, BlockKind, RectF, RenderError, RenderState, YAxisScale};

const BASE_STRIP_HEIGHT: f32 = 200.0;

/// Scheme B (`LayoutPreset::Minimal`) baseline row coordinates at 200 px height
/// (matches `design/mockup.html` `.strip.b`: 20 px vertical padding, 56 px value, 40 px sparkline).
pub const MINIMAL_L1_LABEL_Y: f32 = 20.0;
pub const MINIMAL_L2_VALUE_Y: f32 = 34.0;
pub const MINIMAL_L3_BAR_Y: f32 = 102.0;
pub const MINIMAL_L4_SPARK_Y: f32 = 114.0;
pub const MINIMAL_L4_SPARK_H: f32 = 40.0;
pub const MINIMAL_L5_SUB_Y: f32 = 164.0;

/// Scheme B (`Minimal`) font sizes: 56 px main value, 16 px unit, 12 px label, 11 px sub.
pub const MINIMAL_VALUE_FONT_PX: f32 = 56.0;
pub const MINIMAL_UNIT_FONT_PX: f32 = 16.0;

/// Scheme C (`Stream`) typography sizes matching `design/mockup.html` `.strip.c`.
pub const STREAM_TAG_FONT_PX: f32 = 10.0;
pub const STREAM_VALUE_FONT_PX: f32 = 52.0;
pub const STREAM_UNIT_FONT_PX: f32 = 15.0;
pub const STREAM_CLOCK_FONT_PX: f32 = 34.0;
pub const STREAM_META_FONT_PX: f32 = 10.0;
const STREAM_TAG_GAP_PX: f32 = 8.0;
const STREAM_MIN_VALUE_FONT_PX: f32 = 28.0;

/// Data model for a single Scheme C (`Stream`) numeric item (`TAG` + `VALUE` + optional `UNIT`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StreamItemData {
    pub tag: &'static str,
    pub value: String,
    pub unit: Option<&'static str>,
}

/// Renders a frame through `D2DRenderer` using the layout preset configured in
/// `config.layout.preset` (`Full` / `Minimal` / `Stream`), reusing `D2DRenderer`'s device,
/// container chrome, and 1 Hz redraw gate.
pub fn render_preset(
    renderer: &mut D2DRenderer,
    frame: &FrameData,
    config: &Config,
    state: &RenderState,
) -> Result<bool, RenderError> {
    renderer.render_with(
        frame,
        config,
        state,
        |canvas, strip_layout, alerts, logical_w, logical_h| {
            draw_preset_slots(
                canvas,
                strip_layout,
                frame,
                config,
                state,
                alerts,
                logical_w,
                logical_h,
            );
        },
    )
}

/// Dispatches slot rendering to Scheme A (`Full`), Scheme B (`Minimal`), or Scheme C (`Stream`).
#[allow(clippy::too_many_arguments)]
pub fn draw_preset_slots(
    canvas: &mut D2DCanvas<'_>,
    strip_layout: &StripLayout,
    frame: &FrameData,
    config: &Config,
    state: &RenderState,
    alerts: &BlockAlerts,
    logical_w: f32,
    logical_h: f32,
) {
    match config.layout.preset {
        LayoutPreset::Full => {
            draw_scheme_a_slots(
                canvas,
                strip_layout,
                frame,
                config,
                state,
                alerts,
                logical_h,
            );
        }
        LayoutPreset::Minimal => {
            draw_scheme_b_slots(
                canvas,
                strip_layout,
                frame,
                config,
                state,
                alerts,
                logical_h,
            );
        }
        LayoutPreset::Stream => {
            draw_scheme_c_slots(
                canvas,
                strip_layout,
                frame,
                config,
                state,
                alerts,
                logical_w,
                logical_h,
            );
        }
    }
}

/// Computes Scheme B (`LayoutPreset::Minimal`) 5-row vertical baselines for `strip_h`.
/// At `200.0` px height, preserves the 40 px sparkline and 56 px value budget with ~35% breathing room.
pub fn minimal_row_baselines(strip_h: f32) -> MetricRowBaselines {
    let scale = if strip_h.is_finite() && strip_h > 0.0 {
        strip_h / BASE_STRIP_HEIGHT
    } else {
        1.0
    };
    if (scale - 1.0).abs() < 1e-3 {
        MetricRowBaselines {
            l1_label_y: MINIMAL_L1_LABEL_Y,
            l2_value_y: MINIMAL_L2_VALUE_Y,
            l3_bar_y: MINIMAL_L3_BAR_Y,
            l3_bar_h: ROW_L3_BAR_HEIGHT,
            l4_spark_y: MINIMAL_L4_SPARK_Y,
            l4_spark_h: MINIMAL_L4_SPARK_H,
            l5_sub_y: MINIMAL_L5_SUB_Y,
        }
    } else {
        MetricRowBaselines {
            l1_label_y: (MINIMAL_L1_LABEL_Y * scale).round(),
            l2_value_y: (MINIMAL_L2_VALUE_Y * scale).round(),
            l3_bar_y: (MINIMAL_L3_BAR_Y * scale).round(),
            l3_bar_h: ROW_L3_BAR_HEIGHT,
            l4_spark_y: (MINIMAL_L4_SPARK_Y * scale).round(),
            l4_spark_h: (MINIMAL_L4_SPARK_H * scale).max(18.0).round(),
            l5_sub_y: (MINIMAL_L5_SUB_Y * scale).round(),
        }
    }
}

/// Returns the [`MetricCellStyle`] for Scheme B (`56 px` value, `16 px` unit).
pub const fn minimal_cell_style() -> MetricCellStyle {
    MetricCellStyle {
        value_size: MINIMAL_VALUE_FONT_PX,
        unit_size: MINIMAL_UNIT_FONT_PX,
        label_size: 12.0,
        sub_size: 11.0,
    }
}

/// Formats Scheme B's wider GPU sub-reading (`8.4/16GB · 62°C · 118W` when NVML is active,
/// matching `design/mockup.html` `.strip.b`).
pub fn format_minimal_gpu_sub(vram_used: u64, vram_total: u64, nvml: NvmlStatus) -> String {
    let vram = if vram_total > 0 {
        Some(format_gb_pair(vram_used, vram_total))
    } else if vram_used > 0 {
        Some(format_bytes_compact(vram_used))
    } else {
        None
    };

    let suffix = match nvml {
        NvmlStatus::Active { temp_c, power_w } => {
            if power_w.is_finite() && power_w > 0.0 {
                Some(format!("{temp_c}°C · {:.0}W", power_w))
            } else {
                Some(format!("{temp_c}°C"))
            }
        }
        NvmlStatus::Sleeping => Some("SLEEP".to_string()),
        NvmlStatus::Unavailable => None,
    };

    match (vram, suffix) {
        (Some(v), Some(s)) => format!("{v} · {s}"),
        (Some(v), None) => v,
        (None, Some(s)) => s,
        (None, None) => "--".to_string(),
    }
}

/// Draws Scheme B · 极简版 (`LayoutPreset::Minimal`, `design/mockup.html` `.strip.b`):
/// - 5 slots: `CLOCK (196 px)` | `CPU (262 px)` | `MEM (262 px)` | `GPU 3D (262 px)` | `TOP 3 (remaining)`
/// - 56 px main digits (`16 px` unit), 40 px sparklines, dual-segment commit bar on `MEM`,
///   and aggregated Top 3 process rows.
pub fn draw_scheme_b_slots(
    canvas: &mut D2DCanvas<'_>,
    strip_layout: &StripLayout,
    frame: &FrameData,
    config: &Config,
    state: &RenderState,
    alerts: &BlockAlerts,
    logical_h: f32,
) {
    let has_oled_shift = apply_oled_transform(canvas, state.oled_offset);
    let (div_top, div_bottom) = divider_y_range(logical_h);
    let rows = minimal_row_baselines(logical_h);
    let style = minimal_cell_style();

    for slot in &strip_layout.slots {
        if let Some(dx) = slot.divider_x {
            canvas.draw_vline(dx, div_top, div_bottom, canvas.theme.line_hair);
        }

        let alert = alerts.get(slot.kind);
        draw_slot_frame(canvas, slot.rect, slot.kind, alert, state);

        match slot.kind {
            BlockKind::Clock => {
                draw_minimal_clock_cell(canvas, slot.rect, rows, frame, alert);
            }
            BlockKind::Cpu => {
                let val_str = format_pct_1dp(frame.snap.cpu.total_pct);
                let sub_str = format_cpu_sub(&frame.snap);
                let hist: Vec<f32> = frame.hist.cpu.iter().collect();
                draw_standard_metric_cell(
                    canvas,
                    slot.rect,
                    rows,
                    style,
                    "CPU",
                    None,
                    &val_str,
                    Some("%"),
                    BarKind::Single((frame.snap.cpu.total_pct / 100.0).clamp(0.0, 1.0)),
                    &hist,
                    YAxisScale::FixedPct,
                    &sub_str,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Mem => {
                let mem_pct = compute_mem_pct(&frame.snap);
                let val_str = format_pct_1dp(mem_pct);
                let (total_commit, private_commit) = compute_mem_commit_ratios(
                    frame.snap.mem.commit,
                    frame.snap.mem.private_commit_sum,
                    frame.snap.mem.commit_limit,
                );
                let sub_str = format_mem_sub(&frame.snap);
                let hist: Vec<f32> = frame.hist.mem.iter().collect();
                draw_standard_metric_cell(
                    canvas,
                    slot.rect,
                    rows,
                    style,
                    "MEM",
                    None,
                    &val_str,
                    Some("%"),
                    BarKind::DualCommit {
                        total: total_commit,
                        private: private_commit,
                    },
                    &hist,
                    YAxisScale::FixedPct,
                    &sub_str,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Gpu => {
                let (util, sub_str) = resolve_minimal_gpu(&frame.snap);
                let val_str = format_pct_0dp(util);
                let hist: Vec<f32> = frame.hist.gpu.iter().collect();
                draw_standard_metric_cell(
                    canvas,
                    slot.rect,
                    rows,
                    style,
                    "GPU 3D",
                    None,
                    &val_str,
                    Some("%"),
                    BarKind::Single((util / 100.0).clamp(0.0, 1.0)),
                    &hist,
                    YAxisScale::FixedPct,
                    &sub_str,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Net => {
                let (num_str, unit_str) = format_rate_split(frame.snap.net.rx_bps);
                let bar_ratio = compute_net_bar_ratio(&frame.snap, config);
                let sub_str = format_net_sub(&frame.snap, config);
                let hist: Vec<f32> = frame.hist.net_rx_bps.iter().collect();
                draw_standard_metric_cell(
                    canvas,
                    slot.rect,
                    rows,
                    style,
                    "NET",
                    Some(unit_str),
                    &num_str,
                    None,
                    BarKind::Single(bar_ratio),
                    &hist,
                    YAxisScale::DynamicRate {
                        min_floor: DEFAULT_RATE_MIN_FLOOR_BPS,
                    },
                    &sub_str,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Disk => {
                let val_str = format_pct_0dp(frame.snap.disk.busy_pct);
                let sub_str = format_disk_sub(&frame.snap);
                let hist: Vec<f32> = frame.hist.disk_busy.iter().collect();
                draw_standard_metric_cell(
                    canvas,
                    slot.rect,
                    rows,
                    style,
                    "DISK",
                    None,
                    &val_str,
                    Some("%"),
                    BarKind::Single((frame.snap.disk.busy_pct / 100.0).clamp(0.0, 1.0)),
                    &hist,
                    YAxisScale::FixedPct,
                    &sub_str,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Temp => {
                let (val_str, unit, bar_ratio) = resolve_temp_display(&frame.snap);
                let sub_str = format_temp_sub(&frame.snap);
                let hist: Vec<f32> = frame.hist.temp.iter().collect();
                draw_standard_metric_cell(
                    canvas,
                    slot.rect,
                    rows,
                    style,
                    "TEMP",
                    None,
                    &val_str,
                    unit,
                    BarKind::Single(bar_ratio),
                    &hist,
                    YAxisScale::FixedTemp,
                    &sub_str,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Proc => {
                draw_proc_table_with_options(
                    canvas,
                    slot.rect,
                    logical_h,
                    frame,
                    config,
                    alert,
                    ProcTableOptions {
                        title: "TOP 3",
                        subtitle: None,
                        show_header: false,
                        max_rows: Some(3),
                        compact_summary: true,
                    },
                );
            }
        }
    }

    if has_oled_shift {
        restore_identity_transform(canvas);
    }
}

/// Extracts Scheme C (`Stream`) `(TAG, VALUE, UNIT)` data binding for a metric block,
/// matching `design/mockup.html` `.strip.c`.
pub fn format_stream_item(kind: BlockKind, snap: &Snapshot) -> Option<StreamItemData> {
    match kind {
        BlockKind::Cpu => Some(StreamItemData {
            tag: "CPU",
            value: format_pct_1dp(snap.cpu.total_pct),
            unit: Some("%"),
        }),
        BlockKind::Mem => Some(StreamItemData {
            tag: "MEM",
            value: format_pct_1dp(compute_mem_pct(snap)),
            unit: Some("%"),
        }),
        BlockKind::Gpu => {
            let util = active_gpu_util(snap);
            Some(StreamItemData {
                tag: "GPU",
                value: format_pct_0dp(util),
                unit: Some("%"),
            })
        }
        BlockKind::Net => {
            let (value, unit) = format_rate_split(snap.net.rx_bps);
            Some(StreamItemData {
                tag: "NET",
                value,
                unit: Some(unit),
            })
        }
        BlockKind::Disk => Some(StreamItemData {
            tag: "DISK",
            value: format_pct_0dp(snap.disk.busy_pct),
            unit: Some("%"),
        }),
        BlockKind::Temp => {
            let (value, unit, _) = resolve_temp_display(snap);
            Some(StreamItemData {
                tag: "TEMP",
                value,
                unit,
            })
        }
        BlockKind::Clock | BlockKind::Proc => None,
    }
}

/// Formats compact uptime without the `"UP "` prefix for Scheme C's right clock metadata
/// (e.g. `"3d 04h"`, `"4h 05m"`, `"12m"`).
pub fn format_stream_uptime(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;

    if days > 0 {
        format!("{days}d {hours:02}h")
    } else if hours > 0 {
        format!("{hours}h {mins:02}m")
    } else {
        format!("{mins}m")
    }
}

/// Formats Scheme C's right-aligned host + uptime line (e.g. `"THALATTA · 3d 04h"`),
/// matching `design/mockup.html` `.strip.c .right .d`.
pub fn format_stream_clock_meta(snap: &Snapshot) -> String {
    let host_upper = snap.hostname.trim().to_ascii_uppercase();
    let uptime = format_stream_uptime(snap.uptime_s);
    if host_upper.is_empty() {
        uptime
    } else {
        format!("{host_upper} · {uptime}")
    }
}

/// Draws Scheme C · 数字流版 (`LayoutPreset::Stream`, `design/mockup.html` `.strip.c`):
/// - Vertically centered single-row large number band (`28 px` horizontal padding)
/// - `CPU` | `MEM` | `GPU` | `NET` | `DISK` (+ `TEMP` when temp bridge reports) separated by
///   centered `44 px` tall `1 px` vertical hairlines
/// - `52 px` numbers (`15 px` units), `10 px` uppercase tags, and right-aligned `34 px` clock
///   with `HOSTNAME · UPTIME` below.
#[allow(clippy::too_many_arguments)]
pub fn draw_scheme_c_slots(
    canvas: &mut D2DCanvas<'_>,
    strip_layout: &StripLayout,
    frame: &FrameData,
    config: &Config,
    state: &RenderState,
    alerts: &BlockAlerts,
    _logical_w: f32,
    logical_h: f32,
) {
    let has_oled_shift = apply_oled_transform(canvas, state.oled_offset);
    let (div_top, div_bottom) = stream_divider_y_range(logical_h);

    for slot in &strip_layout.slots {
        if let Some(dx) = slot.divider_x {
            canvas.draw_vline(dx, div_top, div_bottom, canvas.theme.line_hair);
        }

        let alert = alerts.get(slot.kind);
        let frame_rect = stream_highlight_rect(slot.rect, logical_h);
        draw_slot_frame(canvas, frame_rect, slot.kind, alert, state);

        match slot.kind {
            BlockKind::Clock => {
                draw_stream_clock_slot(canvas, slot.rect, logical_h, frame, alert);
            }
            BlockKind::Proc => {
                draw_proc_table_with_options(
                    canvas,
                    slot.rect,
                    logical_h,
                    frame,
                    config,
                    alert,
                    ProcTableOptions {
                        title: "TOP 3",
                        subtitle: None,
                        show_header: false,
                        max_rows: Some(3),
                        compact_summary: true,
                    },
                );
            }
            kind => {
                if let Some(item) = format_stream_item(kind, &frame.snap) {
                    draw_stream_metric_slot(canvas, slot.rect, logical_h, &item, alert);
                }
            }
        }
    }

    if has_oled_shift {
        restore_identity_transform(canvas);
    }
}

fn draw_minimal_clock_cell(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    rows: MetricRowBaselines,
    frame: &FrameData,
    alert: AlertLevel,
) {
    let bg = canvas.theme.bg_base;
    let label_color = maybe_stale(canvas.theme.text_label, bg, alert);
    let primary_color = maybe_stale(canvas.theme.text_primary, bg, alert);
    let secondary_color = maybe_stale(canvas.theme.text_secondary, bg, alert);
    let colon_color = maybe_stale(blend_over(canvas.theme.accent, bg, 0.85), bg, alert);
    let host_color = maybe_stale(
        blend_over(canvas.theme.text_secondary, canvas.theme.text_label, 0.35),
        bg,
        alert,
    );

    // L1: LOCAL (+ optional STALE badge)
    canvas.draw_text(
        "LOCAL",
        RectF::new(slot_rect.x, rows.l1_label_y, slot_rect.w, 16.0),
        TextStyle::sans(12.0, TextWeight::Medium)
            .with_letter_spacing(0.09)
            .with_ellipsis(true),
        label_color,
    );
    if matches!(alert, AlertLevel::Stale) {
        canvas.draw_text(
            "STALE",
            RectF::new(slot_rect.x, rows.l1_label_y + 1.0, slot_rect.w, 15.0),
            TextStyle::mono(10.0, TextWeight::Medium)
                .with_align(TextAlign::Right)
                .with_letter_spacing(0.06)
                .with_ellipsis(false),
            canvas.theme.text_label,
        );
    }

    // L2: HH:MM (44 px mono, accent colon, aligned cleanly inside 196 px slot)
    let wt = frame.snap.wall_time;
    let hh = format!("{:02}", wt.hour);
    let mm = format!("{:02}", wt.minute);
    canvas.draw_clock_time(
        &hh,
        &mm,
        slot_rect.x,
        rows.l2_value_y + 2.0,
        slot_rect.w,
        44.0,
        primary_color,
        colon_color,
    );

    // Date line (`YYYY-MM-DD 周X`)
    let date_str = format_clock_date(wt);
    let date_y = rows.l3_bar_y - 4.0;
    canvas.draw_text(
        &date_str,
        RectF::new(slot_rect.x, date_y, slot_rect.w, 16.0),
        TextStyle::sans(11.0, TextWeight::Regular)
            .with_letter_spacing(0.04)
            .with_ellipsis(true),
        secondary_color,
    );

    // Bottom host + uptime line aligned with L5 baseline
    let host_upper = frame.snap.hostname.trim().to_ascii_uppercase();
    let uptime = format_uptime(frame.snap.uptime_s);
    let host_style = TextStyle::mono(10.0, TextWeight::Medium)
        .with_letter_spacing(0.12)
        .with_ellipsis(true);
    let uptime_style = TextStyle::mono(10.0, TextWeight::Regular)
        .with_letter_spacing(0.10)
        .with_ellipsis(true);

    if host_upper.is_empty() {
        canvas.draw_text(
            &uptime,
            RectF::new(slot_rect.x, rows.l5_sub_y, slot_rect.w, 16.0),
            uptime_style,
            label_color,
        );
    } else {
        let suffix = format!(" · {uptime}");
        let (suffix_w, _) = canvas.measure_text(&suffix, uptime_style, slot_rect.w, 16.0);
        let max_host_w = (slot_rect.w - suffix_w).max(24.0);
        let (host_w, _) = canvas.measure_text(&host_upper, host_style, max_host_w, 16.0);
        let clamped_host_w = host_w.min(max_host_w);

        canvas.draw_text(
            &host_upper,
            RectF::new(slot_rect.x, rows.l5_sub_y, clamped_host_w + 1.0, 16.0),
            host_style,
            host_color,
        );
        let rem_w = (slot_rect.w - clamped_host_w).max(0.0);
        if rem_w > 8.0 {
            canvas.draw_text(
                &suffix,
                RectF::new(slot_rect.x + clamped_host_w, rows.l5_sub_y, rem_w, 16.0),
                uptime_style,
                label_color,
            );
        }
    }
}

fn draw_stream_metric_slot(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    item: &StreamItemData,
    alert: AlertLevel,
) {
    let bg = canvas.theme.bg_base;
    let tag_color = maybe_stale(canvas.theme.text_label, bg, alert);
    let val_color = resolve_value_color(canvas, alert);
    let unit_color = maybe_stale(canvas.theme.text_secondary, bg, alert);

    let tag_style = TextStyle::sans(STREAM_TAG_FONT_PX, TextWeight::Medium)
        .with_letter_spacing(0.16)
        .with_ellipsis(false);
    let (tag_w, _) = canvas.measure_text(item.tag, tag_style, slot_rect.w, 20.0);

    // Measure nominal 52 px value + 15 px unit; if slot is narrower (e.g. 6 metrics w/ TEMP),
    // scale down proportionally so nothing overflows into adjacent dividers.
    let nominal_val_style = TextStyle::mono(STREAM_VALUE_FONT_PX, TextWeight::SemiBold)
        .with_letter_spacing(-0.02)
        .with_ellipsis(false);
    let (nom_val_w, _) = canvas.measure_text(
        &item.value,
        nominal_val_style,
        slot_rect.w.max(300.0),
        STREAM_VALUE_FONT_PX * 1.4,
    );
    let nom_unit_w = match item.unit.filter(|u| !u.is_empty()) {
        Some(u) => {
            let u_style =
                TextStyle::mono(STREAM_UNIT_FONT_PX, TextWeight::Medium).with_ellipsis(false);
            canvas
                .measure_text(u, u_style, 120.0, STREAM_UNIT_FONT_PX * 1.6)
                .0
                + 2.0
        }
        None => 0.0,
    };

    let avail_for_num = (slot_rect.w - tag_w - STREAM_TAG_GAP_PX).max(24.0);
    let needed_num_w = nom_val_w + nom_unit_w;
    let scale = if needed_num_w > avail_for_num && needed_num_w > 0.0 {
        (avail_for_num / needed_num_w).clamp(STREAM_MIN_VALUE_FONT_PX / STREAM_VALUE_FONT_PX, 1.0)
    } else {
        1.0
    };

    let val_size = (STREAM_VALUE_FONT_PX * scale).round();
    let unit_size = (STREAM_UNIT_FONT_PX * scale).max(11.0).round();

    let mid_y = strip_h * 0.5;
    let val_y = (mid_y - val_size * 0.62).max(slot_rect.y);
    // Align the 10 px uppercase tag onto the same visual baseline as the large number.
    let tag_y = val_y + (val_size - STREAM_TAG_FONT_PX) * 0.78;

    canvas.draw_text(
        item.tag,
        RectF::new(slot_rect.x, tag_y, tag_w + 4.0, 16.0),
        tag_style,
        tag_color,
    );

    let val_x = slot_rect.x + tag_w + STREAM_TAG_GAP_PX;
    let val_max_w = (slot_rect.right() - val_x).max(16.0);
    canvas.draw_value_with_unit(
        &item.value,
        item.unit,
        val_x,
        val_y,
        val_max_w,
        val_size,
        unit_size,
        val_color,
        unit_color,
    );
}

fn draw_stream_clock_slot(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    frame: &FrameData,
    alert: AlertLevel,
) {
    let bg = canvas.theme.bg_base;
    let time_color = maybe_stale(canvas.theme.text_primary, bg, alert);
    let meta_color = maybe_stale(canvas.theme.text_label, bg, alert);

    let wt = frame.snap.wall_time;
    let time_str = format!("{:02}:{:02}", wt.hour, wt.minute);
    let meta_str = if matches!(alert, AlertLevel::Stale) {
        format!("STALE · {}", format_stream_clock_meta(&frame.snap))
    } else {
        format_stream_clock_meta(&frame.snap)
    };

    // Two-line vertically centered block: 34 px time + 6 px gap + 12 px metadata = ~52 px.
    let mid_y = strip_h * 0.5;
    let block_top = (mid_y - 28.0).max(slot_rect.y);
    let meta_y = block_top + STREAM_CLOCK_FONT_PX + 6.0;

    canvas.draw_text(
        &time_str,
        RectF::new(
            slot_rect.x,
            block_top,
            slot_rect.w,
            STREAM_CLOCK_FONT_PX * 1.25,
        ),
        TextStyle::mono(STREAM_CLOCK_FONT_PX, TextWeight::Regular)
            .with_align(TextAlign::Right)
            .with_letter_spacing(-0.01)
            .with_ellipsis(false),
        time_color,
    );

    canvas.draw_text(
        &meta_str,
        RectF::new(slot_rect.x, meta_y, slot_rect.w, 16.0),
        TextStyle::mono(STREAM_META_FONT_PX, TextWeight::Regular)
            .with_align(TextAlign::Right)
            .with_letter_spacing(0.10)
            .with_ellipsis(true),
        meta_color,
    );
}

fn stream_highlight_rect(slot_rect: RectF, strip_h: f32) -> RectF {
    let mid_y = strip_h * 0.5;
    let half_h = 42.0_f32.min(slot_rect.h * 0.5);
    let top = (mid_y - half_h).max(slot_rect.y);
    let h = (half_h * 2.0).min(slot_rect.bottom() - top).max(0.0);
    RectF::new(slot_rect.x, top, slot_rect.w, h)
}

fn draw_slot_frame(
    canvas: &D2DCanvas<'_>,
    rect: RectF,
    kind: BlockKind,
    alert: AlertLevel,
    state: &RenderState,
) {
    let framed = RectF::new(rect.x - 4.0, rect.y - 2.0, rect.w + 8.0, rect.h + 4.0);

    if state.hovered == Some(kind) {
        canvas.fill_rect(framed, canvas.theme.bg_raise);
        canvas.stroke_rect_1px(framed, canvas.theme.line_corner);
    }

    if matches!(alert, AlertLevel::Danger) {
        if let Some(alpha) = state.danger_pulse_alpha {
            let border_color = blend_over(canvas.theme.danger, canvas.theme.bg_base, alpha);
            canvas.stroke_rect_1px(framed, border_color);
        }
    }
}

fn apply_oled_transform(canvas: &D2DCanvas<'_>, offset: (i32, i32)) -> bool {
    if offset == (0, 0) {
        return false;
    }
    let mut transform = D2D1_BRUSH_PROPERTIES::default().transform;
    transform.m11 = 1.0;
    transform.m22 = 1.0;
    transform.m31 = offset.0 as f32;
    transform.m32 = offset.1 as f32;
    // SAFETY: Valid D2D device context inside BeginDraw/EndDraw.
    unsafe {
        canvas.ctx.SetTransform(&transform);
    }
    true
}

fn restore_identity_transform(canvas: &D2DCanvas<'_>) {
    let mut identity = D2D1_BRUSH_PROPERTIES::default().transform;
    identity.m11 = 1.0;
    identity.m22 = 1.0;
    // SAFETY: Restoring identity transform inside BeginDraw/EndDraw.
    unsafe {
        canvas.ctx.SetTransform(&identity);
    }
}

fn compute_mem_pct(snap: &Snapshot) -> f32 {
    if snap.mem.phys_total > 0 {
        (snap.mem.phys_used as f64 / snap.mem.phys_total as f64 * 100.0) as f32
    } else {
        0.0
    }
}

fn active_gpu_util(snap: &Snapshot) -> f32 {
    snap.gpu
        .as_ref()
        .and_then(|g| {
            g.adapters
                .get(g.active_index)
                .or_else(|| g.adapters.first())
        })
        .map(|a| a.util_3d_pct.max(a.util_max_pct))
        .unwrap_or(0.0)
}

fn resolve_minimal_gpu(snap: &Snapshot) -> (f32, String) {
    let adapter = snap.gpu.as_ref().and_then(|g| {
        g.adapters
            .get(g.active_index)
            .or_else(|| g.adapters.first())
    });
    match adapter {
        Some(a) => {
            let u = a.util_3d_pct.max(a.util_max_pct);
            let sub = format_minimal_gpu_sub(a.vram_used_bytes, a.vram_total_bytes, a.nvml);
            (u, sub)
        }
        None => (0.0, "--".to_string()),
    }
}

fn resolve_temp_display(snap: &Snapshot) -> (String, Option<&'static str>, f32) {
    let primary_c = snap
        .temp
        .as_ref()
        .and_then(|t| t.cpu_pkg_c.or(t.gpu_c))
        .filter(|v| v.is_finite());

    match primary_c {
        Some(c) => (
            format!("{:.0}", c.clamp(0.0, 150.0)),
            Some("°C"),
            ((c - 30.0) / 70.0).clamp(0.0, 1.0),
        ),
        None => ("--".to_string(), None, 0.0),
    }
}

fn resolve_value_color(canvas: &D2DCanvas<'_>, alert: AlertLevel) -> Rgba {
    let bg = canvas.theme.bg_base;
    match alert {
        AlertLevel::Normal => canvas.theme.text_primary,
        AlertLevel::Warn => canvas.theme.warn,
        AlertLevel::Danger => canvas.theme.danger,
        AlertLevel::Stale => blend_over(canvas.theme.text_primary, bg, 0.40),
    }
}

#[inline]
fn maybe_stale(color: Rgba, bg: Rgba, alert: AlertLevel) -> Rgba {
    if matches!(alert, AlertLevel::Stale) {
        blend_over(color, bg, 0.40)
    } else {
        color
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{mock_frame, TempMetrics};
    use crate::ui::layout::compute_layout;

    #[test]
    fn minimal_style_and_baselines_match_mockup() {
        let style = minimal_cell_style();
        assert_eq!(style.value_size, 56.0);
        assert_eq!(style.unit_size, 16.0);

        let rows = minimal_row_baselines(200.0);
        assert_eq!(rows.l1_label_y, 20.0);
        assert_eq!(rows.l4_spark_h, 40.0);
        assert_eq!(rows.l3_bar_h, 4.0);
        assert!(rows.l2_value_y > rows.l1_label_y);
        assert!(rows.l3_bar_y > rows.l2_value_y);
        assert!(rows.l4_spark_y > rows.l3_bar_y);
        assert!(rows.l5_sub_y >= rows.l4_spark_y + rows.l4_spark_h);
    }

    #[test]
    fn minimal_layout_and_gpu_sub_match_mockup() {
        let frame = mock_frame();
        let cfg = Config::default();
        let blocks = D2DRenderer::active_blocks(&frame, &cfg);
        let layout = compute_layout(1440.0, 200.0, LayoutPreset::Minimal, &blocks);

        let kinds: Vec<BlockKind> = layout.slots.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            vec![
                BlockKind::Clock,
                BlockKind::Cpu,
                BlockKind::Mem,
                BlockKind::Gpu,
                BlockKind::Proc
            ]
        );
        assert_eq!(layout.slots[0].rect.w, 196.0);
        assert_eq!(layout.slots[1].rect.w, 262.0);
        assert_eq!(layout.slots[2].rect.w, 262.0);
        assert_eq!(layout.slots[3].rect.w, 262.0);
        assert_eq!(layout.slots[4].rect.w, 338.0);

        let (util, sub) = resolve_minimal_gpu(&frame.snap);
        assert_eq!(util, 97.0);
        assert_eq!(sub, "8.4/16GB · 62°C · 118W");

        assert_eq!(
            format_minimal_gpu_sub(
                8 * 1024 * 1024 * 1024,
                16 * 1024 * 1024 * 1024,
                NvmlStatus::Sleeping
            ),
            "8.0/16GB · SLEEP"
        );
    }

    #[test]
    fn stream_data_bindings_match_mockup_with_and_without_temp() {
        let mut frame = mock_frame();
        let cfg = Config::default();

        // Default (without TEMP)
        let blocks = D2DRenderer::active_blocks(&frame, &cfg);
        let layout = compute_layout(1440.0, 200.0, LayoutPreset::Stream, &blocks);
        let kinds: Vec<BlockKind> = layout.slots.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            vec![
                BlockKind::Cpu,
                BlockKind::Mem,
                BlockKind::Gpu,
                BlockKind::Net,
                BlockKind::Disk,
                BlockKind::Clock
            ]
        );
        assert!(layout.slots[0].divider_x.is_none());
        assert!(layout.slots[1].divider_x.is_some());
        assert!(layout.slots[5].divider_x.is_none()); // No divider before right-aligned CLOCK

        let cpu = format_stream_item(BlockKind::Cpu, &frame.snap).unwrap();
        assert_eq!(cpu.tag, "CPU");
        assert_eq!(cpu.value, "42.7");
        assert_eq!(cpu.unit, Some("%"));

        let mem = format_stream_item(BlockKind::Mem, &frame.snap).unwrap();
        assert_eq!(mem.tag, "MEM");
        assert_eq!(mem.value, "58.0");
        assert_eq!(mem.unit, Some("%"));

        let gpu = format_stream_item(BlockKind::Gpu, &frame.snap).unwrap();
        assert_eq!(gpu.tag, "GPU");
        assert_eq!(gpu.value, "97");
        assert_eq!(gpu.unit, Some("%"));

        let net = format_stream_item(BlockKind::Net, &frame.snap).unwrap();
        assert_eq!(net.tag, "NET");
        assert_eq!(net.value, "12.4");
        assert_eq!(net.unit, Some("MB/s"));

        let disk = format_stream_item(BlockKind::Disk, &frame.snap).unwrap();
        assert_eq!(disk.tag, "DISK");
        assert_eq!(disk.value, "34");
        assert_eq!(disk.unit, Some("%"));

        assert_eq!(format_stream_clock_meta(&frame.snap), "THALATTA · 3d 04h");

        // With external temp bridge connected -> TEMP appended before CLOCK
        frame.snap.temp = Some(TempMetrics {
            cpu_pkg_c: Some(84.0),
            gpu_c: Some(62.0),
            fan_rpm: Some(2400),
            source: "LHM".to_string(),
        });
        let blocks_with_temp = D2DRenderer::active_blocks(&frame, &cfg);
        let layout_with_temp =
            compute_layout(1440.0, 200.0, LayoutPreset::Stream, &blocks_with_temp);
        let kinds_with_temp: Vec<BlockKind> =
            layout_with_temp.slots.iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds_with_temp,
            vec![
                BlockKind::Cpu,
                BlockKind::Mem,
                BlockKind::Gpu,
                BlockKind::Net,
                BlockKind::Disk,
                BlockKind::Temp,
                BlockKind::Clock
            ]
        );

        let temp = format_stream_item(BlockKind::Temp, &frame.snap).unwrap();
        assert_eq!(temp.tag, "TEMP");
        assert_eq!(temp.value, "84");
        assert_eq!(temp.unit, Some("°C"));
    }

    #[test]
    fn stream_uptime_and_edge_cases_format_cleanly() {
        assert_eq!(format_stream_uptime(3 * 86_400 + 4 * 3_600), "3d 04h");
        assert_eq!(format_stream_uptime(4 * 3_600 + 5 * 60), "4h 05m");
        assert_eq!(format_stream_uptime(12 * 60), "12m");

        let mut frame = mock_frame();
        frame.snap.hostname.clear();
        frame.snap.uptime_s = 720;
        assert_eq!(format_stream_clock_meta(&frame.snap), "12m");

        frame.snap.mem.phys_total = 0;
        let mem = format_stream_item(BlockKind::Mem, &frame.snap).unwrap();
        assert_eq!(mem.value, "0.0");

        frame.snap.gpu = None;
        let (util, sub) = resolve_minimal_gpu(&frame.snap);
        assert_eq!(util, 0.0);
        assert_eq!(sub, "--");

        // Scaled strip height maintains monotonic vertical baselines
        let scaled = minimal_row_baselines(240.0);
        assert!(scaled.l1_label_y < scaled.l2_value_y);
        assert!(scaled.l2_value_y < scaled.l3_bar_y);
        assert!(scaled.l3_bar_y < scaled.l4_spark_y);
        assert!(scaled.l4_spark_y + scaled.l4_spark_h <= scaled.l5_sub_y);
    }
}
