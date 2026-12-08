use crate::config::{Config, ProcSortBy};
use crate::metrics::{BatteryMetrics, FrameData, GpuAdapterMetrics, NvmlStatus};
use crate::ui::format::{
    format_bytes_compact, format_gb_pair, format_rate_compact, format_rate_split, format_uptime,
    BlockAlerts, DEFAULT_RATE_MIN_FLOOR_BPS,
};
use crate::ui::theme::{theme_display_label, Rgba, ThemeTokens};
use crate::ui::widgets::bar::compute_mem_commit_ratios;
use crate::ui::widgets::heatmap::draw_cpu_heatmap_fitted;
use crate::ui::widgets::proc_table::{format_proc_display_name, PROC_HOT_MEM_BYTES};
use crate::ui::widgets::sparkline::{draw_pi_area_chart, draw_pi_dual_chart};
use crate::ui::widgets::{blend_over, scale_alpha, D2DCanvas, TextAlign, TextStyle, TextWeight};
use crate::ui::{AlertLevel, BlockKind, RectF, RenderState, UiControl, YAxisScale};

/// Height of the integrated Pi-style window header bar in logical DIPs.
pub const HEADER_HEIGHT_NORMAL: f32 = 44.0;
pub const HEADER_HEIGHT_COMPACT: f32 = 34.0;

/// Threshold height below which the window collapses to a compact 1-row horizontal strip.
pub const COMPACT_STRIP_MAX_HEIGHT: f32 = 250.0;

/// Architectural 20 px drafting grid pitch matching `pi.dev`'s `--page-grid-cell: 20px`.
const PI_GRID_STEP: f32 = 20.0;
const PI_CROSS_STEP: f32 = 80.0;

const OUTER_PAD: f32 = 16.0;
const CARD_GAP: f32 = 12.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DashboardCard {
    Cpu,
    Mem,
    Gpu,
    Net,
    Disk,
    Proc,
}

impl DashboardCard {
    pub const fn to_block_kind(self) -> BlockKind {
        match self {
            Self::Cpu => BlockKind::Cpu,
            Self::Mem => BlockKind::Mem,
            Self::Gpu => BlockKind::Gpu,
            Self::Net => BlockKind::Net,
            Self::Disk => BlockKind::Disk,
            Self::Proc => BlockKind::Proc,
        }
    }
}

/// Complete computed geometry for the responsive Pi-style windowed dashboard.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DashboardLayout {
    pub width: f32,
    pub height: f32,
    pub header_rect: RectF,
    pub controls: Vec<(UiControl, RectF)>,
    pub cards: Vec<(DashboardCard, RectF)>,
    pub compact_strip: bool,
}

impl DashboardLayout {
    /// Returns the interactive control under logical coordinates `(lx, ly)`, if any.
    pub fn hit_control(&self, lx: f32, ly: f32) -> Option<UiControl> {
        if !lx.is_finite() || !ly.is_finite() {
            return None;
        }
        self.controls
            .iter()
            .rev()
            .find(|(_, rect)| rect.contains(lx, ly))
            .map(|(ctrl, _)| *ctrl)
    }

    /// Returns `true` when `(lx, ly)` lies inside the draggable Pi header bar and not on a button.
    pub fn is_in_drag_caption(&self, lx: f32, ly: f32) -> bool {
        self.header_rect.contains(lx, ly) && self.hit_control(lx, ly).is_none()
    }

    /// Returns the dashboard card under logical coordinates `(lx, ly)`, if any.
    pub fn hit_card(&self, lx: f32, ly: f32) -> Option<DashboardCard> {
        if !lx.is_finite() || !ly.is_finite() {
            return None;
        }
        self.cards
            .iter()
            .find(|(_, rect)| rect.contains(lx, ly))
            .map(|(card, _)| *card)
    }
}

