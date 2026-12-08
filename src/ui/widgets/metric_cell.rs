use crate::config::Config;
use crate::metrics::{FrameData, NvmlStatus, Snapshot, WallTime};
use crate::ui::format::{
    format_bytes_compact, format_gb_pair, format_rate_compact, format_rate_split, format_uptime,
    DEFAULT_RATE_MIN_FLOOR_BPS,
};
use crate::ui::layout::{
    ROW_L1_LABEL_Y, ROW_L2_VALUE_Y, ROW_L3_BAR_HEIGHT, ROW_L3_BAR_TOP_Y, ROW_L4_SPARK_HEIGHT,
    ROW_L4_SPARK_TOP_Y, ROW_L5_SUB_Y,
};
use crate::ui::theme::Rgba;
use crate::ui::widgets::bar::{compute_mem_commit_ratios, draw_dual_commit_bar, draw_single_bar};
use crate::ui::widgets::sparkline::draw_sparkline;
use crate::ui::widgets::{blend_over, D2DCanvas, TextAlign, TextStyle, TextWeight};
use crate::ui::{AlertLevel, RectF, YAxisScale};

const GIB_F64: f64 = 1024.0 * 1024.0 * 1024.0;
const BASE_STRIP_HEIGHT: f32 = 200.0;

/// Scheme A 5-row vertical baselines for a metric cell inside the strip.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MetricRowBaselines {
    pub l1_label_y: f32,
    pub l2_value_y: f32,
    pub l3_bar_y: f32,
    pub l3_bar_h: f32,
    pub l4_spark_y: f32,
    pub l4_spark_h: f32,
    pub l5_sub_y: f32,
}

impl MetricRowBaselines {
    /// Returns exact Scheme A baselines (`18 / 34 / 92 / 102 / 152`) at `strip_h == 200.0`,
    /// scaling proportionally if the user configures a custom strip height.
    pub fn for_strip_height(strip_h: f32) -> Self {
        let scale = if strip_h.is_finite() && strip_h > 0.0 {
            strip_h / BASE_STRIP_HEIGHT
        } else {
            1.0
        };
        if (scale - 1.0).abs() < 1e-3 {
            Self {
                l1_label_y: ROW_L1_LABEL_Y,
                l2_value_y: ROW_L2_VALUE_Y,
                l3_bar_y: ROW_L3_BAR_TOP_Y,
                l3_bar_h: ROW_L3_BAR_HEIGHT,
                l4_spark_y: ROW_L4_SPARK_TOP_Y,
                l4_spark_h: ROW_L4_SPARK_HEIGHT,
                l5_sub_y: ROW_L5_SUB_Y,
            }
        } else {
            Self {
                l1_label_y: (ROW_L1_LABEL_Y * scale).round(),
                l2_value_y: (ROW_L2_VALUE_Y * scale).round(),
                l3_bar_y: (ROW_L3_BAR_TOP_Y * scale).round(),
                l3_bar_h: ROW_L3_BAR_HEIGHT,
                l4_spark_y: (ROW_L4_SPARK_TOP_Y * scale).round(),
                l4_spark_h: (ROW_L4_SPARK_HEIGHT * scale).max(16.0).round(),
                l5_sub_y: (ROW_L5_SUB_Y * scale).round(),
            }
        }
    }
}

/// Optional font-size overrides allowing Scheme B (`Minimal`) to reuse `metric_cell` primitives.
#[derive(Clone, Copy, Debug)]
pub struct MetricCellStyle {
    pub value_size: f32,
    pub unit_size: f32,
    pub label_size: f32,
    pub sub_size: f32,
}

impl Default for MetricCellStyle {
    fn default() -> Self {
        Self {
            value_size: 40.0,
            unit_size: 14.0,
            label_size: 12.0,
            sub_size: 11.0,
        }
    }
}

