use crate::config::{Config, ProcSortBy};
use crate::metrics::{FrameData, ProcRow, Snapshot};
use crate::ui::format::format_bytes_compact;
use crate::ui::layout::ROW_L1_LABEL_Y;
use crate::ui::theme::Rgba;
use crate::ui::widgets::{blend_over, D2DCanvas, TextAlign, TextStyle, TextWeight};
use crate::ui::{AlertLevel, RectF};

const GIB_U64: u64 = 1024 * 1024 * 1024;
const GIB_F64: f64 = 1024.0 * 1024.0 * 1024.0;

/// Fixed row height in DIPs (`design/mockup.html` `.row { height: 22px }`).
pub const PROC_ROW_HEIGHT: f32 = 22.0;

/// Memory threshold (`> 2 GiB`) above which a process row's memory column highlights amber.
pub const PROC_HOT_MEM_BYTES: u64 = 2 * GIB_U64;

/// Fixed column widths matching `design/mockup.html` (`grid-template-columns: 1fr 66px 44px`).
const COL_MEM_W: f32 = 66.0;
const COL_CPU_W: f32 = 44.0;
const COL_GAP: f32 = 6.0;

/// Strips trailing `.exe` (case-insensitive) when `strip_exe` is enabled.
pub fn format_proc_display_name(raw_name: &str, strip_exe: bool) -> String {
    let trimmed = raw_name.trim();
    if strip_exe && trimmed.len() > 4 {
        let tail = &trimmed[trimmed.len() - 4..];
        if tail.eq_ignore_ascii_case(".exe") {
            return trimmed[..trimmed.len() - 4].to_string();
        }
    }
    trimmed.to_string()
}

/// Returns the byte metric displayed in the `MEM` column according to `sort_by`.
#[inline]
pub const fn proc_display_mem_bytes(row: &ProcRow, sort_by: ProcSortBy) -> u64 {
    match sort_by {
        ProcSortBy::PrivateWs | ProcSortBy::Cpu => row.private_ws_bytes,
        ProcSortBy::PrivateCommit => row.private_commit_bytes,
    }
}

/// Returns `true` when a process row exceeds the 2 GiB amber highlight threshold.
#[inline]
pub const fn is_hot_proc_row(row: &ProcRow, sort_by: ProcSortBy) -> bool {
    proc_display_mem_bytes(row, sort_by) > PROC_HOT_MEM_BYTES
}

/// Formats the process table subtitle reflecting current aggregation and sort mode.
pub fn format_proc_subtitle(config: &Config) -> &'static str {
    match (config.proc.aggregate_by_name, config.proc.sort_by) {
        (true, ProcSortBy::PrivateWs) => "按名聚合 · 私有工作集",
        (true, ProcSortBy::Cpu) => "按名聚合 · CPU 占用",
        (true, ProcSortBy::PrivateCommit) => "按名聚合 · 私有提交",
        (false, ProcSortBy::PrivateWs) => "单 PID · 私有工作集",
        (false, ProcSortBy::Cpu) => "单 PID · CPU 占用",
        (false, ProcSortBy::PrivateCommit) => "单 PID · 私有提交",
    }
}

/// Formats the bottom memory-reconciliation summary line:
/// `私有WS 9.6GB · 已用 18.5GB · 提交 29.1GB`.
pub fn format_proc_summary(snap: &Snapshot) -> String {
    let priv_ws_gb = snap.mem.private_ws_sum as f64 / GIB_F64;
    let used_gb = snap.mem.phys_used as f64 / GIB_F64;
    let commit_gb = snap.mem.commit as f64 / GIB_F64;
    format!("私有WS {priv_ws_gb:.1}GB · 已用 {used_gb:.1}GB · 提交 {commit_gb:.1}GB")
}

/// Customization options so Scheme B (`TOP 3`) can reuse [`draw_proc_table_with_options`].
#[derive(Clone, Copy, Debug)]
pub struct ProcTableOptions<'a> {
    pub title: &'a str,
    pub subtitle: Option<&'a str>,
    pub show_header: bool,
    pub max_rows: Option<usize>,
    pub compact_summary: bool,
}

/// Draws the Scheme A `PROCESSES` block (header `NAME / MEM / CPU`, 22 px rows, instance count,
/// > 2 GB amber highlight, and bottom memory reconciliation summary).
pub fn draw_proc_table(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    frame: &FrameData,
    config: &Config,
    alert: AlertLevel,
) {
    let subtitle = format_proc_subtitle(config);
    draw_proc_table_with_options(
        canvas,
        slot_rect,
        strip_h,
        frame,
        config,
        alert,
        ProcTableOptions {
            title: "PROCESSES",
            subtitle: Some(subtitle),
            show_header: true,
            max_rows: None,
            compact_summary: false,
        },
    );
}