/// Computes the responsive Pi-style layout for `(width, height)` in logical DIPs.
pub fn compute_dashboard_layout(width: f32, height: f32, has_gpu: bool) -> DashboardLayout {
    let w = if width.is_finite() && width > 0.0 {
        width
    } else {
        0.0
    };
    let h = if height.is_finite() && height > 0.0 {
        height
    } else {
        0.0
    };
    if w <= 0.0 || h <= 0.0 {
        return DashboardLayout::default();
    }

    let compact_strip = h < COMPACT_STRIP_MAX_HEIGHT;
    let header_h = if compact_strip {
        HEADER_HEIGHT_COMPACT
    } else {
        HEADER_HEIGHT_NORMAL
    };
    let header_rect = RectF::new(0.0, 0.0, w, header_h);

    let mut controls = Vec::with_capacity(9);

    // Window controls on far right: Min, Max, Close.
    let btn_w = if compact_strip { 34.0 } else { 38.0 };
    let btn_h = header_h - 3.0; // leave 2px top stripe + 1px bottom hairline
    let btn_y = 2.0;
    let close_x = (w - btn_w).max(0.0);
    let max_x = (close_x - btn_w).max(0.0);
    let min_x = (max_x - btn_w).max(0.0);
    controls.push((
        UiControl::WinClose,
        RectF::new(close_x, btn_y, btn_w, btn_h),
    ));
    controls.push((
        UiControl::WinMaximize,
        RectF::new(max_x, btn_y, btn_w, btn_h),
    ));
    controls.push((
        UiControl::WinMinimize,
        RectF::new(min_x, btn_y, btn_w, btn_h),
    ));

    // Action pills immediately left of window controls: [Theme] [置顶] [☰]
    let pill_h = if compact_strip { 22.0 } else { 26.0 };
    let pill_y = 2.0 + ((header_h - 3.0 - pill_h) * 0.5).max(0.0);
    let pill_gap = 6.0;

    let menu_w = 28.0;
    let menu_x = (min_x - 10.0 - menu_w).max(0.0);
    if menu_x > 110.0 {
        controls.push((
            UiControl::OpenMenu,
            RectF::new(menu_x, pill_y, menu_w, pill_h),
        ));
    }

    let pin_w = 46.0;
    let pin_x = (menu_x - pill_gap - pin_w).max(0.0);
    if pin_x > 110.0 {
        controls.push((
            UiControl::TogglePin,
            RectF::new(pin_x, pill_y, pin_w, pill_h),
        ));
    }

    let theme_w = if w >= 620.0 { 92.0 } else { 70.0 };
    let theme_x = (pin_x - pill_gap - theme_w).max(0.0);
    if theme_x > 110.0 {
        controls.push((
            UiControl::ThemeCycle,
            RectF::new(theme_x, pill_y, theme_w, pill_h),
        ));
    }

    // Content body geometry.
    let pad = if compact_strip || w < 640.0 {
        10.0
    } else {
        OUTER_PAD
    };
    let gap = if compact_strip || w < 640.0 {
        8.0
    } else {
        CARD_GAP
    };
    let body_x = pad;
    let body_y = header_h + pad;
    let body_w = (w - 2.0 * pad).max(0.0);
    let body_h = (h - header_h - 2.0 * pad).max(0.0);

    let mut cards = Vec::with_capacity(6);

    if body_w > 20.0 && body_h > 20.0 {
        if compact_strip {
            // Single-row compact horizontal cards when user resizes window into a slim strip.
            let mut order = vec![
                DashboardCard::Cpu,
                DashboardCard::Mem,
                DashboardCard::Net,
                DashboardCard::Disk,
                DashboardCard::Proc,
            ];
            if has_gpu {
                order.insert(2, DashboardCard::Gpu);
            }
            let weights: Vec<f32> = order
                .iter()
                .map(|c| match c {
                    DashboardCard::Proc => 1.8,
                    _ => 1.0,
                })
                .collect();
            let sum: f32 = weights.iter().sum();
            let avail_w = (body_w - gap * (order.len().saturating_sub(1) as f32)).max(0.0);
            let mut cx = body_x;
            for (i, &card) in order.iter().enumerate() {
                let cw = if i + 1 == order.len() {
                    (body_x + body_w - cx).max(0.0)
                } else {
                    (avail_w * weights[i] / sum).floor()
                };
                cards.push((card, RectF::new(cx, body_y, cw, body_h)));
                cx += cw + gap;
            }
        } else if w >= 860.0 {
            // Desktop Bento Grid:
            // Row 1 (~46%): CPU | MEM | GPU (or CPU | MEM if no GPU)
            // Row 2 (~54%): Left column (~43%): NET (top) + STORAGE (bottom); Right column (~57%): PROCESSES
            let row1_h = ((body_h - gap) * 0.46).clamp(160.0, (body_h - gap - 150.0).max(160.0));
            let row1_h = row1_h.min((body_h - gap) * 0.62).max(100.0);
            let row2_y = body_y + row1_h + gap;
            let row2_h = (body_h - row1_h - gap).max(100.0);

            if has_gpu {
                let col_w = ((body_w - 2.0 * gap) / 3.0).floor();
                let col3_w = (body_w - 2.0 * col_w - 2.0 * gap).max(col_w);
                cards.push((
                    DashboardCard::Cpu,
                    RectF::new(body_x, body_y, col_w, row1_h),
                ));
                cards.push((
                    DashboardCard::Mem,
                    RectF::new(body_x + col_w + gap, body_y, col_w, row1_h),
                ));
                cards.push((
                    DashboardCard::Gpu,
                    RectF::new(body_x + 2.0 * (col_w + gap), body_y, col3_w, row1_h),
                ));
            } else {
                let col_w = ((body_w - gap) * 0.5).floor();
                let col2_w = (body_w - col_w - gap).max(col_w);
                cards.push((
                    DashboardCard::Cpu,
                    RectF::new(body_x, body_y, col_w, row1_h),
                ));
                cards.push((
                    DashboardCard::Mem,
                    RectF::new(body_x + col_w + gap, body_y, col2_w, row1_h),
                ));
            }

            let left_w = ((body_w - gap) * 0.43).floor();
            let right_w = (body_w - left_w - gap).max(200.0);
            let net_h = ((row2_h - gap) * 0.48).floor();
            let disk_h = (row2_h - net_h - gap).max(80.0);

            cards.push((
                DashboardCard::Net,
                RectF::new(body_x, row2_y, left_w, net_h),
            ));
            cards.push((
                DashboardCard::Disk,
                RectF::new(body_x, row2_y + net_h + gap, left_w, disk_h),
            ));
            cards.push((
                DashboardCard::Proc,
                RectF::new(body_x + left_w + gap, row2_y, right_w, row2_h),
            ));
        } else if w >= 580.0 {
            // Medium / Portrait 2-column grid (3 rows):
            // R1: CPU | MEM
            // R2: GPU | NET (or NET | DISK)
            // R3: DISK | PROC (or full-width PROC)
            let col_w = ((body_w - gap) * 0.5).floor();
            let col2_w = (body_w - col_w - gap).max(col_w);
            let r1_h = ((body_h - 2.0 * gap) * 0.34).floor();
            let r2_h = ((body_h - 2.0 * gap) * 0.28).floor();
            let r3_h = (body_h - r1_h - r2_h - 2.0 * gap).max(110.0);

            cards.push((DashboardCard::Cpu, RectF::new(body_x, body_y, col_w, r1_h)));
            cards.push((
                DashboardCard::Mem,
                RectF::new(body_x + col_w + gap, body_y, col2_w, r1_h),
            ));

            let y2 = body_y + r1_h + gap;
            if has_gpu {
                cards.push((DashboardCard::Gpu, RectF::new(body_x, y2, col_w, r2_h)));
                cards.push((
                    DashboardCard::Net,
                    RectF::new(body_x + col_w + gap, y2, col2_w, r2_h),
                ));
                let y3 = y2 + r2_h + gap;
                let disk_w = ((body_w - gap) * 0.42).floor();
                let proc_w = (body_w - disk_w - gap).max(160.0);
                cards.push((DashboardCard::Disk, RectF::new(body_x, y3, disk_w, r3_h)));
                cards.push((
                    DashboardCard::Proc,
                    RectF::new(body_x + disk_w + gap, y3, proc_w, r3_h),
                ));
            } else {
                cards.push((DashboardCard::Net, RectF::new(body_x, y2, col_w, r2_h)));
                cards.push((
                    DashboardCard::Disk,
                    RectF::new(body_x + col_w + gap, y2, col2_w, r2_h),
                ));
                let y3 = y2 + r2_h + gap;
                cards.push((DashboardCard::Proc, RectF::new(body_x, y3, body_w, r3_h)));
            }
        } else {
            // Narrow single-column stack (compact cards).
            let mut order = vec![
                DashboardCard::Cpu,
                DashboardCard::Mem,
                DashboardCard::Net,
                DashboardCard::Disk,
                DashboardCard::Proc,
            ];
            if has_gpu {
                order.insert(2, DashboardCard::Gpu);
            }
            let n = order.len() as f32;
            let row_h = ((body_h - gap * (n - 1.0)) / n).max(52.0);
            for (i, &card) in order.iter().enumerate() {
                let y = body_y + (i as f32) * (row_h + gap);
                if y + 40.0 <= body_y + body_h + 1.0 {
                    let h_clamped = (body_y + body_h - y).min(row_h).max(0.0);
                    cards.push((card, RectF::new(body_x, y, body_w, h_clamped)));
                }
            }
        }
    }

    // Add interactive Process sort toggle buttons inside the Proc card header.
    if let Some((_, proc_rect)) = cards.iter().find(|(c, _)| *c == DashboardCard::Proc) {
        if proc_rect.w >= 230.0 && proc_rect.h >= 120.0 {
            let btn_h = 20.0;
            let btn_y = proc_rect.y + 10.0;
            let cpu_w = 48.0;
            let mem_w = 56.0;
            let cpu_x = proc_rect.right() - 12.0 - cpu_w;
            let mem_x = cpu_x - 4.0 - mem_w;
            controls.push((
                UiControl::SortProcMem,
                RectF::new(mem_x, btn_y, mem_w, btn_h),
            ));
            controls.push((
                UiControl::SortProcCpu,
                RectF::new(cpu_x, btn_y, cpu_w, btn_h),
            ));
        }
    }

    DashboardLayout {
        width: w,
        height: h,
        header_rect,
        controls,
        cards,
        compact_strip,
    }
}

/// Renders the complete Pi-style windowed dashboard onto `canvas`.
pub fn draw_dashboard(
    canvas: &mut D2DCanvas<'_>,
    layout: &DashboardLayout,
    frame: &FrameData,
    config: &Config,
    state: &RenderState,
    alerts: &BlockAlerts,
) {
    let theme = *canvas.theme;

    // 1. Optional 20px architectural drafting grid + 80px crosshairs (`pi.dev` aesthetic).
    if config.ui.show_grid {
        draw_pi_drafting_grid(
            canvas,
            layout.width,
            layout.height,
            layout.header_rect.h,
            &theme,
        );
    }

    // 2. Integrated custom Pi header bar.
    draw_pi_header(canvas, layout, frame, config, state, &theme);

    // 3. Dashboard cards.
    for &(card, rect) in &layout.cards {
        let alert = alerts.get(card.to_block_kind());
        let is_hovered = state.hovered == Some(card.to_block_kind());
        draw_pi_card_frame(
            canvas,
            rect,
            alert,
            is_hovered,
            state.danger_pulse_alpha,
            &theme,
        );

        match card {
            DashboardCard::Cpu => draw_cpu_card(canvas, rect, frame, alert, layout.compact_strip),
            DashboardCard::Mem => draw_mem_card(canvas, rect, frame, alert, layout.compact_strip),
            DashboardCard::Gpu => draw_gpu_card(canvas, rect, frame, alert, layout.compact_strip),
            DashboardCard::Net => {
                draw_net_card(canvas, rect, frame, config, alert, layout.compact_strip)
            }
            DashboardCard::Disk => draw_disk_card(canvas, rect, frame, alert, layout.compact_strip),
            DashboardCard::Proc => {
                draw_proc_card(canvas, rect, layout, frame, config, state, alert)
            }
        }
    }

    // 4. Outer 1 px architectural window frame hairline.
    canvas.stroke_rect_1px(
        RectF::new(0.0, 0.0, layout.width, layout.height),
        theme.line_strong,
    );
}