/// Maps Windows `SYSTEMTIME.wDayOfWeek` (`0 = Sunday .. 6 = Saturday`) to Chinese weekday label.
pub const fn weekday_cn(weekday: u8) -> &'static str {
    match weekday {
        0 => "周日",
        1 => "周一",
        2 => "周二",
        3 => "周三",
        4 => "周四",
        5 => "周五",
        6 => "周六",
        _ => "",
    }
}

/// Formats `WallTime` into `YYYY-MM-DD 周X` (e.g. `"2026-12-03 周三"`).
pub fn format_clock_date(wt: WallTime) -> String {
    let wd = weekday_cn(wt.weekday);
    if wd.is_empty() {
        format!("{:04}-{:02}-{:02}", wt.year, wt.month, wt.day)
    } else {
        format!("{:04}-{:02}-{:02} {wd}", wt.year, wt.month, wt.day)
    }
}

/// Formats a 1-decimal percentage value for L2 without overflowing narrow 124 px slots.
pub fn format_pct_1dp(pct: f32) -> String {
    if !pct.is_finite() {
        return "--".to_string();
    }
    let clamped = pct.clamp(0.0, 100.0);
    if clamped >= 99.95 {
        "100".to_string()
    } else {
        format!("{clamped:.1}")
    }
}

/// Formats an integer percentage value for L2 (e.g. GPU / DISK).
pub fn format_pct_0dp(pct: f32) -> String {
    if !pct.is_finite() {
        return "--".to_string();
    }
    format!("{:.0}", pct.clamp(0.0, 100.0))
}

/// Formats CPU L5 sub-reading (`3.9GHz · U 61%`).
pub fn format_cpu_sub(snap: &Snapshot) -> String {
    let freq = snap
        .cpu
        .freq_ghz
        .or(snap.cpu.base_freq_ghz)
        .filter(|v| v.is_finite() && *v > 0.0)
        .map(|g| format!("{g:.1}GHz"));
    let util = snap
        .cpu
        .utility_pct
        .filter(|v| v.is_finite())
        .map(|u| format!("U {:.0}%", u.max(0.0)));

    match (freq, util) {
        (Some(f), Some(u)) => format!("{f} · {u}"),
        (Some(f), None) => f,
        (None, Some(u)) => u,
        (None, None) => "--".to_string(),
    }
}

/// Formats MEM L5 sub-reading (`18.5/32GB · 提交 29.1`).
pub fn format_mem_sub(snap: &Snapshot) -> String {
    if snap.mem.phys_total == 0 {
        return "--".to_string();
    }
    let phys_pair = format_gb_pair(snap.mem.phys_used, snap.mem.phys_total);
    let commit_gb = snap.mem.commit as f64 / GIB_F64;
    format!("{phys_pair} · 提交 {commit_gb:.1}")
}