/// Draws a process table with customizable title/subtitle/header/row-count for Scheme A & B.
pub fn draw_proc_table_with_options(
    canvas: &mut D2DCanvas<'_>,
    slot_rect: RectF,
    strip_h: f32,
    frame: &FrameData,
    config: &Config,
    alert: AlertLevel,
    opts: ProcTableOptions<'_>,
) {
    let bg = canvas.theme.bg_base;
    let label_color = maybe_stale(canvas.theme.text_label, bg, alert);
    let secondary_color = maybe_stale(canvas.theme.text_secondary, bg, alert);
    let primary_color = maybe_stale(canvas.theme.text_primary, bg, alert);
    let normal_name_color = maybe_stale(
        blend_over(canvas.theme.text_primary, canvas.theme.text_secondary, 0.55),
        bg,
        alert,
    );
    let warn_color = maybe_stale(canvas.theme.warn, bg, alert);

    let y_scale = if strip_h.is_finite() && strip_h > 0.0 {
        strip_h / 200.0
    } else {
        1.0
    };
    let l1_y = if (y_scale - 1.0).abs() < 1e-3 {
        ROW_L1_LABEL_Y
    } else {
        (ROW_L1_LABEL_Y * y_scale).round()
    };

    // 1. L1 title + inline subtitle (both in `theme.text_label` >= WCAG AA).
    let title_style = TextStyle::sans(12.0, TextWeight::Medium)
        .with_letter_spacing(0.09)
        .with_ellipsis(true);
    let (title_w, _) = canvas.measure_text(opts.title, title_style, slot_rect.w, 16.0);
    canvas.draw_text(
        opts.title,
        RectF::new(slot_rect.x, l1_y, slot_rect.w, 16.0),
        title_style,
        label_color,
    );

    if matches!(alert, AlertLevel::Stale) {
        canvas.draw_text(
            "STALE",
            RectF::new(slot_rect.x, l1_y + 1.0, slot_rect.w, 15.0),
            TextStyle::mono(10.0, TextWeight::Medium)
                .with_align(TextAlign::Right)
                .with_letter_spacing(0.06)
                .with_ellipsis(false),
            canvas.theme.text_label,
        );
    } else if let Some(sub) = opts.subtitle {
        let sub_x = slot_rect.x + title_w + 8.0;
        let sub_w = (slot_rect.right() - sub_x).max(0.0);
        if sub_w > 24.0 {
            canvas.draw_text(
                sub,
                RectF::new(sub_x, l1_y + 0.5, sub_w, 16.0),
                TextStyle::sans(11.0, TextWeight::Regular).with_ellipsis(true),
                label_color,
            );
        }
    }

    // Column geometry (`NAME | 66px MEM | 44px CPU`).
    let cpu_x = (slot_rect.right() - COL_CPU_W).max(slot_rect.x);
    let mem_x = (cpu_x - COL_MEM_W).max(slot_rect.x);
    let name_w = (mem_x - slot_rect.x - COL_GAP).max(32.0);

    // 2. Optional table header (`NAME / MEM / CPU` in `theme.text_label`).
    let mut rows_top_y = l1_y + 18.0;
    if opts.show_header {
        let hdr_h = 15.0;
        let hdr_left = TextStyle::sans(10.0, TextWeight::Regular)
            .with_letter_spacing(0.10)
            .with_ellipsis(false);
        let hdr_right = hdr_left.with_align(TextAlign::Right);

        canvas.draw_text(
            "NAME",
            RectF::new(slot_rect.x, rows_top_y, name_w, hdr_h),
            hdr_left,
            label_color,
        );
        canvas.draw_text(
            "MEM",
            RectF::new(mem_x, rows_top_y, COL_MEM_W, hdr_h),
            hdr_right,
            label_color,
        );
        canvas.draw_text(
            "CPU",
            RectF::new(cpu_x, rows_top_y, COL_CPU_W, hdr_h),
            hdr_right,
            label_color,
        );
        rows_top_y += hdr_h + 1.0;
    }

    // 3. Bottom summary row pinned near strip bottom (`y = 166` at 200 px height -> cleanly below 5 × 22 px rows).
    let summary_h = 15.0;
    let summary_y = (slot_rect.bottom() - summary_h - 3.0).max(rows_top_y + PROC_ROW_HEIGHT);

    // 4. Process rows (22 px per row, clipped cleanly above summary line).
    let avail_rows_h = (summary_y - 4.0 - rows_top_y).max(0.0);
    let fit_count = (avail_rows_h / PROC_ROW_HEIGHT).floor() as usize;
    let requested = opts.max_rows.unwrap_or(config.proc.count);
    let visible_count = requested.min(fit_count).min(frame.snap.procs.len());

    let name_style = TextStyle::sans(12.0, TextWeight::Regular)
        .with_vcenter(true)
        .with_ellipsis(true);
    let cnt_style = TextStyle::mono(10.0, TextWeight::Regular)
        .with_vcenter(true)
        .with_ellipsis(false);
    let num_style = TextStyle::mono(12.0, TextWeight::Regular)
        .with_align(TextAlign::Right)
        .with_vcenter(true)
        .with_ellipsis(false);

    for (idx, row) in frame.snap.procs.iter().take(visible_count).enumerate() {
        let row_y = rows_top_y + (idx as f32) * PROC_ROW_HEIGHT;
        let hot = is_hot_proc_row(row, config.proc.sort_by);
        let name_color = if hot {
            primary_color
        } else {
            normal_name_color
        };
        let mem_color = if hot { warn_color } else { secondary_color };

        let mut display_name = format_proc_display_name(&row.name, config.proc.strip_exe_suffix);
        if row.access_limited {
            display_name.push_str(" ·");
        }

        if row.instance_count > 1 {
            let cnt_str = format!("({})", row.instance_count);
            let (cnt_w, _) = canvas.measure_text(&cnt_str, cnt_style, 48.0, PROC_ROW_HEIGHT);
            let max_nm_w = (name_w - cnt_w - 4.0).max(16.0);
            let (nm_w, _) =
                canvas.measure_text(&display_name, name_style, max_nm_w, PROC_ROW_HEIGHT);
            let draw_nm_w = nm_w.min(max_nm_w);

            canvas.draw_text(
                &display_name,
                RectF::new(slot_rect.x, row_y, draw_nm_w + 1.0, PROC_ROW_HEIGHT),
                name_style,
                name_color,
            );
            canvas.draw_text(
                &cnt_str,
                RectF::new(
                    slot_rect.x + draw_nm_w + 4.0,
                    row_y + 0.5,
                    cnt_w + 2.0,
                    PROC_ROW_HEIGHT,
                ),
                cnt_style,
                label_color,
            );
        } else {
            canvas.draw_text(
                &display_name,
                RectF::new(slot_rect.x, row_y, name_w, PROC_ROW_HEIGHT),
                name_style,
                name_color,
            );
        }

        let mem_bytes = proc_display_mem_bytes(row, config.proc.sort_by);
        let mem_str = format_bytes_compact(mem_bytes);
        canvas.draw_text(
            &mem_str,
            RectF::new(mem_x, row_y, COL_MEM_W, PROC_ROW_HEIGHT),
            num_style,
            mem_color,
        );

        let cpu_pct = if row.cpu_pct.is_finite() {
            row.cpu_pct.max(0.0)
        } else {
            0.0
        };
        let cpu_str = format!("{cpu_pct:.0}%");
        canvas.draw_text(
            &cpu_str,
            RectF::new(cpu_x, row_y, COL_CPU_W, PROC_ROW_HEIGHT),
            num_style,
            label_color,
        );
    }

    // 5. Bottom reconciliation summary line.
    let summary_text = if opts.compact_summary {
        let priv_ws_gb = frame.snap.mem.private_ws_sum as f64 / GIB_F64;
        format!("私有WS {priv_ws_gb:.1}GB")
    } else {
        format_proc_summary(&frame.snap)
    };
    canvas.draw_text(
        &summary_text,
        RectF::new(slot_rect.x, summary_y, slot_rect.w, summary_h),
        TextStyle::sans(11.0, TextWeight::Regular).with_ellipsis(true),
        secondary_color,
    );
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
    fn proc_display_name_strips_exe_suffix_case_insensitively() {
        assert_eq!(format_proc_display_name("Code.exe", true), "Code");
        assert_eq!(format_proc_display_name("CHROME.EXE", true), "CHROME");
        assert_eq!(format_proc_display_name("Code.exe", false), "Code.exe");
        assert_eq!(
            format_proc_display_name("MemCompression", true),
            "MemCompression"
        );
    }

    #[test]
    fn proc_hot_threshold_triggers_strictly_above_2gb() {
        let frame = mock_frame();
        // Code = 3.2 GB -> hot; chrome = 1.8 GB -> normal
        assert!(is_hot_proc_row(&frame.snap.procs[0], ProcSortBy::PrivateWs));
        assert!(!is_hot_proc_row(
            &frame.snap.procs[1],
            ProcSortBy::PrivateWs
        ));
    }

    #[test]
    fn proc_summary_formats_three_memory_figures() {
        let frame = mock_frame();
        let summary = format_proc_summary(&frame.snap);
        assert!(summary.starts_with("私有WS 9.6GB · 已用 "));
        assert!(summary.ends_with(" · 提交 29.1GB"));
    }
}