fn draw_pi_drafting_grid(
    canvas: &D2DCanvas<'_>,
    width: f32,
    height: f32,
    start_y: f32,
    theme: &ThemeTokens,
) {
    let mut x = PI_GRID_STEP;
    while x < width {
        canvas.draw_vline(x, start_y, height, theme.grid_faint);
        x += PI_GRID_STEP;
    }
    let mut y = start_y + PI_GRID_STEP;
    while y < height {
        canvas.draw_hline(0.0, width, y, theme.grid_faint);
        y += PI_GRID_STEP;
    }
    // Tiny crosshairs at 80px intersections (pi.dev `--page-grid-cross`).
    let arm = 3.0;
    let mut cy = start_y + PI_CROSS_STEP;
    while cy < height {
        let mut cx = PI_CROSS_STEP;
        while cx < width {
            canvas.draw_hline(cx - arm, cx + arm + 1.0, cy, theme.grid_cross);
            canvas.draw_vline(cx, cy - arm, cy + arm + 1.0, theme.grid_cross);
            cx += PI_CROSS_STEP;
        }
        cy += PI_CROSS_STEP;
    }
}

fn draw_pi_header(
    canvas: &mut D2DCanvas<'_>,
    layout: &DashboardLayout,
    frame: &FrameData,
    config: &Config,
    state: &RenderState,
    theme: &ThemeTokens,
) {
    let hdr = layout.header_rect;
    canvas.fill_rect(hdr, theme.bg_deep);

    // Top 2px signature Pi active stripe (62% accent + 38% accent_alt).
    let split_x = (hdr.w * 0.62).floor();
    canvas.fill_rect(RectF::new(0.0, 0.0, split_x, 2.0), theme.accent);
    canvas.fill_rect(
        RectF::new(split_x, 0.0, (hdr.w - split_x).max(0.0), 2.0),
        theme.accent_alt,
    );

    // Bottom 1px header divider.
    canvas.draw_hline(0.0, hdr.w, hdr.bottom() - canvas.one_px(), theme.line_hair);

    // Left: Pi-inspired 3-block geometric mark + editorial Serif "VIGIL".
    let mark_x = 14.0;
    let mark_sz = 14.0;
    let mark_y = 2.0 + ((hdr.h - 3.0 - mark_sz) * 0.5).max(0.0);
    draw_pi_emblem(canvas, mark_x, mark_y, mark_sz);

    let brand_x = mark_x + mark_sz + 9.0;
    let text_y = 2.0;
    let text_h = hdr.h - 3.0;
    canvas.draw_text(
        "VIGIL",
        RectF::new(brand_x, text_y, 72.0, text_h),
        TextStyle::serif(
            if layout.compact_strip { 15.0 } else { 17.0 },
            TextWeight::SemiBold,
        )
        .with_vcenter(true)
        .with_letter_spacing(0.06)
        .with_ellipsis(false),
        theme.text_primary,
    );

    // Compute right boundary before left-most control button so metadata never collides.
    let controls_left = layout
        .controls
        .iter()
        .filter(|(c, _)| !matches!(c, UiControl::SortProcMem | UiControl::SortProcCpu))
        .map(|(_, r)| r.x)
        .fold(hdr.w, f32::min);

    let mut meta_x = brand_x + 70.0;
    let meta_avail = (controls_left - meta_x - 10.0).max(0.0);

    if meta_avail >= 120.0 {
        // Subtle vertical divider.
        let sep_y0 = 2.0 + (text_h - 14.0) * 0.5;
        canvas.draw_vline(meta_x, sep_y0, sep_y0 + 14.0, theme.line_strong);
        meta_x += 12.0;

        let wt = frame.snap.wall_time;
        let clock_str = format!("{:02}:{:02}:{:02}", wt.hour, wt.minute, wt.second);
        let clock_w = 64.0;
        canvas.draw_text(
            &clock_str,
            RectF::new(meta_x, text_y, clock_w, text_h),
            TextStyle::mono(12.0, TextWeight::SemiBold)
                .with_vcenter(true)
                .with_ellipsis(false),
            theme.text_primary,
        );
        meta_x += clock_w + 10.0;

        let rem_w = (controls_left - meta_x - 10.0).max(0.0);
        if rem_w >= 120.0 {
            let host = if frame.snap.hostname.trim().is_empty() {
                "HOST"
            } else {
                frame.snap.hostname.as_str()
            };
            let up = format_uptime(frame.snap.uptime_s);
            let status_txt = if state.stale || frame.snap.stale {
                format!("{host} · {up} · 数据过期")
            } else {
                format!("{host} · {up}")
            };

            let battery_reserve = if frame.snap.battery.is_some() && rem_w >= 230.0 {
                108.0
            } else {
                0.0
            };
            let host_w = (rem_w - battery_reserve).max(80.0);
            let status_col = if state.stale || frame.snap.stale {
                theme.warn
            } else {
                theme.text_label
            };
            canvas.draw_text(
                &status_txt,
                RectF::new(meta_x, text_y, host_w, text_h),
                TextStyle::mono(11.0, TextWeight::Regular)
                    .with_vcenter(true)
                    .with_ellipsis(true),
                status_col,
            );
            meta_x += host_w + 8.0;

            if let Some(bat) = frame.snap.battery {
                if battery_reserve > 0.0 {
                    draw_battery_pill(
                        canvas,
                        RectF::new(meta_x, 2.0 + (text_h - 20.0) * 0.5, 98.0, 20.0),
                        bat,
                        theme,
                    );
                }
            }
        }
    }

    // Right-side header controls.
    for &(ctrl, rect) in &layout.controls {
        let hovered = state.hovered_control == Some(ctrl);
        match ctrl {
            UiControl::ThemeCycle => {
                let label = theme_display_label(&config.theme.name);
                draw_header_pill(canvas, rect, label, false, hovered, theme);
            }
            UiControl::TogglePin => {
                draw_header_pill(
                    canvas,
                    rect,
                    "置顶",
                    config.window.always_on_top,
                    hovered,
                    theme,
                );
            }
            UiControl::OpenMenu => {
                draw_menu_icon_button(canvas, rect, hovered, theme);
            }
            UiControl::WinMinimize => {
                draw_win_control(canvas, rect, WinBtnKind::Minimize, hovered, theme);
            }
            UiControl::WinMaximize => {
                let kind = if state.window_maximized {
                    WinBtnKind::Restore
                } else {
                    WinBtnKind::Maximize
                };
                draw_win_control(canvas, rect, kind, hovered, theme);
            }
            UiControl::WinClose => {
                draw_win_control(canvas, rect, WinBtnKind::Close, hovered, theme);
            }
            UiControl::SortProcMem | UiControl::SortProcCpu => {}
        }
    }
}

/// Tiny Pi-inspired 3-block architectural emblem (coral `#F09082`, blue `#4D9ABF`, gold `#F1BE58`).
fn draw_pi_emblem(canvas: &D2DCanvas<'_>, x: f32, y: f32, sz: f32) {
    let u = (sz / 4.0).floor().max(2.0);
    let coral = Rgba::rgb(0xF0, 0x90, 0x82);
    let blue = Rgba::rgb(0x4D, 0x9A, 0xBF);
    let gold = Rgba::rgb(0xF1, 0xBE, 0x58);
    // Top bar + right stem
    canvas.fill_rect(RectF::new(x, y, u * 3.0, u), coral);
    canvas.fill_rect(RectF::new(x + u * 2.0, y + u, u, u), coral);
    // Left vertical + mid block
    canvas.fill_rect(RectF::new(x, y + u, u, u * 3.0), blue);
    canvas.fill_rect(RectF::new(x + u, y + u * 2.0, u, u), blue);
    // Bottom-right accent block
    canvas.fill_rect(RectF::new(x + u * 3.0, y + u * 2.0, u, u * 2.0), gold);
}