/// Formats GPU L5 sub-reading:
/// - `NvmlStatus::Active { temp_c, .. }` -> `8.4/16GB · 62°C`
/// - `NvmlStatus::Sleeping` -> `8.4/16GB · SLEEP`
/// - `NvmlStatus::Unavailable` -> `8.4/16GB`
pub fn format_gpu_sub(vram_used: u64, vram_total: u64, nvml: NvmlStatus) -> String {
    let vram = if vram_total > 0 {
        Some(format_gb_pair(vram_used, vram_total))
    } else if vram_used > 0 {
        Some(format_bytes_compact(vram_used))
    } else {
        None
    };

    let suffix = match nvml {
        NvmlStatus::Active { temp_c, .. } => Some(format!("{temp_c}°C")),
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

/// Formats NET L5 sub-reading (`↑ 1.2MB/s · 宽带 33%`).
pub fn format_net_sub(snap: &Snapshot, config: &Config) -> String {
    let tx = format!("↑ {}", format_rate_compact(snap.net.tx_bps));
    if let Some(pct) = snap.net.util_pct.filter(|v| v.is_finite()) {
        let label = if config.net.bandwidth_mbps > 0 {
            "宽带"
        } else {
            "链路"
        };
        format!("{tx} · {label} {:.0}%", pct.clamp(0.0, 100.0))
    } else {
        tx
    }
}

/// Computes normalized `0.0..=1.0` bar fill ratio for `NET`.
pub fn compute_net_bar_ratio(snap: &Snapshot, config: &Config) -> f32 {
    if let Some(pct) = snap.net.util_pct.filter(|v| v.is_finite()) {
        return (pct / 100.0).clamp(0.0, 1.0);
    }
    let cap_bps = if config.net.bandwidth_mbps > 0 {
        (config.net.bandwidth_mbps as f64) * 1_000_000.0 / 8.0
    } else if snap.net.link_speed_bps > 0 {
        (snap.net.link_speed_bps as f64) / 8.0
    } else {
        0.0
    };
    if cap_bps > 0.0 && snap.net.rx_bps.is_finite() {
        (snap.net.rx_bps / cap_bps).clamp(0.0, 1.0) as f32
    } else {
        0.0
    }
}

/// Formats DISK L5 sub-reading (`128.5MB/s · Q 0.4`).
pub fn format_disk_sub(snap: &Snapshot) -> String {
    let total_bps = snap.disk.read_bps.max(0.0) + snap.disk.write_bps.max(0.0);
    let q = if snap.disk.queue_len.is_finite() {
        snap.disk.queue_len.max(0.0)
    } else {
        0.0
    };
    format!("{} · Q {q:.1}", format_rate_compact(total_bps))
}

/// Formats TEMP L5 sub-reading (`风扇 2.4k` or `GPU 62°C` or source fallback).
pub fn format_temp_sub(snap: &Snapshot) -> String {
    let Some(temp) = snap.temp.as_ref() else {
        return "--".to_string();
    };
    if let Some(rpm) = temp.fan_rpm {
        if rpm >= 1000 {
            return format!("风扇 {:.1}k", rpm as f32 / 1000.0);
        }
        return format!("风扇 {rpm}");
    }
    if temp.cpu_pkg_c.is_some() {
        if let Some(gpu_c) = temp.gpu_c.filter(|v| v.is_finite()) {
            return format!("GPU {gpu_c:.0}°C");
        }
    }
    if !temp.source.trim().is_empty() {
        temp.source.trim().to_string()
    } else {
        "--".to_string()
    }
}

/// Draws the `CLOCK` block (`LOCAL`, `44 px HH:MM` with accent colon, `YYYY-MM-DD 周X`,
/// and bottom `HOSTNAME · UP Xd XXh`).
pub fn draw_clock_cell(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    frame: &FrameData,
    alert: AlertLevel,
) {
    let rows = MetricRowBaselines::for_strip_height(strip_h);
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

    // L1: LOCAL (+ STALE badge if stale)
    draw_label_row(
        canvas,
        slot_rect.x,
        rows.l1_label_y,
        slot_rect.w,
        "LOCAL",
        None,
        12.0,
        alert,
    );

    // L2: HH:MM (44 px mono, accent colon)
    let wt = frame.snap.wall_time;
    let hh = format!("{:02}", wt.hour);
    let mm = format!("{:02}", wt.minute);
    canvas.draw_clock_time(
        &hh,
        &mm,
        slot_rect.x,
        rows.l2_value_y - 3.0,
        slot_rect.w,
        44.0,
        primary_color,
        colon_color,
    );

    // Date line: YYYY-MM-DD 周X (11 px sans)
    let date_str = format_clock_date(wt);
    let date_y = rows.l3_bar_y;
    canvas.draw_text(
        &date_str,
        RectF::new(slot_rect.x, date_y, slot_rect.w, 16.0),
        TextStyle::sans(11.0, TextWeight::Regular)
            .with_letter_spacing(0.04)
            .with_ellipsis(true),
        secondary_color,
    );

    // Bottom host + uptime line (10 px mono uppercase, aligned with L5 baseline)
    let host_upper = frame.snap.hostname.trim().to_ascii_uppercase();
    let uptime = format_uptime(frame.snap.uptime_s);
    let host_style = TextStyle::mono(10.0, TextWeight::Medium)
        .with_letter_spacing(0.10)
        .with_ellipsis(true);
    let uptime_style = TextStyle::mono(10.0, TextWeight::Regular)
        .with_letter_spacing(0.08)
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

/// Draws the `CPU` metric cell.
pub fn draw_cpu_cell(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    frame: &FrameData,
    alert: AlertLevel,
    danger_pulse_alpha: Option<f32>,
) {
    let rows = MetricRowBaselines::for_strip_height(strip_h);
    let style = MetricCellStyle::default();
    let val_str = format_pct_1dp(frame.snap.cpu.total_pct);
    let sub_str = format_cpu_sub(&frame.snap);
    let hist: Vec<f32> = frame.hist.cpu.iter().collect();

    draw_standard_metric_cell(
        canvas,
        slot_rect,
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
        danger_pulse_alpha,
    );
}

/// Draws the `MEM` metric cell with the two-segment commit pressure bar.
pub fn draw_mem_cell(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    frame: &FrameData,
    alert: AlertLevel,
    danger_pulse_alpha: Option<f32>,
) {
    let rows = MetricRowBaselines::for_strip_height(strip_h);
    let style = MetricCellStyle::default();
    let mem_pct = if frame.snap.mem.phys_total > 0 {
        (frame.snap.mem.phys_used as f64 / frame.snap.mem.phys_total as f64 * 100.0) as f32
    } else {
        0.0
    };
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
        slot_rect,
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
        danger_pulse_alpha,
    );
}

/// Draws the `GPU 3D` metric cell.
pub fn draw_gpu_cell(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    frame: &FrameData,
    alert: AlertLevel,
    danger_pulse_alpha: Option<f32>,
) {
    let rows = MetricRowBaselines::for_strip_height(strip_h);
    let style = MetricCellStyle::default();

    let adapter = frame.snap.gpu.as_ref().and_then(|g| {
        g.adapters
            .get(g.active_index)
            .or_else(|| g.adapters.first())
    });

    let (util, sub_str) = match adapter {
        Some(a) => {
            let u = a.util_3d_pct.max(a.util_max_pct);
            let sub = format_gpu_sub(a.vram_used_bytes, a.vram_total_bytes, a.nvml);
            (u, sub)
        }
        None => (0.0, "--".to_string()),
    };

    let val_str = format_pct_0dp(util);
    let hist: Vec<f32> = frame.hist.gpu.iter().collect();

    draw_standard_metric_cell(
        canvas,
        slot_rect,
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
        danger_pulse_alpha,
    );
}

/// Draws the `NET` metric cell:
/// - L1 left = `NET`, right = adaptive unit (`KB/s` / `MB/s` / `GB/s`)
/// - L2 = pure number only (no trailing unit to eliminate overflow)
pub fn draw_net_cell(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    frame: &FrameData,
    config: &Config,
    alert: AlertLevel,
    danger_pulse_alpha: Option<f32>,
) {
    let rows = MetricRowBaselines::for_strip_height(strip_h);
    let style = MetricCellStyle::default();
    let (num_str, unit_str) = format_rate_split(frame.snap.net.rx_bps);
    let bar_ratio = compute_net_bar_ratio(&frame.snap, config);
    let sub_str = format_net_sub(&frame.snap, config);
    let hist: Vec<f32> = frame.hist.net_rx_bps.iter().collect();

    draw_standard_metric_cell(
        canvas,
        slot_rect,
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
        danger_pulse_alpha,
    );
}

/// Draws the `DISK` metric cell.
pub fn draw_disk_cell(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    frame: &FrameData,
    alert: AlertLevel,
    danger_pulse_alpha: Option<f32>,
) {
    let rows = MetricRowBaselines::for_strip_height(strip_h);
    let style = MetricCellStyle::default();
    let val_str = format_pct_0dp(frame.snap.disk.busy_pct);
    let sub_str = format_disk_sub(&frame.snap);
    let hist: Vec<f32> = frame.hist.disk_busy.iter().collect();

    draw_standard_metric_cell(
        canvas,
        slot_rect,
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
        danger_pulse_alpha,
    );
}

/// Draws the optional 8th `TEMP` metric cell (auto-expanded when an external temp bridge reports).
pub fn draw_temp_cell(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    frame: &FrameData,
    alert: AlertLevel,
    danger_pulse_alpha: Option<f32>,
) {
    let rows = MetricRowBaselines::for_strip_height(strip_h);
    let style = MetricCellStyle::default();

    let primary_c = frame
        .snap
        .temp
        .as_ref()
        .and_then(|t| t.cpu_pkg_c.or(t.gpu_c))
        .filter(|v| v.is_finite());

    let (val_str, unit, bar_ratio) = match primary_c {
        Some(c) => (
            format!("{:.0}", c.clamp(0.0, 150.0)),
            Some("°C"),
            ((c - 30.0) / 70.0).clamp(0.0, 1.0),
        ),
        None => ("--".to_string(), None, 0.0),
    };

    let sub_str = format_temp_sub(&frame.snap);
    let hist: Vec<f32> = frame.hist.temp.iter().collect();

    draw_standard_metric_cell(
        canvas,
        slot_rect,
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
        danger_pulse_alpha,
    );
}

/// Bar style passed to [`draw_standard_metric_cell`].
#[derive(Clone, Copy, Debug)]
pub enum BarKind {
    Single(f32),
    DualCommit { total: f32, private: f32 },
}

/// Renders any standard 5-row metric block (`L1 label` / `L2 value` / `L3 bar` / `L4 spark` / `L5 sub`).
/// Exposed publicly so Scheme B (`src/ui/presets.rs`) can reuse the exact same rendering pipeline.
#[allow(clippy::too_many_arguments)]
pub fn draw_standard_metric_cell(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    rows: MetricRowBaselines,
    style: MetricCellStyle,
    label_left: &str,
    label_right: Option<&str>,
    value_str: &str,
    value_unit: Option<&str>,
    bar: BarKind,
    spark_values: &[f32],
    spark_scale: YAxisScale,
    sub_str: &str,
    alert: AlertLevel,
    danger_pulse_alpha: Option<f32>,
) {
    let bg = canvas.theme.bg_base;

    // L1: Label row (+ right-aligned unit for NET, or STALE tag)
    draw_label_row(
        canvas,
        slot_rect.x,
        rows.l1_label_y,
        slot_rect.w,
        label_left,
        label_right,
        style.label_size,
        alert,
    );

    // L2: Main value (+ optional unit aligned to numeric baseline)
    let value_color = resolve_value_color(canvas, alert);
    let unit_color = maybe_stale(canvas.theme.text_secondary, bg, alert);
    canvas.draw_value_with_unit(
        value_str,
        value_unit,
        slot_rect.x,
        rows.l2_value_y,
        slot_rect.w,
        style.value_size,
        style.unit_size,
        value_color,
        unit_color,
    );

    // L3: 4 px bar (single or dual-segment MEM commit pressure bar)
    let bar_rect = RectF::new(slot_rect.x, rows.l3_bar_y, slot_rect.w, rows.l3_bar_h);
    match bar {
        BarKind::Single(ratio) => {
            draw_single_bar(canvas, bar_rect, ratio, alert, danger_pulse_alpha);
        }
        BarKind::DualCommit { total, private } => {
            draw_dual_commit_bar(canvas, bar_rect, total, private, alert, danger_pulse_alpha);
        }
    }

    // L4: 60-point 1 px sparkline + 2x2 end square
    let spark_rect = RectF::new(slot_rect.x, rows.l4_spark_y, slot_rect.w, rows.l4_spark_h);
    draw_sparkline(canvas, spark_rect, spark_values, spark_scale, alert);

    // L5: Sub-info line
    let sub_color = maybe_stale(canvas.theme.text_secondary, bg, alert);
    canvas.draw_text(
        sub_str,
        RectF::new(slot_rect.x, rows.l5_sub_y, slot_rect.w, 16.0),
        TextStyle::sans(style.sub_size, TextWeight::Regular).with_ellipsis(true),
        sub_color,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_label_row(
    canvas: &mut D2DCanvas<'_>,
    x: f32,
    y: f32,
    w: f32,
    left_text: &str,
    right_unit: Option<&str>,
    label_size: f32,
    alert: AlertLevel,
) {
    let bg = canvas.theme.bg_base;
    let label_color = maybe_stale(canvas.theme.text_label, bg, alert);
    let left_style = TextStyle::sans(label_size, TextWeight::Medium)
        .with_letter_spacing(0.09)
        .with_ellipsis(true);

    canvas.draw_text(
        left_text,
        RectF::new(x, y, w, 16.0),
        left_style,
        label_color,
    );

    if matches!(alert, AlertLevel::Stale) {
        let stale_style = TextStyle::mono(10.0, TextWeight::Medium)
            .with_align(TextAlign::Right)
            .with_letter_spacing(0.06)
            .with_ellipsis(false);
        canvas.draw_text(
            "STALE",
            RectF::new(x, y + 1.0, w, 15.0),
            stale_style,
            canvas.theme.text_label,
        );
    } else if let Some(unit) = right_unit.filter(|u| !u.is_empty()) {
        let unit_style = TextStyle::mono(11.0, TextWeight::Regular)
            .with_align(TextAlign::Right)
            .with_ellipsis(false);
        canvas.draw_text(
            unit,
            RectF::new(x, y + 0.5, w, 15.0),
            unit_style,
            canvas.theme.text_secondary,
        );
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
    use crate::metrics::mock_frame;

    #[test]
    fn baselines_at_200px_match_layout_contract() {
        let b = MetricRowBaselines::for_strip_height(200.0);
        assert_eq!(b.l1_label_y, 18.0);
        assert_eq!(b.l2_value_y, 34.0);
        assert_eq!(b.l3_bar_y, 92.0);
        assert_eq!(b.l3_bar_h, 4.0);
        assert_eq!(b.l4_spark_y, 102.0);
        assert_eq!(b.l4_spark_h, 40.0);
        assert_eq!(b.l5_sub_y, 152.0);
    }

    #[test]
    fn clock_and_metric_sub_formatters_match_mockup() {
        let frame = mock_frame();
        assert_eq!(format_clock_date(frame.snap.wall_time), "2026-12-03 周三");
        assert_eq!(format_cpu_sub(&frame.snap), "3.9GHz · U 61%");
        assert!(format_mem_sub(&frame.snap).contains("/32GB · 提交 29.1"));
        assert_eq!(format_disk_sub(&frame.snap), "128.5MB/s · Q 0.4");

        let mut cfg = Config::default();
        assert_eq!(format_net_sub(&frame.snap, &cfg), "↑ 1.2MB/s · 链路 33%");
        cfg.net.bandwidth_mbps = 300;
        assert_eq!(format_net_sub(&frame.snap, &cfg), "↑ 1.2MB/s · 宽带 33%");
    }

    #[test]
    fn gpu_sub_handles_active_sleeping_and_unavailable() {
        const GIB: u64 = 1024 * 1024 * 1024;
        let used = (8.4 * GIB as f64) as u64;
        let total = 16 * GIB;

        assert_eq!(
            format_gpu_sub(
                used,
                total,
                NvmlStatus::Active {
                    temp_c: 62,
                    power_w: 118.0
                }
            ),
            "8.4/16GB · 62°C"
        );
        assert_eq!(
            format_gpu_sub(used, total, NvmlStatus::Sleeping),
            "8.4/16GB · SLEEP"
        );
        assert_eq!(
            format_gpu_sub(used, total, NvmlStatus::Unavailable),
            "8.4/16GB"
        );
    }
}