fn draw_battery_pill(
    canvas: &mut D2DCanvas<'_>,
    rect: RectF,
    bat: BatteryMetrics,
    theme: &ThemeTokens,
) {
    let low_battery = !bat.ac_online && bat.percent <= 20;
    let border = if low_battery {
        theme.danger
    } else {
        theme.line_hair
    };
    let text_col = if low_battery {
        theme.danger
    } else if bat.charging {
        theme.ok
    } else {
        theme.text_secondary
    };
    canvas.fill_rect(rect, theme.bg_raise);
    canvas.stroke_rect_1px(rect, border);

    let label = if bat.charging {
        format!("CHG {}%", bat.percent)
    } else if bat.ac_online {
        format!("AC {}%", bat.percent)
    } else if let Some(secs) = bat.remaining_secs {
        let hrs = secs / 3600;
        let mins = (secs % 3600) / 60;
        format!("BAT {}% {}h{:02}", bat.percent, hrs, mins)
    } else {
        format!("BAT {}%", bat.percent)
    };
    canvas.draw_text(
        &label,
        RectF::new(rect.x + 4.0, rect.y, (rect.w - 8.0).max(1.0), rect.h),
        TextStyle::mono(10.0, TextWeight::Medium)
            .with_align(TextAlign::Center)
            .with_vcenter(true)
            .with_ellipsis(true),
        text_col,
    );
}

fn draw_header_pill(
    canvas: &mut D2DCanvas<'_>,
    rect: RectF,
    label: &str,
    active: bool,
    hovered: bool,
    theme: &ThemeTokens,
) {
    let bg = if active {
        blend_over(theme.accent, theme.bg_raise, 0.18)
    } else if hovered {
        theme.bg_panel_soft
    } else {
        theme.bg_raise
    };
    let border = if active {
        theme.accent
    } else if hovered {
        theme.line_strong
    } else {
        theme.line_hair
    };
    let fg = if active {
        theme.accent
    } else {
        theme.text_primary
    };
    canvas.fill_rect(rect, bg);
    canvas.stroke_rect_1px(rect, border);
    canvas.draw_text(
        label,
        RectF::new(rect.x + 4.0, rect.y, (rect.w - 8.0).max(1.0), rect.h),
        TextStyle::sans(
            11.0,
            if active {
                TextWeight::SemiBold
            } else {
                TextWeight::Medium
            },
        )
        .with_align(TextAlign::Center)
        .with_vcenter(true)
        .with_ellipsis(true),
        fg,
    );
}

fn draw_menu_icon_button(canvas: &D2DCanvas<'_>, rect: RectF, hovered: bool, theme: &ThemeTokens) {
    let bg = if hovered {
        theme.bg_panel_soft
    } else {
        theme.bg_raise
    };
    let border = if hovered {
        theme.line_strong
    } else {
        theme.line_hair
    };
    canvas.fill_rect(rect, bg);
    canvas.stroke_rect_1px(rect, border);

    let line_w = 10.0;
    let x0 = rect.x + (rect.w - line_w) * 0.5;
    let cy = rect.y + rect.h * 0.5;
    for dy in [-3.5f32, 0.0, 3.5] {
        canvas.draw_hline(x0, x0 + line_w, cy + dy, theme.text_primary);
    }
}

#[derive(Clone, Copy)]
enum WinBtnKind {
    Minimize,
    Maximize,
    Restore,
    Close,
}

fn draw_win_control(
    canvas: &D2DCanvas<'_>,
    rect: RectF,
    kind: WinBtnKind,
    hovered: bool,
    theme: &ThemeTokens,
) {
    if hovered {
        let hover_bg = match kind {
            WinBtnKind::Close => theme.danger,
            _ => theme.bg_panel_soft,
        };
        canvas.fill_rect(rect, hover_bg);
    }
    let fg = if hovered && matches!(kind, WinBtnKind::Close) {
        Rgba::rgb(0xFF, 0xFF, 0xFF)
    } else if hovered {
        theme.text_primary
    } else {
        theme.text_secondary
    };

    let cx = rect.x + rect.w * 0.5;
    let cy = rect.y + rect.h * 0.5;
    match kind {
        WinBtnKind::Minimize => {
            canvas.draw_hline(cx - 5.0, cx + 5.0, cy, fg);
        }
        WinBtnKind::Maximize => {
            canvas.stroke_rect_1px(RectF::new(cx - 4.5, cy - 4.5, 9.0, 9.0), fg);
        }
        WinBtnKind::Restore => {
            canvas.stroke_rect_1px(RectF::new(cx - 3.0, cy - 5.0, 8.0, 8.0), fg);
            canvas.fill_rect(RectF::new(cx - 5.0, cy - 3.0, 8.0, 8.0), theme.bg_deep);
            canvas.stroke_rect_1px(RectF::new(cx - 5.0, cy - 3.0, 8.0, 8.0), fg);
        }
        WinBtnKind::Close => {
            canvas.draw_line_aa(cx - 4.5, cy - 4.5, cx + 4.5, cy + 4.5, 1.2, fg);
            canvas.draw_line_aa(cx + 4.5, cy - 4.5, cx - 4.5, cy + 4.5, 1.2, fg);
        }
    }
}

fn draw_pi_card_frame(
    canvas: &D2DCanvas<'_>,
    rect: RectF,
    alert: AlertLevel,
    hovered: bool,
    danger_pulse_alpha: Option<f32>,
    theme: &ThemeTokens,
) {
    canvas.fill_rect(rect, theme.bg_raise);

    let border = if matches!(alert, AlertLevel::Danger) {
        if let Some(alpha) = danger_pulse_alpha {
            blend_over(theme.danger, theme.line_hair, alpha)
        } else {
            theme.danger
        }
    } else if matches!(alert, AlertLevel::Warn) {
        blend_over(theme.warn, theme.line_hair, 0.7)
    } else if hovered {
        theme.line_strong
    } else {
        theme.line_hair
    };
    canvas.stroke_rect_1px(rect, border);

    // Pi-style crisp 2px top-left accent notch.
    let notch_col = match alert {
        AlertLevel::Danger => theme.danger,
        AlertLevel::Warn => theme.warn,
        AlertLevel::Stale => theme.line_corner,
        AlertLevel::Normal => theme.accent,
    };
    let notch_w = 36.0f32.min((rect.w * 0.25).max(16.0));
    canvas.fill_rect(RectF::new(rect.x, rect.y, notch_w, 2.0), notch_col);
}

fn draw_card_header(
    canvas: &mut D2DCanvas<'_>,
    rect: RectF,
    title: &str,
    right_meta: &str,
    right_color: Rgba,
) {
    let pad_x = 14.0;
    let y = rect.y + 10.0;
    let inner_w = (rect.w - 2.0 * pad_x).max(1.0);
    canvas.draw_text(
        title,
        RectF::new(rect.x + pad_x, y, 96.0, 16.0),
        TextStyle::mono(10.5, TextWeight::SemiBold)
            .with_letter_spacing(0.10)
            .with_ellipsis(false),
        canvas.theme.text_label,
    );
    if !right_meta.is_empty() && inner_w > 100.0 {
        canvas.draw_text(
            right_meta,
            RectF::new(rect.x + pad_x + 76.0, y, inner_w - 76.0, 16.0),
            TextStyle::mono(10.5, TextWeight::Regular)
                .with_align(TextAlign::Right)
                .with_ellipsis(true),
            right_color,
        );
    }
}

fn draw_progress_bar(canvas: &D2DCanvas<'_>, rect: RectF, ratio: f32, fill: Rgba) {
    canvas.fill_rect(rect, canvas.theme.track);
    let r = if ratio.is_finite() {
        ratio.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let fw = (rect.w * r).round();
    if fw > 0.0 {
        canvas.fill_rect(RectF::new(rect.x, rect.y, fw, rect.h), fill);
    }
}

fn alert_value_color(theme: &ThemeTokens, alert: AlertLevel) -> Rgba {
    match alert {
        AlertLevel::Normal => theme.text_primary,
        AlertLevel::Warn => theme.warn,
        AlertLevel::Danger => theme.danger,
        AlertLevel::Stale => blend_over(theme.text_primary, theme.bg_raise, 0.45),
    }
}

fn alert_bar_color(theme: &ThemeTokens, alert: AlertLevel) -> Rgba {
    match alert {
        AlertLevel::Normal => theme.accent,
        AlertLevel::Warn => theme.warn,
        AlertLevel::Danger => theme.danger,
        AlertLevel::Stale => blend_over(theme.accent, theme.bg_raise, 0.4),
    }
}

fn draw_cpu_card(
    canvas: &mut D2DCanvas<'_>,
    rect: RectF,
    frame: &FrameData,
    alert: AlertLevel,
    compact: bool,
) {
    let cpu = &frame.snap.cpu;
    let theme = *canvas.theme;
    let pad_x = 14.0;
    let inner_w = (rect.w - 2.0 * pad_x).max(1.0);

    let mut meta_parts = Vec::with_capacity(3);
    if let Some(ghz) = cpu.freq_ghz.filter(|v| v.is_finite() && *v > 0.0) {
        meta_parts.push(format!("{ghz:.2} GHz"));
    }
    if let Some(u) = cpu.utility_pct.filter(|v| v.is_finite()) {
        meta_parts.push(format!("U {:.0}%", u.max(0.0)));
    }
    if let Some(c) = frame.snap.temp.as_ref().and_then(|t| t.cpu_pkg_c) {
        meta_parts.push(format!("{c:.0}°C"));
    }
    draw_card_header(
        canvas,
        rect,
        "CPU",
        &meta_parts.join(" · "),
        theme.text_secondary,
    );

    let val_str = if matches!(alert, AlertLevel::Stale) {
        "--".to_string()
    } else {
        format!("{:.1}", cpu.total_pct.clamp(0.0, 100.0))
    };
    let val_sz = if compact || rect.h < 150.0 {
        26.0
    } else {
        34.0
    };
    let val_y = rect.y + 28.0;
    canvas.draw_value_with_unit(
        &val_str,
        Some("%"),
        rect.x + pad_x,
        val_y,
        inner_w,
        val_sz,
        13.0,
        alert_value_color(&theme, alert),
        theme.text_label,
    );

    let bar_y = val_y + val_sz + 8.0;
    draw_progress_bar(
        canvas,
        RectF::new(rect.x + pad_x, bar_y, inner_w, 4.0),
        cpu.total_pct / 100.0,
        alert_bar_color(&theme, alert),
    );

    let show_heatmap = !compact && rect.h >= 190.0 && cpu.core_count > 0;
    let hm_reserve = if show_heatmap { 52.0 } else { 6.0 };
    let chart_y = bar_y + 10.0;
    let chart_h = (rect.bottom() - hm_reserve - chart_y).max(0.0);

    if chart_h >= 24.0 {
        let series = frame.hist.cpu.as_ordered_vec();
        draw_pi_area_chart(
            canvas,
            RectF::new(rect.x + pad_x, chart_y, inner_w, chart_h),
            &series,
            YAxisScale::FixedPct,
            alert,
            theme.bg_raise,
        );
    }

    if show_heatmap {
        let n = (cpu.core_count as usize).min(cpu.per_core.len());
        let (peak_idx, peak_val) =
            cpu.per_core[..n]
                .iter()
                .enumerate()
                .fold(
                    (0usize, 0.0f32),
                    |(bi, bv), (i, &v)| {
                        if v > bv {
                            (i, v)
                        } else {
                            (bi, bv)
                        }
                    },
                );

        let lbl_y = rect.bottom() - 46.0;
        canvas.draw_text(
            &format!("核心热力图 · {}T", cpu.core_count),
            RectF::new(rect.x + pad_x, lbl_y, inner_w * 0.6, 14.0),
            TextStyle::sans(10.0, TextWeight::Regular),
            theme.text_label,
        );
        canvas.draw_text(
            &format!("峰值 C{peak_idx} {peak_val:.0}%"),
            RectF::new(rect.x + pad_x + inner_w * 0.5, lbl_y, inner_w * 0.5, 14.0),
            TextStyle::mono(10.0, TextWeight::Medium).with_align(TextAlign::Right),
            if peak_val >= 90.0 {
                theme.danger
            } else if peak_val >= 70.0 {
                theme.warn
            } else {
                theme.text_secondary
            },
        );

        let hm_rect = RectF::new(rect.x + pad_x, lbl_y + 16.0, inner_w, 22.0);
        draw_cpu_heatmap_fitted(canvas, hm_rect, &cpu.per_core, cpu.core_count);
    }
}

fn draw_mem_card(
    canvas: &mut D2DCanvas<'_>,
    rect: RectF,
    frame: &FrameData,
    alert: AlertLevel,
    compact: bool,
) {
    let mem = &frame.snap.mem;
    let theme = *canvas.theme;
    let pad_x = 14.0;
    let inner_w = (rect.w - 2.0 * pad_x).max(1.0);

    let pct = if mem.phys_total > 0 {
        ((mem.phys_used as f64 / mem.phys_total as f64) * 100.0).clamp(0.0, 100.0) as f32
    } else {
        0.0
    };
    let pair = format_gb_pair(mem.phys_used, mem.phys_total);
    draw_card_header(canvas, rect, "MEMORY", &pair, theme.text_secondary);

    let val_str = if matches!(alert, AlertLevel::Stale) {
        "--".to_string()
    } else {
        format!("{pct:.1}")
    };
    let val_sz = if compact || rect.h < 150.0 {
        26.0
    } else {
        34.0
    };
    let val_y = rect.y + 28.0;
    canvas.draw_value_with_unit(
        &val_str,
        Some("%"),
        rect.x + pad_x,
        val_y,
        inner_w,
        val_sz,
        13.0,
        alert_value_color(&theme, alert),
        theme.text_label,
    );

    // 2-segment bar: physical used + commit pressure overflow.
    let bar_y = val_y + val_sz + 8.0;
    let bar_rect = RectF::new(rect.x + pad_x, bar_y, inner_w, 4.0);
    let (phys_r, commit_r) = compute_mem_commit_ratios(
        mem.phys_used,
        mem.commit,
        mem.commit_limit.max(mem.phys_total),
    );
    canvas.fill_rect(bar_rect, theme.track);
    if commit_r > 0.0 {
        canvas.fill_rect(
            RectF::new(bar_rect.x, bar_rect.y, (bar_rect.w * commit_r).round(), 4.0),
            blend_over(theme.accent_alt, theme.bg_raise, 0.55),
        );
    }
    if phys_r > 0.0 {
        canvas.fill_rect(
            RectF::new(bar_rect.x, bar_rect.y, (bar_rect.w * phys_r).round(), 4.0),
            alert_bar_color(&theme, alert),
        );
    }

    let show_breakdown = !compact && rect.h >= 190.0;
    let bd_reserve = if show_breakdown { 54.0 } else { 6.0 };
    let chart_y = bar_y + 10.0;
    let chart_h = (rect.bottom() - bd_reserve - chart_y).max(0.0);

    if chart_h >= 24.0 {
        let series = frame.hist.mem.as_ordered_vec();
        draw_pi_area_chart(
            canvas,
            RectF::new(rect.x + pad_x, chart_y, inner_w, chart_h),
            &series,
            YAxisScale::FixedPct,
            alert,
            theme.bg_raise,
        );
    }

    if show_breakdown {
        let box_rect = RectF::new(rect.x + pad_x, rect.bottom() - 48.0, inner_w, 38.0);
        canvas.fill_rect(box_rect, theme.bg_panel_soft);
        canvas.stroke_rect_1px(box_rect, theme.line_hair);

        let half_w = (box_rect.w * 0.5).floor();
        let row1_y = box_rect.y + 4.0;
        let row2_y = box_rect.y + 20.0;

        canvas.draw_vline(
            box_rect.x + half_w,
            box_rect.y + 4.0,
            box_rect.y + 18.0,
            theme.line_hair,
        );
        draw_kv_inline(
            canvas,
            RectF::new(box_rect.x + 8.0, row1_y, half_w - 16.0, 14.0),
            "可用",
            &format_bytes_compact(mem.avail),
            theme.text_primary,
        );
        draw_kv_inline(
            canvas,
            RectF::new(box_rect.x + half_w + 8.0, row1_y, half_w - 16.0, 14.0),
            "私有WS",
            &format_bytes_compact(mem.private_ws_sum),
            theme.text_primary,
        );
        let commit_str = format_gb_pair(mem.commit, mem.commit_limit);
        let commit_col = if mem.commit_limit > 0 && mem.commit * 100 / mem.commit_limit >= 88 {
            theme.warn
        } else {
            theme.text_primary
        };
        draw_kv_inline(
            canvas,
            RectF::new(box_rect.x + 8.0, row2_y, box_rect.w - 16.0, 14.0),
            "已提交 / 上限",
            &commit_str,
            commit_col,
        );
    }
}

fn draw_gpu_card(
    canvas: &mut D2DCanvas<'_>,
    rect: RectF,
    frame: &FrameData,
    alert: AlertLevel,
    compact: bool,
) {
    let theme = *canvas.theme;
    let pad_x = 14.0;
    let inner_w = (rect.w - 2.0 * pad_x).max(1.0);

    let Some(gpu) = frame.snap.gpu.as_ref() else {
        draw_card_header(canvas, rect, "GPU", "未检测到显卡", theme.text_label);
        return;
    };
    let Some(active) = gpu
        .adapters
        .get(gpu.active_index)
        .or_else(|| gpu.adapters.first())
    else {
        draw_card_header(canvas, rect, "GPU", "未检测到显卡", theme.text_label);
        return;
    };

    let short_name = shorten_gpu_name(&active.name);
    let (status_badge, badge_col) = match active.nvml {
        NvmlStatus::Active { temp_c, power_w } => (
            format!("{short_name} · {temp_c}°C {power_w:.0}W"),
            if temp_c >= 82 {
                theme.warn
            } else {
                theme.text_secondary
            },
        ),
        NvmlStatus::Sleeping => (format!("{short_name} · 休眠"), theme.ok),
        NvmlStatus::Unavailable => (short_name, theme.text_secondary),
    };
    draw_card_header(canvas, rect, "GPU", &status_badge, badge_col);

    let val_str = if matches!(alert, AlertLevel::Stale) {
        "--".to_string()
    } else {
        format!("{:.0}", active.util_3d_pct.clamp(0.0, 100.0))
    };
    let val_sz = if compact || rect.h < 150.0 {
        26.0
    } else {
        34.0
    };
    let val_y = rect.y + 28.0;
    canvas.draw_value_with_unit(
        &val_str,
        Some("%"),
        rect.x + pad_x,
        val_y,
        inner_w,
        val_sz,
        13.0,
        alert_value_color(&theme, alert),
        theme.text_label,
    );

    let bar_y = val_y + val_sz + 8.0;
    draw_progress_bar(
        canvas,
        RectF::new(rect.x + pad_x, bar_y, inner_w, 4.0),
        active.util_3d_pct / 100.0,
        alert_bar_color(&theme, alert),
    );

    let show_vram = !compact && rect.h >= 190.0;
    let vram_reserve = if show_vram { 54.0 } else { 6.0 };
    let chart_y = bar_y + 10.0;
    let chart_h = (rect.bottom() - vram_reserve - chart_y).max(0.0);

    if chart_h >= 24.0 {
        let series = frame.hist.gpu.as_ordered_vec();
        draw_pi_area_chart(
            canvas,
            RectF::new(rect.x + pad_x, chart_y, inner_w, chart_h),
            &series,
            YAxisScale::FixedPct,
            alert,
            theme.bg_raise,
        );
    }

    if show_vram {
        let vram_y = rect.bottom() - 46.0;
        let vram_ratio = if active.vram_total_bytes > 0 {
            (active.vram_used_bytes as f64 / active.vram_total_bytes as f64) as f32
        } else {
            0.0
        };
        let vram_pair = format_gb_pair(active.vram_used_bytes, active.vram_total_bytes);
        draw_kv_inline(
            canvas,
            RectF::new(rect.x + pad_x, vram_y, inner_w, 14.0),
            "显存 VRAM",
            &vram_pair,
            theme.text_primary,
        );
        draw_progress_bar(
            canvas,
            RectF::new(rect.x + pad_x, vram_y + 16.0, inner_w, 4.0),
            vram_ratio,
            if vram_ratio >= 0.90 {
                theme.warn
            } else {
                theme.accent_alt
            },
        );

        let foot = format_secondary_gpu_line(active, &gpu.adapters, gpu.active_index);
        canvas.draw_text(
            &foot,
            RectF::new(rect.x + pad_x, vram_y + 24.0, inner_w, 14.0),
            TextStyle::sans(10.0, TextWeight::Regular),
            theme.text_label,
        );
    }
}

fn draw_net_card(
    canvas: &mut D2DCanvas<'_>,
    rect: RectF,
    frame: &FrameData,
    config: &Config,
    alert: AlertLevel,
    compact: bool,
) {
    let net = &frame.snap.net;
    let theme = *canvas.theme;
    let pad_x = 14.0;
    let inner_w = (rect.w - 2.0 * pad_x).max(1.0);

    let iface = if net.primary_name.trim().is_empty() {
        "AUTO".to_string()
    } else {
        net.primary_name.clone()
    };
    let bw_note = if let Some(u) = net.util_pct {
        format!("{iface} · 链路 {u:.0}%")
    } else if config.net.bandwidth_mbps > 0 {
        format!("{iface} · {}M", config.net.bandwidth_mbps)
    } else {
        iface
    };
    draw_card_header(canvas, rect, "NETWORK", &bw_note, theme.text_secondary);

    let (rx_val, rx_unit) = format_rate_split(net.rx_bps);
    let (tx_val, tx_unit) = format_rate_split(net.tx_bps);

    let val_y = rect.y + 28.0;
    let val_sz = if compact || rect.h < 130.0 {
        20.0
    } else {
        24.0
    };
    let half_w = (inner_w * 0.5).floor();

    // Downlink (Rx) in accent.
    canvas.draw_text(
        "↓",
        RectF::new(rect.x + pad_x, val_y + 4.0, 14.0, val_sz),
        TextStyle::mono(14.0, TextWeight::SemiBold),
        theme.accent,
    );
    canvas.draw_value_with_unit(
        &rx_val,
        Some(rx_unit),
        rect.x + pad_x + 14.0,
        val_y,
        (half_w - 18.0).max(40.0),
        val_sz,
        10.5,
        alert_value_color(&theme, alert),
        theme.text_label,
    );

    // Uplink (Tx) in accent_alt (Terracotta / Gold).
    if inner_w >= 170.0 {
        let tx_x = rect.x + pad_x + half_w + 4.0;
        canvas.draw_text(
            "↑",
            RectF::new(tx_x, val_y + 4.0, 14.0, val_sz),
            TextStyle::mono(14.0, TextWeight::SemiBold),
            theme.accent_alt,
        );
        canvas.draw_value_with_unit(
            &tx_val,
            Some(tx_unit),
            tx_x + 14.0,
            val_y,
            (half_w - 18.0).max(40.0),
            val_sz,
            10.5,
            theme.text_primary,
            theme.text_label,
        );
    }

    let chart_y = val_y + val_sz + 8.0;
    let chart_h = (rect.bottom() - 10.0 - chart_y).max(0.0);
    if chart_h >= 24.0 {
        let rx_hist = frame.hist.net_rx_bps.as_ordered_vec();
        let tx_hist = frame.hist.net_tx_bps.as_ordered_vec();
        draw_pi_dual_chart(
            canvas,
            RectF::new(rect.x + pad_x, chart_y, inner_w, chart_h),
            &rx_hist,
            &tx_hist,
            DEFAULT_RATE_MIN_FLOOR_BPS,
            theme.accent,
            theme.accent_alt,
            theme.bg_raise,
        );
    }
}

fn draw_disk_card(
    canvas: &mut D2DCanvas<'_>,
    rect: RectF,
    frame: &FrameData,
    alert: AlertLevel,
    compact: bool,
) {
    let disk = &frame.snap.disk;
    let theme = *canvas.theme;
    let pad_x = 14.0;
    let inner_w = (rect.w - 2.0 * pad_x).max(1.0);

    let rw_str = if inner_w < 280.0 {
        format!(
            "忙 {:.0}% · {}",
            disk.busy_pct.clamp(0.0, 100.0),
            format_rate_compact(disk.read_bps + disk.write_bps),
        )
    } else {
        format!(
            "忙 {:.0}% · 读 {} / 写 {} · Q {:.1}",
            disk.busy_pct.clamp(0.0, 100.0),
            format_rate_compact(disk.read_bps),
            format_rate_compact(disk.write_bps),
            disk.queue_len.max(0.0)
        )
    };
    draw_card_header(canvas, rect, "STORAGE", &rw_str, theme.text_secondary);

    if compact || disk.volumes.is_empty() {
        let val_y = rect.y + 28.0;
        let val_str = format!("{:.0}", disk.busy_pct.clamp(0.0, 100.0));
        canvas.draw_value_with_unit(
            &val_str,
            Some("%"),
            rect.x + pad_x,
            val_y,
            inner_w,
            26.0,
            12.0,
            alert_value_color(&theme, alert),
            theme.text_label,
        );
        let chart_y = val_y + 36.0;
        let chart_h = (rect.bottom() - 10.0 - chart_y).max(0.0);
        if chart_h >= 20.0 {
            let series = frame.hist.disk_busy.as_ordered_vec();
            draw_pi_area_chart(
                canvas,
                RectF::new(rect.x + pad_x, chart_y, inner_w, chart_h),
                &series,
                YAxisScale::FixedPct,
                alert,
                theme.bg_raise,
            );
        }
        return;
    }

    // Disk activity slim bar at top of body.
    let busy_bar_y = rect.y + 30.0;
    draw_progress_bar(
        canvas,
        RectF::new(rect.x + pad_x, busy_bar_y, inner_w, 3.0),
        disk.busy_pct / 100.0,
        alert_bar_color(&theme, alert),
    );

    // Volume free-space list (C:, D:, G:, ...).
    let list_y = busy_bar_y + 10.0;
    let avail_h = (rect.bottom() - 10.0 - list_y).max(0.0);
    let row_h = 26.0f32;
    let max_vols = ((avail_h / row_h).floor() as usize).clamp(1, 5);

    for (idx, vol) in disk.volumes.iter().take(max_vols).enumerate() {
        let y = list_y + (idx as f32) * row_h;
        let used_ratio = if vol.total_bytes > 0 {
            (vol.used_bytes as f64 / vol.total_bytes as f64).clamp(0.0, 1.0) as f32
        } else {
            0.0
        };
        let used_pct = (used_ratio * 100.0).round() as u32;
        let bar_col = if used_pct >= 93 {
            theme.danger
        } else if used_pct >= 85 {
            theme.warn
        } else {
            theme.accent
        };

        canvas.draw_text(
            &vol.mount,
            RectF::new(rect.x + pad_x, y, 26.0, 14.0),
            TextStyle::mono(11.0, TextWeight::SemiBold),
            theme.text_primary,
        );
        let free_label = format!(
            "余 {} / {} ({}%)",
            format_bytes_compact(vol.free_bytes),
            format_bytes_compact(vol.total_bytes),
            used_pct
        );
        canvas.draw_text(
            &free_label,
            RectF::new(rect.x + pad_x + 28.0, y, (inner_w - 28.0).max(1.0), 14.0),
            TextStyle::mono(10.5, TextWeight::Regular)
                .with_align(TextAlign::Right)
                .with_ellipsis(true),
            if used_pct >= 85 {
                bar_col
            } else {
                theme.text_secondary
            },
        );
        draw_progress_bar(
            canvas,
            RectF::new(rect.x + pad_x, y + 16.0, inner_w, 4.0),
            used_ratio,
            bar_col,
        );
    }
}

fn draw_proc_card(
    canvas: &mut D2DCanvas<'_>,
    rect: RectF,
    layout: &DashboardLayout,
    frame: &FrameData,
    config: &Config,
    state: &RenderState,
    alert: AlertLevel,
) {
    let theme = *canvas.theme;
    let pad_x = 14.0;
    let inner_w = (rect.w - 2.0 * pad_x).max(1.0);

    let mode_tag = if config.proc.aggregate_by_name {
        "按名称聚合"
    } else {
        "单 PID"
    };
    canvas.draw_text(
        "PROCESSES",
        RectF::new(rect.x + pad_x, rect.y + 10.0, 90.0, 16.0),
        TextStyle::mono(10.5, TextWeight::SemiBold)
            .with_letter_spacing(0.10)
            .with_ellipsis(false),
        theme.text_label,
    );
    if inner_w > 220.0 {
        canvas.draw_text(
            mode_tag,
            RectF::new(rect.x + pad_x + 86.0, rect.y + 10.0, 90.0, 16.0),
            TextStyle::sans(10.0, TextWeight::Regular),
            theme.text_label,
        );
    }

    // Draw clickable sort pills registered in `layout.controls`.
    let sort_by_cpu = config.proc.sort_by == ProcSortBy::Cpu;
    for &(ctrl, btn_rect) in &layout.controls {
        let hovered = state.hovered_control == Some(ctrl);
        match ctrl {
            UiControl::SortProcMem => {
                draw_header_pill(canvas, btn_rect, "按内存", !sort_by_cpu, hovered, &theme);
            }
            UiControl::SortProcCpu => {
                draw_header_pill(canvas, btn_rect, "CPU", sort_by_cpu, hovered, &theme);
            }
            _ => {}
        }
    }

    // Table column header strip.
    let hdr_y = rect.y + 36.0;
    let hdr_h = 20.0;
    let hdr_rect = RectF::new(rect.x + pad_x, hdr_y, inner_w, hdr_h);
    canvas.fill_rect(hdr_rect, theme.bg_panel_soft);
    canvas.draw_hline(
        hdr_rect.x,
        hdr_rect.right(),
        hdr_rect.bottom(),
        theme.line_hair,
    );

    let cpu_col_w = 54.0f32.min(inner_w * 0.18);
    let mem_col_w = 74.0f32.min(inner_w * 0.25);
    let inst_col_w = if inner_w >= 290.0 { 38.0 } else { 0.0 };
    let name_col_w = (inner_w - cpu_col_w - mem_col_w - inst_col_w - 12.0).max(50.0);

    let x_name = hdr_rect.x + 6.0;
    let x_inst = x_name + name_col_w;
    let x_mem = x_inst + inst_col_w;
    let x_cpu = x_mem + mem_col_w;

    canvas.draw_text(
        "进程名称",
        RectF::new(x_name, hdr_y, name_col_w, hdr_h),
        TextStyle::sans(10.0, TextWeight::Medium).with_vcenter(true),
        theme.text_label,
    );
    if inst_col_w > 0.0 {
        canvas.draw_text(
            "实例",
            RectF::new(x_inst, hdr_y, inst_col_w, hdr_h),
            TextStyle::sans(10.0, TextWeight::Medium)
                .with_align(TextAlign::Right)
                .with_vcenter(true),
            theme.text_label,
        );
    }
    canvas.draw_text(
        if !sort_by_cpu {
            "私有内存 ↓"
        } else {
            "私有内存"
        },
        RectF::new(x_mem, hdr_y, mem_col_w, hdr_h),
        TextStyle::sans(
            10.0,
            if !sort_by_cpu {
                TextWeight::SemiBold
            } else {
                TextWeight::Medium
            },
        )
        .with_align(TextAlign::Right)
        .with_vcenter(true),
        if !sort_by_cpu {
            theme.accent
        } else {
            theme.text_label
        },
    );
    canvas.draw_text(
        if sort_by_cpu { "CPU ↓" } else { "CPU" },
        RectF::new(x_cpu, hdr_y, cpu_col_w, hdr_h),
        TextStyle::mono(
            10.0,
            if sort_by_cpu {
                TextWeight::SemiBold
            } else {
                TextWeight::Medium
            },
        )
        .with_align(TextAlign::Right)
        .with_vcenter(true),
        if sort_by_cpu {
            theme.accent
        } else {
            theme.text_label
        },
    );

    // Rows (sort view dynamically so clicking sort immediately reflects even before next slow tick).
    let mut rows = frame.snap.procs.clone();
    rows.sort_by(|a, b| match config.proc.sort_by {
        ProcSortBy::Cpu => b
            .cpu_pct
            .total_cmp(&a.cpu_pct)
            .then_with(|| b.private_ws_bytes.cmp(&a.private_ws_bytes)),
        ProcSortBy::PrivateCommit => b
            .private_commit_bytes
            .cmp(&a.private_commit_bytes)
            .then_with(|| b.private_ws_bytes.cmp(&a.private_ws_bytes)),
        ProcSortBy::PrivateWs => b
            .private_ws_bytes
            .cmp(&a.private_ws_bytes)
            .then_with(|| b.cpu_pct.total_cmp(&a.cpu_pct)),
    });

    let footer_h = 24.0;
    let rows_y = hdr_y + hdr_h + 2.0;
    let rows_avail_h = (rect.bottom() - footer_h - rows_y).max(0.0);
    let row_h = 23.0;
    let max_fit = ((rows_avail_h / row_h).floor() as usize).max(1);
    let visible_n = max_fit.min(config.proc.count.max(1)).min(rows.len());

    let max_mem_bytes = rows
        .iter()
        .map(|r| r.private_ws_bytes)
        .max()
        .unwrap_or(1)
        .max(1);
    let max_cpu = rows
        .iter()
        .map(|r| r.cpu_pct)
        .fold(1.0f32, f32::max)
        .max(1.0);

    let stale = matches!(alert, AlertLevel::Stale);
    for (idx, row) in rows.iter().take(visible_n).enumerate() {
        let ry = rows_y + (idx as f32) * row_h;
        let row_rect = RectF::new(rect.x + pad_x, ry, inner_w, row_h);

        // Subtle zebra tint on alternating rows.
        if idx % 2 == 1 {
            canvas.fill_rect(
                row_rect,
                blend_over(theme.bg_panel_soft, theme.bg_raise, 0.45),
            );
        }

        // Proportional accent whisper bar behind active sort metric.
        let ratio = if sort_by_cpu {
            (row.cpu_pct / max_cpu).clamp(0.0, 1.0)
        } else {
            (row.private_ws_bytes as f64 / max_mem_bytes as f64).clamp(0.0, 1.0) as f32
        };
        if ratio > 0.02 {
            let bar_w = (inner_w * ratio * 0.35).round();
            let bar_col = scale_alpha(theme.accent, if theme.is_light { 0.11 } else { 0.14 });
            canvas.fill_rect(
                RectF::new(row_rect.right() - bar_w, ry + 2.0, bar_w, row_h - 4.0),
                bar_col,
            );
        }

        let display_name = format_proc_display_name(&row.name, config.proc.strip_exe_suffix);
        let name_col = if stale {
            theme.text_label
        } else {
            theme.text_primary
        };
        canvas.draw_text(
            &display_name,
            RectF::new(x_name, ry, name_col_w - 4.0, row_h),
            TextStyle::sans(11.5, TextWeight::Medium)
                .with_vcenter(true)
                .with_ellipsis(true),
            name_col,
        );

        if inst_col_w > 0.0 {
            let inst_str = if row.instance_count > 1 {
                format!("×{}", row.instance_count)
            } else {
                "1".to_string()
            };
            canvas.draw_text(
                &inst_str,
                RectF::new(x_inst, ry, inst_col_w, row_h),
                TextStyle::mono(10.5, TextWeight::Regular)
                    .with_align(TextAlign::Right)
                    .with_vcenter(true),
                theme.text_label,
            );
        }

        let mem_bytes = if config.proc.sort_by == ProcSortBy::PrivateCommit {
            row.private_commit_bytes
        } else {
            row.private_ws_bytes
        };
        let mem_col = if stale {
            theme.text_label
        } else if mem_bytes >= PROC_HOT_MEM_BYTES {
            theme.warn
        } else {
            theme.text_primary
        };
        canvas.draw_text(
            &format_bytes_compact(mem_bytes),
            RectF::new(x_mem, ry, mem_col_w, row_h),
            TextStyle::mono(11.5, TextWeight::Medium)
                .with_align(TextAlign::Right)
                .with_vcenter(true),
            mem_col,
        );

        let cpu_col = if stale {
            theme.text_label
        } else if row.cpu_pct >= 25.0 {
            theme.danger
        } else if row.cpu_pct >= 12.0 {
            theme.warn
        } else {
            theme.text_secondary
        };
        canvas.draw_text(
            &format!("{:.1}%", row.cpu_pct.clamp(0.0, 100.0)),
            RectF::new(x_cpu, ry, cpu_col_w, row_h),
            TextStyle::mono(11.0, TextWeight::Regular)
                .with_align(TextAlign::Right)
                .with_vcenter(true),
            cpu_col,
        );
    }

    // Footer summary bar.
    let foot_y = rect.bottom() - footer_h;
    canvas.draw_hline(
        rect.x + pad_x,
        rect.right() - pad_x,
        foot_y,
        theme.line_hair,
    );
    let summary = format!(
        "私有工作集合计 {} · 物理已用 {}",
        format_bytes_compact(frame.snap.mem.private_ws_sum),
        format_bytes_compact(frame.snap.mem.phys_used),
    );
    canvas.draw_text(
        &summary,
        RectF::new(rect.x + pad_x, foot_y + 2.0, inner_w, footer_h - 4.0),
        TextStyle::sans(10.5, TextWeight::Regular).with_vcenter(true),
        theme.text_label,
    );
}

fn draw_kv_inline(canvas: &mut D2DCanvas<'_>, rect: RectF, key: &str, val: &str, val_color: Rgba) {
    canvas.draw_text(
        key,
        RectF::new(rect.x, rect.y, rect.w * 0.48, rect.h),
        TextStyle::sans(10.0, TextWeight::Regular).with_vcenter(true),
        canvas.theme.text_label,
    );
    canvas.draw_text(
        val,
        RectF::new(rect.x + rect.w * 0.42, rect.y, rect.w * 0.58, rect.h),
        TextStyle::mono(10.5, TextWeight::Medium)
            .with_align(TextAlign::Right)
            .with_vcenter(true),
        val_color,
    );
}

fn shorten_gpu_name(name: &str) -> String {
    let trimmed = name
        .replace("NVIDIA GeForce ", "")
        .replace(" Laptop GPU", "")
        .replace("AMD Radeon(TM) ", "Radeon ")
        .replace("Intel(R) ", "Intel ");
    let s = trimmed.trim();
    if s.is_empty() {
        "GPU".to_string()
    } else {
        s.to_string()
    }
}

fn format_secondary_gpu_line(
    active: &GpuAdapterMetrics,
    adapters: &[GpuAdapterMetrics],
    active_idx: usize,
) -> String {
    let nvml_note = match active.nvml {
        NvmlStatus::Active { temp_c, power_w } => format!("温度 {temp_c}°C · 功耗 {power_w:.0} W"),
        NvmlStatus::Sleeping => "独显零唤醒休眠中".to_string(),
        NvmlStatus::Unavailable => "核显 / 共享显存".to_string(),
    };
    if let Some((idx, other)) = adapters.iter().enumerate().find(|(i, _)| *i != active_idx) {
        let _ = idx;
        format!(
            "{nvml_note} · 副卡 {} {:.0}%",
            shorten_gpu_name(&other.name),
            other.util_3d_pct
        )
    } else {
        nvml_note
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn desktop_layout_has_header_controls_and_non_overlapping_cards() {
        let layout = compute_dashboard_layout(1120.0, 700.0, true);
        assert!(!layout.compact_strip);
        assert_eq!(layout.cards.len(), 6);
        assert!(layout.controls.len() >= 8);

        // Verify all cards fit inside bounds without overlapping each other.
        for (i, (_, a)) in layout.cards.iter().enumerate() {
            assert!(a.w > 100.0 && a.h > 80.0, "card {i} too small: {a:?}");
            assert!(a.y >= layout.header_rect.bottom());
            assert!(a.right() <= layout.width + 0.5);
            assert!(a.bottom() <= layout.height + 0.5);
            for (j, (_, b)) in layout.cards.iter().enumerate() {
                if i == j {
                    continue;
                }
                let overlap =
                    a.x < b.right() && a.right() > b.x && a.y < b.bottom() && a.bottom() > b.y;
                assert!(!overlap, "cards {i} and {j} overlap: {a:?} vs {b:?}");
            }
        }

        // Caption drag excludes window buttons.
        assert!(layout.is_in_drag_caption(200.0, 20.0));
        assert!(!layout.is_in_drag_caption(1105.0, 20.0));
        assert_eq!(layout.hit_control(1105.0, 20.0), Some(UiControl::WinClose));
    }

    #[test]
    fn narrow_and_compact_strip_layouts_degrade_cleanly() {
        let narrow = compute_dashboard_layout(520.0, 720.0, true);
        assert!(!narrow.compact_strip);
        assert!(!narrow.cards.is_empty());

        let strip = compute_dashboard_layout(1200.0, 210.0, true);
        assert!(strip.compact_strip);
        assert_eq!(strip.cards.len(), 6);
    }
}
