use std::ffi::c_void;
use std::mem::{size_of, size_of_val};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use thiserror::Error;
use windows::core::{w, Interface, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, D2DERR_RECREATE_TARGET, HINSTANCE, HMODULE, HWND, LPARAM, LRESULT, POINT, WPARAM,
};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1SolidColorBrush, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
    D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMWA_NCRENDERING_POLICY,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1,
    DXGI_CREATE_FACTORY_FLAGS, DXGI_ERROR_DEVICE_REMOVED, DXGI_ERROR_DEVICE_RESET,
    DXGI_MWA_NO_ALT_ENTER, DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
    DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Gdi::ClientToScreen;
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, RegisterClassExW, SetWindowPos, ShowWindow,
    CS_HREDRAW, CS_VREDRAW, HWND_TOPMOST, MA_NOACTIVATE, SWP_NOACTIVATE, SW_HIDE,
    SW_SHOWNOACTIVATE, WM_ERASEBKGND, WM_MOUSEACTIVATE, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

use crate::config::{Anchor, Config};
use crate::metrics::{FrameData, GpuAdapterMetrics, NvmlStatus};
use crate::platform::{tray, MenuState, MonitorRect, RectI, TrayAction};
use crate::ui::format::{format_bytes_compact, format_gb_pair, format_rate_compact};
use crate::ui::theme::{Rgba, ThemeTokens};
use crate::ui::widgets::heatmap::{
    core_heat_color, draw_cpu_heatmap, heatmap_grid_size, MAX_HEATMAP_CORES,
};
use crate::ui::widgets::metric_cell::weekday_cn;
use crate::ui::widgets::proc_table::{format_proc_display_name, PROC_HOT_MEM_BYTES};
use crate::ui::widgets::{rgba_to_d2d, D2DCanvas, FontRegistry, TextAlign, TextStyle, TextWeight};
use crate::ui::{BlockKind, RectF, RenderError};

/// Hover debounce before showing the independent popup (`200 ms`).
pub const SHOW_DEBOUNCE: Duration = Duration::from_millis(200);
/// Hover debounce before hiding the independent popup (`80 ms`).
pub const HIDE_DEBOUNCE: Duration = Duration::from_millis(80);

/// Horizontal safe margin from monitor left/right edges (`8 px`).
pub const POPUP_MARGIN_X: i32 = 8;
/// Vertical clearance between strip edge and popup edge (`4 px`).
pub const POPUP_GAP_Y: i32 = 4;

/// Default strip height in physical pixels used to infer `strip_top_y` when not set explicitly.
const DEFAULT_STRIP_HEIGHT_PX: i32 = 200;

const GIB_F64: f64 = 1024.0 * 1024.0 * 1024.0;
const POPUP_PAD_X: f32 = 10.0;
const POPUP_PAD_Y: f32 = 10.0;
const HEADER_HEIGHT: f32 = 18.0;
const HEADER_DIVIDER_GAP: f32 = 7.0;
const ROW_HEIGHT: f32 = 17.0;
const SECTION_HEIGHT: f32 = 17.0;
const SECTION_TOP_GAP: f32 = 4.0;
const PROC_HDR_HEIGHT: f32 = 15.0;
const NOTE_HEIGHT: f32 = 15.0;
const DIVIDER_HEIGHT: f32 = 7.0;
const HEATMAP_LABEL_HEIGHT: f32 = 16.0;
const HEATMAP_BOTTOM_GAP: f32 = 4.0;
const MAX_NET_INTERFACES_SHOWN: usize = 6;
const MAX_PROCS_SHOWN: usize = 5;

const POPUP_CLASS_NAME: PCWSTR = w!("VigilPopupWindowClass");
static CLASS_REGISTER: OnceLock<Result<(), String>> = OnceLock::new();

/// Errors produced while creating or rendering the independent popup window.
#[derive(Debug, Error)]
pub enum PopupError {
    #[error("Win32 API `{api}` failed (code {code:#010x}): {message}")]
    Win32 {
        api: &'static str,
        code: u32,
        message: String,
    },
    #[error("Popup renderer error: {0}")]
    Render(#[from] RenderError),
}

/// Pure state of the 200 ms show / 80 ms hide hover debounce state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HoverState {
    Hidden,
    PendingShow { block: BlockKind, since: Instant },
    Visible { block: BlockKind },
    PendingHide { block: BlockKind, since: Instant },
}

/// Deterministic hover debounce state machine (`200 ms` show, `80 ms` hide).
#[derive(Clone, Copy, Debug)]
pub struct HoverDebounce {
    state: HoverState,
}

impl Default for HoverDebounce {
    fn default() -> Self {
        Self::new()
    }
}

impl HoverDebounce {
    pub const fn new() -> Self {
        Self {
            state: HoverState::Hidden,
        }
    }

    pub const fn state(&self) -> HoverState {
        self.state
    }

    /// Returns the block currently displayed on screen (`Visible` or `PendingHide`).
    pub const fn visible_block(&self) -> Option<BlockKind> {
        match self.state {
            HoverState::Visible { block } | HoverState::PendingHide { block, .. } => Some(block),
            HoverState::Hidden | HoverState::PendingShow { .. } => None,
        }
    }

    /// Feeds a pointer hover change event at timestamp `now`.
    pub fn on_hover(&mut self, hovered: Option<BlockKind>, now: Instant) {
        self.state = match (self.state, hovered) {
            (HoverState::Hidden, None) => HoverState::Hidden,
            (HoverState::Hidden, Some(block)) => HoverState::PendingShow { block, since: now },

            (HoverState::PendingShow { .. }, None) => HoverState::Hidden,
            (HoverState::PendingShow { block: prev, since }, Some(next)) => {
                if prev == next {
                    HoverState::PendingShow { block: prev, since }
                } else {
                    HoverState::PendingShow {
                        block: next,
                        since: now,
                    }
                }
            }

            (HoverState::Visible { block }, None) => HoverState::PendingHide { block, since: now },
            (HoverState::Visible { .. }, Some(next)) => HoverState::Visible { block: next },

            (HoverState::PendingHide { block, since }, None) => {
                HoverState::PendingHide { block, since }
            }
            (HoverState::PendingHide { .. }, Some(next)) => HoverState::Visible { block: next },
        };
    }

    /// Advances debounce timers to `now` and returns the block that should be visible (if any).
    pub fn tick(&mut self, now: Instant) -> Option<BlockKind> {
        match self.state {
            HoverState::PendingShow { block, since }
                if now.saturating_duration_since(since) >= SHOW_DEBOUNCE =>
            {
                self.state = HoverState::Visible { block };
            }
            HoverState::PendingHide { since, .. }
                if now.saturating_duration_since(since) >= HIDE_DEBOUNCE =>
            {
                self.state = HoverState::Hidden;
            }
            _ => {}
        }
        self.visible_block()
    }

    /// Immediately resets the state machine to `Hidden`.
    pub fn hide_immediately(&mut self) {
        self.state = HoverState::Hidden;
    }
}

/// Computes the screen-space physical pixel rectangle for the independent popup window.
///
/// Guarantees:
/// - Horizontally left-aligned with `block_rect.x` (converted from strip-local logical DIPs to
///   physical pixels relative to `monitor.x`) and strictly clamped to
///   `[monitor.x + 8, monitor.x + monitor.width - popup_w - 8]`.
/// - Vertically placed at `strip_bottom_y + 4` when `anchor == Anchor::Top` (or flipped to
///   `strip_top_y - popup_h - 4` when `anchor == Anchor::Bottom` or when the popup would overflow
///   the bottom edge of `monitor`).
pub fn compute_popup_rect(
    block_rect: RectF,
    popup_size_px: (i32, i32),
    monitor: &MonitorRect,
    anchor: Anchor,
    strip_top_y: i32,
    strip_bottom_y: i32,
) -> RectI {
    let popup_w = popup_size_px.0.max(1);
    let popup_h = popup_size_px.1.max(1);
    let dpi_scale = monitor_dpi_scale(monitor);

    let min_x = monitor.x + POPUP_MARGIN_X;
    let max_x = (monitor.x + monitor.width - popup_w - POPUP_MARGIN_X).max(min_x);
    let block_x_px = if block_rect.x.is_finite() {
        (block_rect.x * dpi_scale).round() as i32
    } else {
        0
    };
    let desired_x = monitor.x + block_x_px;
    let x = desired_x.clamp(min_x, max_x);

    let below_y = strip_bottom_y + POPUP_GAP_Y;
    let above_y = strip_top_y - popup_h - POPUP_GAP_Y;
    let mon_min_y = monitor.y + POPUP_GAP_Y;
    let mon_max_y = (monitor.y + monitor.height - popup_h - POPUP_GAP_Y).max(mon_min_y);

    let fits_below = below_y + popup_h <= monitor.y + monitor.height - POPUP_GAP_Y;
    let fits_above = above_y >= mon_min_y;

    let y = match anchor {
        Anchor::Top => {
            if fits_below {
                below_y
            } else if fits_above {
                above_y
            } else {
                below_y.clamp(mon_min_y, mon_max_y)
            }
        }
        Anchor::Bottom => {
            if fits_above {
                above_y
            } else if fits_below {
                below_y
            } else {
                above_y.clamp(mon_min_y, mon_max_y)
            }
        }
    };

    RectI::new(x, y, popup_w, popup_h)
}

#[inline]
fn monitor_dpi(monitor: &MonitorRect) -> u32 {
    if monitor.dpi > 0 {
        monitor.dpi
    } else {
        96
    }
}

#[inline]
fn monitor_dpi_scale(monitor: &MonitorRect) -> f32 {
    (monitor_dpi(monitor) as f32 / 96.0).max(0.5)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValueTone {
    Primary,
    Secondary,
    Accent,
    Warn,
    Danger,
    Ok,
}

impl ValueTone {
    fn color(self, theme: &ThemeTokens) -> Rgba {
        match self {
            Self::Primary => theme.text_primary,
            Self::Secondary => theme.text_secondary,
            Self::Accent => theme.accent,
            Self::Warn => theme.warn,
            Self::Danger => theme.danger,
            Self::Ok => theme.ok,
        }
    }
}

#[derive(Clone, Debug)]
enum PopupItem {
    KeyValue {
        label: String,
        value: String,
        tone: ValueTone,
    },
    SectionHeader {
        title: String,
        badge: Option<String>,
        badge_tone: ValueTone,
    },
    ProcColumnsHeader,
    ProcCompareRow {
        name: String,
        private_ws: String,
        private_commit: String,
        hot: bool,
    },
    Note(String),
    Divider,
    CpuHeatmap {
        core_count: u8,
        per_core: [f32; MAX_HEATMAP_CORES],
    },
}

/// Pure structured popup document (layout + copy) for a single hovered [`BlockKind`].
#[derive(Clone, Debug)]
pub struct PopupDocument {
    pub block: BlockKind,
    pub title: String,
    pub badge: Option<String>,
    pub width_dip: f32,
    items: Vec<PopupItem>,
}

impl PopupDocument {
    /// Computes exact `(width_dip, height_dip)` in logical DIPs for this popup document.
    pub fn logical_size(&self) -> (f32, f32) {
        let mut h = POPUP_PAD_Y * 2.0 + HEADER_HEIGHT + HEADER_DIVIDER_GAP;
        let mut prev_was_divider = true;

        for item in &self.items {
            match item {
                PopupItem::KeyValue { .. } => {
                    h += ROW_HEIGHT;
                    prev_was_divider = false;
                }
                PopupItem::SectionHeader { .. } => {
                    if !prev_was_divider {
                        h += SECTION_TOP_GAP;
                    }
                    h += SECTION_HEIGHT;
                    prev_was_divider = false;
                }
                PopupItem::ProcColumnsHeader => {
                    h += PROC_HDR_HEIGHT;
                    prev_was_divider = false;
                }
                PopupItem::ProcCompareRow { .. } => {
                    h += ROW_HEIGHT;
                    prev_was_divider = false;
                }
                PopupItem::Note(_) => {
                    h += NOTE_HEIGHT;
                    prev_was_divider = false;
                }
                PopupItem::Divider => {
                    h += DIVIDER_HEIGHT;
                    prev_was_divider = true;
                }
                PopupItem::CpuHeatmap { core_count, .. } => {
                    let (_, grid_h) = heatmap_grid_size(*core_count);
                    if grid_h > 0.0 {
                        h += HEATMAP_LABEL_HEIGHT + grid_h + HEATMAP_BOTTOM_GAP;
                    }
                    prev_was_divider = false;
                }
            }
        }

        let min_w = self.width_dip.clamp(260.0, 320.0);
        (min_w.ceil(), h.ceil())
    }
}

/// Builds the metric-reconciliation explanation content for `block` using `frame`.
pub fn build_popup_document(block: BlockKind, frame: &FrameData) -> PopupDocument {
    match block {
        BlockKind::Cpu => build_cpu_doc(frame),
        BlockKind::Mem => build_mem_doc(frame),
        BlockKind::Gpu => build_gpu_doc(frame),
        BlockKind::Net => build_net_doc(frame),
        BlockKind::Disk => build_disk_doc(frame),
        BlockKind::Proc => build_proc_doc(frame),
        BlockKind::Clock => build_clock_doc(frame),
        BlockKind::Temp => build_temp_doc(frame),
    }
}

fn build_cpu_doc(frame: &FrameData) -> PopupDocument {
    let cpu = &frame.snap.cpu;
    let total_str = format_pct_opt(Some(cpu.total_pct), 1, true);
    let util_str = format_pct_opt(cpu.utility_pct, 1, false);
    let freq_str = match (
        cpu.freq_ghz.filter(|v| v.is_finite() && *v > 0.0),
        cpu.base_freq_ghz.filter(|v| v.is_finite() && *v > 0.0),
    ) {
        (Some(cur), Some(base)) => format!("{cur:.2} / {base:.2} GHz"),
        (Some(cur), None) => format!("{cur:.2} GHz"),
        (None, Some(base)) => format!("基频 {base:.2} GHz"),
        (None, None) => "--".to_string(),
    };

    let mut items = vec![
        PopupItem::KeyValue {
            label: "时间片占比 (主数字)".to_string(),
            value: total_str,
            tone: ValueTone::Primary,
        },
        PopupItem::KeyValue {
            label: "频率折算 U (任务管理器)".to_string(),
            value: util_str,
            tone: ValueTone::Accent,
        },
        PopupItem::KeyValue {
            label: "实时 / 标称频率".to_string(),
            value: freq_str,
            tone: ValueTone::Secondary,
        },
        PopupItem::Divider,
        PopupItem::Note("主数字 = 时间片占比；U = 任务管理器按频率折算口径".to_string()),
        PopupItem::Note("睿频加速时 U 可高于时间片占比甚至 >100%".to_string()),
    ];

    if cpu.core_count > 0 {
        items.push(PopupItem::Divider);
        items.push(PopupItem::CpuHeatmap {
            core_count: cpu.core_count,
            per_core: cpu.per_core,
        });
    }

    let badge = if cpu.core_count > 0 {
        Some(format!("{} 线程", cpu.core_count))
    } else {
        None
    };

    PopupDocument {
        block: BlockKind::Cpu,
        title: "CPU · 占用口径与单核热力图".to_string(),
        badge,
        width_dip: 312.0,
        items,
    }
}

fn build_mem_doc(frame: &FrameData) -> PopupDocument {
    let mem = &frame.snap.mem;
    let used_pct = if mem.phys_total > 0 {
        (mem.phys_used as f64 / mem.phys_total as f64 * 100.0).clamp(0.0, 100.0)
    } else {
        0.0
    };
    let sys_used = if mem.phys_total > 0 {
        format!(
            "{} ({used_pct:.1}%)",
            format_gb_pair(mem.phys_used, mem.phys_total)
        )
    } else {
        "--".to_string()
    };
    let priv_ws = format!("{:.1} GB", mem.private_ws_sum as f64 / GIB_F64);
    let ws_sum = format!("{:.1} GB", mem.working_set_sum as f64 / GIB_F64);
    let commit = if mem.commit_limit > 0 {
        format_gb_pair(mem.commit, mem.commit_limit)
    } else {
        format!("{:.1} GB", mem.commit as f64 / GIB_F64)
    };

    let items = vec![
        PopupItem::KeyValue {
            label: "系统已用 (Total-Avail)".to_string(),
            value: sys_used,
            tone: ValueTone::Primary,
        },
        PopupItem::KeyValue {
            label: "进程私有WS合计".to_string(),
            value: priv_ws,
            tone: ValueTone::Accent,
        },
        PopupItem::KeyValue {
            label: "进程工作集合计".to_string(),
            value: ws_sum,
            tone: ValueTone::Secondary,
        },
        PopupItem::KeyValue {
            label: "系统已提交 / 上限".to_string(),
            value: commit,
            tone: ValueTone::Warn,
        },
        PopupItem::Divider,
        PopupItem::Note("共享页只算一次、已换出不占物理内存，故各档不等".to_string()),
    ];

    PopupDocument {
        block: BlockKind::Mem,
        title: "MEM · 内存四档口径对照".to_string(),
        badge: Some("实测".to_string()),
        width_dip: 320.0,
        items,
    }
}

fn build_gpu_doc(frame: &FrameData) -> PopupDocument {
    let mut items = Vec::new();
    let badge = frame
        .snap
        .gpu
        .as_ref()
        .map(|g| format!("{} 卡", g.adapters.len()));

    if let Some(gpu) = frame.snap.gpu.as_ref().filter(|g| !g.adapters.is_empty()) {
        for (idx, adapter) in gpu.adapters.iter().enumerate() {
            let is_active = idx == gpu.active_index;
            let (nvml_badge, nvml_tone) = match adapter.nvml {
                NvmlStatus::Active { temp_c, power_w } => (
                    Some(format!("{temp_c}°C · {power_w:.0}W")),
                    if temp_c >= 85 {
                        ValueTone::Danger
                    } else if temp_c >= 75 {
                        ValueTone::Warn
                    } else {
                        ValueTone::Ok
                    },
                ),
                NvmlStatus::Sleeping => (Some("SLEEP".to_string()), ValueTone::Accent),
                NvmlStatus::Unavailable => (
                    if is_active {
                        Some("活跃".to_string())
                    } else {
                        None
                    },
                    ValueTone::Secondary,
                ),
            };

            let title = if is_active {
                format!("▸ {}", adapter.name)
            } else {
                adapter.name.clone()
            };
            items.push(PopupItem::SectionHeader {
                title,
                badge: nvml_badge,
                badge_tone: nvml_tone,
            });

            items.push(PopupItem::KeyValue {
                label: "引擎利用率".to_string(),
                value: format_gpu_engines(adapter),
                tone: ValueTone::Primary,
            });

            let vram = if adapter.vram_total_bytes > 0 {
                format_gb_pair(adapter.vram_used_bytes, adapter.vram_total_bytes)
            } else if adapter.vram_used_bytes > 0 {
                format_bytes_compact(adapter.vram_used_bytes)
            } else {
                "--".to_string()
            };
            items.push(PopupItem::KeyValue {
                label: "专用显存 (Dedicated)".to_string(),
                value: vram,
                tone: ValueTone::Secondary,
            });
        }
    } else {
        items.push(PopupItem::KeyValue {
            label: "适配器状态".to_string(),
            value: "无可用 PDH 计数".to_string(),
            tone: ValueTone::Secondary,
        });
    }

    items.push(PopupItem::Divider);
    items.push(PopupItem::Note(
        "同引擎跨 PID 求和，跨引擎取 max，仅计专用显存".to_string(),
    ));
    items.push(PopupItem::Note(
        "SLEEP 表示独显休眠：按需查 NVML 不唤醒独显".to_string(),
    ));

    PopupDocument {
        block: BlockKind::Gpu,
        title: "GPU · 引擎与防唤醒口径".to_string(),
        badge,
        width_dip: 320.0,
        items,
    }
}

fn format_gpu_engines(adapter: &GpuAdapterMetrics) -> String {
    if adapter.engines.is_empty() {
        return format!(
            "3D {:.0}% · Max {:.0}%",
            adapter.util_3d_pct.clamp(0.0, 100.0),
            adapter.util_max_pct.clamp(0.0, 100.0)
        );
    }

    let mut parts: Vec<String> = Vec::new();
    for preferred in ["3D", "Copy", "VideoDecode"] {
        if let Some(eng) = adapter
            .engines
            .iter()
            .find(|e| e.eng_type.eq_ignore_ascii_case(preferred))
        {
            let short = if preferred.eq_ignore_ascii_case("VideoDecode") {
                "Decode"
            } else {
                preferred
            };
            let pct = if eng.util_pct.is_finite() {
                eng.util_pct.clamp(0.0, 100.0)
            } else {
                0.0
            };
            parts.push(format!("{short} {pct:.0}%"));
        }
    }

    if parts.is_empty() {
        for eng in adapter.engines.iter().take(3) {
            let pct = if eng.util_pct.is_finite() {
                eng.util_pct.clamp(0.0, 100.0)
            } else {
                0.0
            };
            parts.push(format!("{} {pct:.0}%", eng.eng_type));
        }
    }

    parts.join(" · ")
}

fn build_net_doc(frame: &FrameData) -> PopupDocument {
    let net = &frame.snap.net;
    let mut items = Vec::new();

    if net.all_interfaces.is_empty() {
        let name = if net.primary_name.is_empty() {
            "默认出口"
        } else {
            net.primary_name.as_str()
        };
        items.push(PopupItem::KeyValue {
            label: name.to_string(),
            value: format!(
                "↓ {}  ↑ {}",
                format_rate_compact(net.rx_bps),
                format_rate_compact(net.tx_bps)
            ),
            tone: ValueTone::Primary,
        });
    } else {
        for iface in net.all_interfaces.iter().take(MAX_NET_INTERFACES_SHOWN) {
            let is_primary =
                !net.primary_name.is_empty() && iface.name.eq_ignore_ascii_case(&net.primary_name);
            let label = if is_primary {
                format!("▸ {}", iface.name)
            } else {
                iface.name.clone()
            };
            let speed_suffix = format_link_speed_short(iface.link_speed_bps);
            let value = if speed_suffix.is_empty() {
                format!(
                    "↓ {} ↑ {}",
                    format_rate_compact(iface.rx_bps),
                    format_rate_compact(iface.tx_bps)
                )
            } else {
                format!(
                    "↓ {} ↑ {} ({speed_suffix})",
                    format_rate_compact(iface.rx_bps),
                    format_rate_compact(iface.tx_bps)
                )
            };
            items.push(PopupItem::KeyValue {
                label,
                value,
                tone: if is_primary {
                    ValueTone::Primary
                } else {
                    ValueTone::Secondary
                },
            });
        }
    }

    items.push(PopupItem::Divider);
    items.push(PopupItem::Note(
        "数据来自 GetIfTable2 字节差分，主出口自动优选".to_string(),
    ));
    items.push(PopupItem::Note(
        "可在 config.toml 指定网卡兼容代理 TUN 流量".to_string(),
    ));

    let badge = if net.all_interfaces.is_empty() {
        None
    } else {
        Some(format!("{} 活跃", net.all_interfaces.len()))
    };

    PopupDocument {
        block: BlockKind::Net,
        title: "NET · 全活跃网卡速率".to_string(),
        badge,
        width_dip: 320.0,
        items,
    }
}

fn format_link_speed_short(bps: u64) -> String {
    if bps == 0 {
        String::new()
    } else if bps >= 1_000_000_000 {
        let gbps = bps as f64 / 1_000_000_000.0;
        if (gbps - gbps.round()).abs() < 0.05 {
            format!("{gbps:.0}G")
        } else {
            format!("{gbps:.1}G")
        }
    } else if bps >= 1_000_000 {
        format!("{}M", bps / 1_000_000)
    } else {
        format!("{}K", bps / 1_000)
    }
}

fn build_disk_doc(frame: &FrameData) -> PopupDocument {
    let disk = &frame.snap.disk;
    let busy = if disk.busy_pct.is_finite() {
        format!("{:.0}%", disk.busy_pct.clamp(0.0, 100.0))
    } else {
        "--".to_string()
    };
    let queue = if disk.queue_len.is_finite() {
        format!("{:.2}", disk.queue_len.max(0.0))
    } else {
        "--".to_string()
    };

    let items = vec![
        PopupItem::KeyValue {
            label: "物理磁盘忙时 (% Disk Time)".to_string(),
            value: busy,
            tone: if disk.busy_pct > 90.0 {
                ValueTone::Warn
            } else {
                ValueTone::Primary
            },
        },
        PopupItem::KeyValue {
            label: "读取吞吐 (Read)".to_string(),
            value: format_rate_compact(disk.read_bps),
            tone: ValueTone::Accent,
        },
        PopupItem::KeyValue {
            label: "写入吞吐 (Write)".to_string(),
            value: format_rate_compact(disk.write_bps),
            tone: ValueTone::Secondary,
        },
        PopupItem::KeyValue {
            label: "当前 I/O 队列长度 (Queue)".to_string(),
            value: queue,
            tone: if disk.queue_len >= 2.0 {
                ValueTone::Warn
            } else {
                ValueTone::Secondary
            },
        },
        PopupItem::Divider,
        PopupItem::Note("忙时 >90% 持续 3 秒触发琥珀警告，非瞬时抖动".to_string()),
        PopupItem::Note("队列长度 >2 表示存在并发 I/O 排队等待".to_string()),
    ];

    PopupDocument {
        block: BlockKind::Disk,
        title: "DISK · 读写分列与队列口径".to_string(),
        badge: None,
        width_dip: 304.0,
        items,
    }
}

fn build_proc_doc(frame: &FrameData) -> PopupDocument {
    let mut items = vec![PopupItem::ProcColumnsHeader];

    if frame.snap.procs.is_empty() {
        items.push(PopupItem::KeyValue {
            label: "进程列表".to_string(),
            value: "暂无采样数据".to_string(),
            tone: ValueTone::Secondary,
        });
    } else {
        for row in frame.snap.procs.iter().take(MAX_PROCS_SHOWN) {
            let mut name = format_proc_display_name(&row.name, true);
            if row.instance_count > 1 {
                name.push_str(&format!(" ({})", row.instance_count));
            }
            if row.access_limited {
                name.push_str(" ·");
            }
            items.push(PopupItem::ProcCompareRow {
                name,
                private_ws: format_bytes_compact(row.private_ws_bytes),
                private_commit: format_bytes_compact(row.private_commit_bytes),
                hot: row.private_ws_bytes > PROC_HOT_MEM_BYTES,
            });
        }
    }

    items.push(PopupItem::Divider);
    items.push(PopupItem::Note(
        "私有WS = 此刻真实占用物理内存（默认排序）".to_string(),
    ));
    items.push(PopupItem::Note(
        "私有提交 = 含已换出页面文件的进程私有承诺".to_string(),
    ));

    PopupDocument {
        block: BlockKind::Proc,
        title: "PROC · 私有工作集 vs 私有提交".to_string(),
        badge: Some(format!(
            "TOP {}",
            frame.snap.procs.len().min(MAX_PROCS_SHOWN)
        )),
        width_dip: 320.0,
        items,
    }
}

fn build_clock_doc(frame: &FrameData) -> PopupDocument {
    let wt = frame.snap.wall_time;
    let wd = weekday_cn(wt.weekday);
    let exact_time = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        wt.year, wt.month, wt.day, wt.hour, wt.minute, wt.second
    );
    let host_and_day = if wd.is_empty() {
        frame.snap.hostname.clone()
    } else if frame.snap.hostname.is_empty() {
        wd.to_string()
    } else {
        format!("{wd} · {}", frame.snap.hostname)
    };
    let uptime_full = format_uptime_exact(frame.snap.uptime_s);

    let items = vec![
        PopupItem::KeyValue {
            label: "精确本地时间".to_string(),
            value: exact_time,
            tone: ValueTone::Primary,
        },
        PopupItem::KeyValue {
            label: "星期 / 主机名".to_string(),
            value: host_and_day,
            tone: ValueTone::Secondary,
        },
        PopupItem::KeyValue {
            label: "系统开机时长".to_string(),
            value: uptime_full,
            tone: ValueTone::Accent,
        },
        PopupItem::Divider,
        PopupItem::Note("主条省略秒位以减少视觉跳动，浮层精确到秒".to_string()),
    ];

    PopupDocument {
        block: BlockKind::Clock,
        title: "CLOCK · 精确时间与运行状态".to_string(),
        badge: None,
        width_dip: 296.0,
        items,
    }
}

fn build_temp_doc(frame: &FrameData) -> PopupDocument {
    let mut items = Vec::new();
    let badge = frame
        .snap
        .temp
        .as_ref()
        .filter(|t| !t.source.is_empty())
        .map(|t| t.source.clone());

    if let Some(temp) = &frame.snap.temp {
        items.push(PopupItem::KeyValue {
            label: "CPU 封装温度".to_string(),
            value: temp
                .cpu_pkg_c
                .filter(|v| v.is_finite())
                .map(|c| format!("{c:.0}°C"))
                .unwrap_or_else(|| "--".to_string()),
            tone: ValueTone::Primary,
        });
        items.push(PopupItem::KeyValue {
            label: "GPU 温度".to_string(),
            value: temp
                .gpu_c
                .filter(|v| v.is_finite())
                .map(|c| format!("{c:.0}°C"))
                .unwrap_or_else(|| "--".to_string()),
            tone: ValueTone::Secondary,
        });
        items.push(PopupItem::KeyValue {
            label: "风扇转速".to_string(),
            value: temp
                .fan_rpm
                .map(|rpm| format!("{rpm} RPM"))
                .unwrap_or_else(|| "--".to_string()),
            tone: ValueTone::Secondary,
        });
    } else {
        items.push(PopupItem::KeyValue {
            label: "温度桥状态".to_string(),
            value: "未连接".to_string(),
            tone: ValueTone::Secondary,
        });
    }

    items.push(PopupItem::Divider);
    items.push(PopupItem::Note(
        "不内嵌内核驱动，仅读取外部温度桥 / NVML".to_string(),
    ));

    PopupDocument {
        block: BlockKind::Temp,
        title: "TEMP · 温度传感器口径".to_string(),
        badge,
        width_dip: 296.0,
        items,
    }
}

fn format_pct_opt(pct: Option<f32>, decimals: usize, clamp_100: bool) -> String {
    let Some(v) = pct.filter(|x| x.is_finite()) else {
        return "--".to_string();
    };
    let val = if clamp_100 {
        v.clamp(0.0, 100.0)
    } else {
        v.max(0.0)
    };
    format!("{val:.decimals$}%")
}

/// Formats uptime seconds with full precision down to seconds (e.g. `"3d 04h 05m 12s"`).
pub fn format_uptime_exact(secs: u64) -> String {
    let days = secs / 86_400;
    let hours = (secs % 86_400) / 3_600;
    let mins = (secs % 3_600) / 60;
    let rem_s = secs % 60;
    if days > 0 {
        format!("{days}d {hours:02}h {mins:02}m {rem_s:02}s")
    } else if hours > 0 {
        format!("{hours}h {mins:02}m {rem_s:02}s")
    } else {
        format!("{mins}m {rem_s:02}s")
    }
}

#[derive(Clone, Debug)]
struct HoverTarget {
    block: BlockKind,
    block_rect: RectF,
    monitor: MonitorRect,
    strip_top_y: i32,
    strip_bottom_y: i32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RenderedPopupKey {
    seq: u64,
    block: BlockKind,
    theme: ThemeTokens,
    rect: RectI,
    dpi: u32,
}

/// Lazily created Direct2D/DXGI surface bound strictly to a minimum-power iGPU or WARP.
struct PopupSurface {
    _d3d_device: ID3D11Device,
    _d3d_ctx: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    d2d_ctx: ID2D1DeviceContext,
    target_bitmap: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,
    fonts: FontRegistry,
    width: u32,
    height: u32,
    dpi: u32,
}

impl PopupSurface {
    fn new(hwnd: HWND, width: u32, height: u32, dpi: u32) -> Result<Self, RenderError> {
        let safe_w = width.max(1);
        let safe_h = height.max(1);
        let safe_dpi = dpi.max(96);

        // SAFETY: Harmless if COM is already initialized on this UI thread.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };

        // SAFETY: Standard DXGI factory creation.
        let dxgi_factory: IDXGIFactory2 =
            unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }?;
        let (d3d_device, d3d_ctx) = create_minimum_power_d3d11_device(&dxgi_factory)?;

        let swap_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: safe_w,
            Height: safe_h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: false.into(),
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            Flags: 0,
        };

        // SAFETY: `d3d_device`, `hwnd`, and `swap_desc` are valid.
        let swap_chain = unsafe {
            dxgi_factory.CreateSwapChainForHwnd(&d3d_device, hwnd, &swap_desc, None, None)
        }?;
        // SAFETY: Valid HWND and factory.
        let _ = unsafe { dxgi_factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER) };

        // SAFETY: Standard single-threaded Direct2D 1.1 factory.
        let d2d_factory: ID2D1Factory1 =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }?;
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        // SAFETY: `dxgi_device` belongs to `d3d_device`.
        let d2d_device = unsafe { d2d_factory.CreateDevice(&dxgi_device) }?;
        // SAFETY: Valid `ID2D1Device`.
        let d2d_ctx = unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }?;

        let target_bitmap = create_swapchain_target_bitmap(&swap_chain, &d2d_ctx, safe_dpi)?;
        // SAFETY: Valid `d2d_ctx` and `target_bitmap`.
        unsafe {
            d2d_ctx.SetTarget(&target_bitmap);
            d2d_ctx.SetDpi(safe_dpi as f32, safe_dpi as f32);
            d2d_ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        }

        let init_color = D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        // SAFETY: Valid `d2d_ctx`.
        let brush = unsafe { d2d_ctx.CreateSolidColorBrush(&init_color, None) }?;

        // SAFETY: Shared DirectWrite factory (reuses Windows FontCache).
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }?;
        let default_cjk = Config::default().ui.font_cjk_fallbacks;
        let fonts = FontRegistry::new(dwrite, &default_cjk)?;

        Ok(Self {
            _d3d_device: d3d_device,
            _d3d_ctx: d3d_ctx,
            swap_chain,
            d2d_factory,
            _d2d_device: d2d_device,
            d2d_ctx,
            target_bitmap: Some(target_bitmap),
            brush,
            fonts,
            width: safe_w,
            height: safe_h,
            dpi: safe_dpi,
        })
    }

    fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<(), RenderError> {
        let safe_w = width.max(1);
        let safe_h = height.max(1);
        let safe_dpi = dpi.max(96);
        if self.width == safe_w && self.height == safe_h && self.dpi == safe_dpi {
            return Ok(());
        }

        // SAFETY: Must unbind target bitmap before releasing backbuffer references.
        unsafe {
            self.d2d_ctx.SetTarget(None);
        }
        self.target_bitmap.take();

        // SAFETY: All backbuffer references released.
        unsafe {
            self.swap_chain.ResizeBuffers(
                0,
                safe_w,
                safe_h,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )
        }?;

        let target_bitmap =
            create_swapchain_target_bitmap(&self.swap_chain, &self.d2d_ctx, safe_dpi)?;
        // SAFETY: Valid recreated bitmap and context.
        unsafe {
            self.d2d_ctx.SetTarget(&target_bitmap);
            self.d2d_ctx.SetDpi(safe_dpi as f32, safe_dpi as f32);
            self.d2d_ctx
                .SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        }

        self.target_bitmap = Some(target_bitmap);
        self.width = safe_w;
        self.height = safe_h;
        self.dpi = safe_dpi;
        Ok(())
    }

    fn render_document(
        &mut self,
        doc: &PopupDocument,
        theme: &ThemeTokens,
    ) -> Result<(), RenderError> {
        let dpi_scale = (self.dpi as f32 / 96.0).max(0.5);
        let logical_w = self.width as f32 / dpi_scale;
        let logical_h = self.height as f32 / dpi_scale;

        // SAFETY: Active target bitmap bound; single-threaded UI draw.
        unsafe {
            self.d2d_ctx.BeginDraw();
            let clear = rgba_to_d2d(theme.bg_raise);
            self.d2d_ctx.Clear(Some(&clear));
        }

        {
            let mut canvas = D2DCanvas {
                ctx: &self.d2d_ctx,
                d2d_factory: &self.d2d_factory,
                brush: &self.brush,
                fonts: &mut self.fonts,
                theme,
                dpi_scale,
            };
            draw_popup_document(&mut canvas, doc, logical_w, logical_h);
        }

        // SAFETY: Paired with `BeginDraw()`.
        let end_res = unsafe { self.d2d_ctx.EndDraw(None, None) };
        if let Err(err) = end_res {
            if err.code() == D2DERR_RECREATE_TARGET {
                return Err(RenderError::DeviceLost {
                    hresult: err.code().0 as u32,
                });
            }
            return Err(RenderError::Backend {
                api: "ID2D1DeviceContext::EndDraw",
                hresult: err.code().0 as u32,
                message: err.message(),
            });
        }

        // Immediate non-blocking present (popup redraws at most 1 Hz or on hover switch).
        // SAFETY: Valid swapchain.
        let present_hr = unsafe { self.swap_chain.Present(0, DXGI_PRESENT(0)) };
        if present_hr.is_err() {
            if present_hr == DXGI_ERROR_DEVICE_REMOVED || present_hr == DXGI_ERROR_DEVICE_RESET {
                return Err(RenderError::DeviceLost {
                    hresult: present_hr.0 as u32,
                });
            }
            return Err(RenderError::Backend {
                api: "IDXGISwapChain1::Present",
                hresult: present_hr.0 as u32,
                message: present_hr.message(),
            });
        }

        Ok(())
    }
}

fn draw_popup_document(
    canvas: &mut D2DCanvas<'_>,
    doc: &PopupDocument,
    logical_w: f32,
    logical_h: f32,
) {
    let theme = *canvas.theme;

    // 1 px crisp hairline border (`theme.line_hair`), zero shadow.
    canvas.stroke_rect_1px(RectF::new(0.0, 0.0, logical_w, logical_h), theme.line_hair);

    let x0 = POPUP_PAD_X;
    let inner_w = (logical_w - POPUP_PAD_X * 2.0).max(16.0);
    let mut y = POPUP_PAD_Y;

    // Header row: title + optional right-aligned badge.
    let badge_w = if let Some(badge) = &doc.badge {
        let badge_style = TextStyle::mono(10.0, TextWeight::Medium)
            .with_align(TextAlign::Right)
            .with_vcenter(true)
            .with_ellipsis(false);
        let (bw, _) = canvas.measure_text(badge, badge_style, inner_w * 0.45, HEADER_HEIGHT);
        canvas.draw_text(
            badge,
            RectF::new(x0 + inner_w - bw - 4.0, y, bw + 4.0, HEADER_HEIGHT),
            badge_style,
            theme.accent,
        );
        bw + 10.0
    } else {
        0.0
    };

    let title_style = TextStyle::sans(12.0, TextWeight::SemiBold)
        .with_vcenter(true)
        .with_ellipsis(true);
    canvas.draw_text(
        &doc.title,
        RectF::new(x0, y, (inner_w - badge_w).max(24.0), HEADER_HEIGHT),
        title_style,
        theme.text_primary,
    );
    y += HEADER_HEIGHT;

    // Header separator line.
    canvas.draw_hline(x0, x0 + inner_w, y + 3.0, theme.line_hair);
    y += HEADER_DIVIDER_GAP;

    let label_style = TextStyle::sans(11.0, TextWeight::Regular)
        .with_vcenter(true)
        .with_ellipsis(true);
    let value_style = TextStyle::mono(11.0, TextWeight::Medium)
        .with_align(TextAlign::Right)
        .with_vcenter(true)
        .with_ellipsis(true);
    let note_style = TextStyle::sans(11.0, TextWeight::Regular)
        .with_vcenter(true)
        .with_ellipsis(true);

    let mut prev_was_divider = true;
    for item in &doc.items {
        match item {
            PopupItem::KeyValue { label, value, tone } => {
                let (val_w, _) =
                    canvas.measure_text(value, value_style, inner_w * 0.65, ROW_HEIGHT);
                let draw_val_w = (val_w + 4.0).min(inner_w * 0.68);
                let lbl_w = (inner_w - draw_val_w - 6.0).max(24.0);

                canvas.draw_text(
                    label,
                    RectF::new(x0, y, lbl_w, ROW_HEIGHT),
                    label_style,
                    theme.text_secondary,
                );
                canvas.draw_text(
                    value,
                    RectF::new(x0 + inner_w - draw_val_w, y, draw_val_w, ROW_HEIGHT),
                    value_style,
                    tone.color(&theme),
                );
                y += ROW_HEIGHT;
                prev_was_divider = false;
            }
            PopupItem::SectionHeader {
                title,
                badge,
                badge_tone,
            } => {
                if !prev_was_divider {
                    y += SECTION_TOP_GAP;
                }
                let sec_badge_w = if let Some(b) = badge {
                    let bs = TextStyle::mono(10.0, TextWeight::Medium)
                        .with_align(TextAlign::Right)
                        .with_vcenter(true)
                        .with_ellipsis(false);
                    let (bw, _) = canvas.measure_text(b, bs, inner_w * 0.45, SECTION_HEIGHT);
                    canvas.draw_text(
                        b,
                        RectF::new(x0 + inner_w - bw - 2.0, y, bw + 2.0, SECTION_HEIGHT),
                        bs,
                        badge_tone.color(&theme),
                    );
                    bw + 8.0
                } else {
                    0.0
                };
                let sec_style = TextStyle::sans(11.0, TextWeight::Medium)
                    .with_vcenter(true)
                    .with_ellipsis(true);
                canvas.draw_text(
                    title,
                    RectF::new(x0, y, (inner_w - sec_badge_w).max(24.0), SECTION_HEIGHT),
                    sec_style,
                    theme.text_primary,
                );
                y += SECTION_HEIGHT;
                prev_was_divider = false;
            }
            PopupItem::ProcColumnsHeader => {
                const COMMIT_W: f32 = 62.0;
                const WS_W: f32 = 62.0;
                let commit_x = x0 + inner_w - COMMIT_W;
                let ws_x = commit_x - WS_W - 6.0;
                let name_w = (ws_x - x0 - 6.0).max(24.0);

                let hdr_left = TextStyle::sans(10.0, TextWeight::Medium)
                    .with_vcenter(true)
                    .with_ellipsis(false);
                let hdr_right = hdr_left.with_align(TextAlign::Right);

                canvas.draw_text(
                    "进程",
                    RectF::new(x0, y, name_w, PROC_HDR_HEIGHT),
                    hdr_left,
                    theme.text_label,
                );
                canvas.draw_text(
                    "私有WS",
                    RectF::new(ws_x, y, WS_W, PROC_HDR_HEIGHT),
                    hdr_right,
                    theme.text_label,
                );
                canvas.draw_text(
                    "私有提交",
                    RectF::new(commit_x, y, COMMIT_W, PROC_HDR_HEIGHT),
                    hdr_right,
                    theme.text_label,
                );
                y += PROC_HDR_HEIGHT;
                prev_was_divider = false;
            }
            PopupItem::ProcCompareRow {
                name,
                private_ws,
                private_commit,
                hot,
            } => {
                const COMMIT_W: f32 = 62.0;
                const WS_W: f32 = 62.0;
                let commit_x = x0 + inner_w - COMMIT_W;
                let ws_x = commit_x - WS_W - 6.0;
                let name_w = (ws_x - x0 - 6.0).max(24.0);

                let name_color = if *hot {
                    theme.text_primary
                } else {
                    theme.text_secondary
                };
                let ws_color = if *hot { theme.warn } else { theme.accent };

                canvas.draw_text(
                    name,
                    RectF::new(x0, y, name_w, ROW_HEIGHT),
                    label_style,
                    name_color,
                );
                canvas.draw_text(
                    private_ws,
                    RectF::new(ws_x, y, WS_W, ROW_HEIGHT),
                    value_style,
                    ws_color,
                );
                canvas.draw_text(
                    private_commit,
                    RectF::new(commit_x, y, COMMIT_W, ROW_HEIGHT),
                    value_style,
                    theme.text_secondary,
                );
                y += ROW_HEIGHT;
                prev_was_divider = false;
            }
            PopupItem::Note(text) => {
                canvas.draw_text(
                    text,
                    RectF::new(x0, y, inner_w, NOTE_HEIGHT),
                    note_style,
                    theme.text_label,
                );
                y += NOTE_HEIGHT;
                prev_was_divider = false;
            }
            PopupItem::Divider => {
                canvas.draw_hline(x0, x0 + inner_w, y + 3.0, theme.line_hair);
                y += DIVIDER_HEIGHT;
                prev_was_divider = true;
            }
            PopupItem::CpuHeatmap {
                core_count,
                per_core,
            } => {
                let (grid_w, grid_h) = heatmap_grid_size(*core_count);
                if grid_h > 0.0 {
                    // Sub-label + 5-tier compact color key on the right.
                    let lbl = format!(
                        "单核负载 ({} 核)",
                        (*core_count).min(MAX_HEATMAP_CORES as u8)
                    );
                    canvas.draw_text(
                        &lbl,
                        RectF::new(x0, y, inner_w * 0.55, HEATMAP_LABEL_HEIGHT),
                        TextStyle::sans(10.5, TextWeight::Medium)
                            .with_vcenter(true)
                            .with_ellipsis(true),
                        theme.text_secondary,
                    );

                    // Draw 5 tiny swatch ticks on the right to illustrate 0 -> 100% scale.
                    let tier_samples = [0.0f32, 25.0, 55.0, 80.0, 96.0];
                    let swatch_w = 8.0f32;
                    let swatch_h = 6.0f32;
                    let swatch_gap = 2.0f32;
                    let total_sw_w = 5.0 * swatch_w + 4.0 * swatch_gap;
                    let sw_x0 = x0 + inner_w - total_sw_w;
                    let sw_y = y + (HEATMAP_LABEL_HEIGHT - swatch_h) * 0.5;
                    for (i, &sample) in tier_samples.iter().enumerate() {
                        let sx = sw_x0 + (i as f32) * (swatch_w + swatch_gap);
                        canvas.fill_rect(
                            RectF::new(sx, sw_y, swatch_w, swatch_h),
                            core_heat_color(sample, &theme),
                        );
                    }

                    y += HEATMAP_LABEL_HEIGHT;

                    // Center heatmap horizontally inside the popup if narrower than inner_w.
                    let grid_x = x0 + ((inner_w - grid_w) * 0.5).max(0.0);
                    draw_cpu_heatmap(canvas, grid_x, y, per_core, *core_count);
                    y += grid_h + HEATMAP_BOTTOM_GAP;
                }
                prev_was_divider = false;
            }
        }
    }
}

/// Independent borderless popup HWND controller for metric-reconciliation tooltips and
/// the embedded 32-core (up to 64-core) CPU heatmap.
///
/// Guarantees:
/// - Created with `WS_POPUP` and `WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST`.
/// - Shown exclusively via `ShowWindow(hwnd, SW_SHOWNOACTIVATE)` — never steals foreground focus
///   and never appears in the taskbar or `Alt+Tab`.
/// - Positioned below the strip (`y = strip_bottom_y + 4`), auto-flipping above when
///   `anchor == Anchor::Bottom` or near the bottom edge, and horizontally clamped inside
///   `[monitor.x + 8, monitor.x + monitor.width - popup_w - 8]`.
/// - Uses a lazy minimum-power iGPU / WARP Direct2D surface so sleeping discrete GPUs are never woken.
pub struct PopupController {
    hwnd: HWND,
    debounce: HoverDebounce,
    anchor: Anchor,
    strip_height_px: i32,
    explicit_strip_top_y: Option<i32>,
    target: Option<HoverTarget>,
    visible: bool,
    current_rect: Option<RectI>,
    last_rendered: Option<RenderedPopupKey>,
    surface: Option<PopupSurface>,
}

impl PopupController {
    /// Creates the hidden independent borderless popup HWND (`WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST`).
    pub fn new() -> Result<Self, PopupError> {
        ensure_popup_class_registered()?;
        let hwnd = create_popup_hwnd()?;

        Ok(Self {
            hwnd,
            debounce: HoverDebounce::new(),
            anchor: Anchor::Top,
            strip_height_px: DEFAULT_STRIP_HEIGHT_PX,
            explicit_strip_top_y: None,
            target: None,
            visible: false,
            current_rect: None,
            last_rendered: None,
            surface: None,
        })
    }

    /// Returns the raw native Win32 `HWND` value of the independent popup window.
    pub fn hwnd(&self) -> isize {
        self.hwnd.0 as isize
    }

    /// Returns whether the popup window is currently visible on screen.
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    /// Returns `true` while the 200 ms show or 80 ms hide hover debounce timer is running.
    pub fn is_debouncing(&self) -> bool {
        matches!(
            self.debounce.state(),
            HoverState::PendingShow { .. } | HoverState::PendingHide { .. }
        )
    }

    /// Returns the currently active block if the popup is visible (or pending hide).
    pub fn active_block(&self) -> Option<BlockKind> {
        self.debounce.visible_block()
    }

    /// Returns the current screen-space rectangle of the popup when visible.
    pub fn current_rect(&self) -> Option<RectI> {
        self.current_rect
    }

    /// Configures strip edge anchor (`Top` or `Bottom`) used to determine whether the popup opens
    /// below `strip_bottom_y + 4` or flips above `strip_top_y - popup_h - 4`.
    pub fn set_anchor(&mut self, anchor: Anchor) {
        self.anchor = anchor;
    }

    /// Explicitly configures strip edge anchor and top Y coordinate (physical screen pixels).
    pub fn set_strip_bounds(&mut self, anchor: Anchor, strip_top_y: i32, strip_height_px: i32) {
        self.anchor = anchor;
        self.explicit_strip_top_y = Some(strip_top_y);
        if strip_height_px > 0 {
            self.strip_height_px = strip_height_px;
        }
    }

    /// Called whenever pointer hover changes over the main strip
    /// (`AppBar` mode directly; `Overlay` mode only while interactive).
    pub fn on_hover_change(
        &mut self,
        hovered: Option<(BlockKind, RectF)>,
        monitor: &MonitorRect,
        strip_bottom_y: i32,
    ) {
        self.on_hover_change_at(hovered, monitor, strip_bottom_y, Instant::now());
    }

    fn on_hover_change_at(
        &mut self,
        hovered: Option<(BlockKind, RectF)>,
        monitor: &MonitorRect,
        strip_bottom_y: i32,
        now: Instant,
    ) {
        match hovered {
            Some((block, block_rect)) => {
                let dpi_scale = monitor_dpi_scale(monitor);
                let inferred_h = if block_rect.h.is_finite() && block_rect.h > 0.0 {
                    let dip_h = block_rect.y.max(0.0) * 2.0 + block_rect.h;
                    ((dip_h * dpi_scale).round() as i32).clamp(80, 400)
                } else {
                    self.strip_height_px
                };
                let strip_top_y = self
                    .explicit_strip_top_y
                    .unwrap_or_else(|| strip_bottom_y - inferred_h);

                self.target = Some(HoverTarget {
                    block,
                    block_rect,
                    monitor: monitor.clone(),
                    strip_top_y,
                    strip_bottom_y,
                });
                self.debounce.on_hover(Some(block), now);
            }
            None => {
                self.debounce.on_hover(None, now);
            }
        }
    }

    /// Drives the `200 ms` show / `80 ms` hide debounce state machine and redraws the popup
    /// with the latest [`FrameData`] and [`ThemeTokens`] whenever visible.
    pub fn tick(&mut self, frame: &FrameData, theme: &ThemeTokens) {
        self.tick_at(frame, theme, Instant::now());
    }

    fn tick_at(&mut self, frame: &FrameData, theme: &ThemeTokens, now: Instant) {
        let Some(visible_block) = self.debounce.tick(now) else {
            if self.visible {
                self.hide_window_only();
            }
            return;
        };

        let Some(target) = self.target.clone() else {
            if self.visible {
                self.hide_window_only();
            }
            return;
        };

        let doc = build_popup_document(visible_block, frame);
        let (logical_w, logical_h) = doc.logical_size();
        let dpi = monitor_dpi(&target.monitor);
        let dpi_scale = monitor_dpi_scale(&target.monitor);
        let phys_w = (logical_w * dpi_scale).ceil().max(1.0) as i32;
        let phys_h = (logical_h * dpi_scale).ceil().max(1.0) as i32;

        let rect = compute_popup_rect(
            target.block_rect,
            (phys_w, phys_h),
            &target.monitor,
            self.anchor,
            target.strip_top_y,
            target.strip_bottom_y,
        );

        let key = RenderedPopupKey {
            seq: frame.snap.seq,
            block: target.block,
            theme: *theme,
            rect,
            dpi,
        };

        let geometry_changed = self.current_rect != Some(rect);
        if geometry_changed {
            // SAFETY: Valid popup HWND; `SWP_NOACTIVATE` ensures focus is never stolen.
            if let Err(err) = unsafe {
                SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOPMOST),
                    rect.x,
                    rect.y,
                    rect.width,
                    rect.height,
                    SWP_NOACTIVATE,
                )
            } {
                log::warn!("Popup SetWindowPos failed: {err}");
            }
            self.current_rect = Some(rect);
        }

        let needs_redraw = !self.visible || self.last_rendered.as_ref() != Some(&key);
        if needs_redraw {
            if let Err(err) =
                self.render_into_surface(&doc, theme, rect.width as u32, rect.height as u32, dpi)
            {
                log::warn!("Popup Direct2D render failed: {err}");
            } else {
                self.last_rendered = Some(key);
            }
        }

        if !self.visible {
            // SAFETY: Show without activating or stealing foreground focus.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
            }
            self.visible = true;
        }
    }

    /// Immediately hides the popup window and resets the hover debounce state machine.
    pub fn hide_immediately(&mut self) {
        self.debounce.hide_immediately();
        self.target = None;
        self.hide_window_only();
    }

    /// Hides any visible hover popup and bridges a right-click on the main strip to the native
    /// Win32 context menu (`platform::tray::show_context_menu`).
    pub fn handle_right_click(
        &mut self,
        owner_hwnd: isize,
        screen_x: i32,
        screen_y: i32,
        menu_state: &MenuState,
    ) -> Option<TrayAction> {
        self.hide_immediately();
        handle_strip_right_click(owner_hwnd, screen_x, screen_y, menu_state)
    }

    fn hide_window_only(&mut self) {
        if self.visible && !self.hwnd.is_invalid() {
            // SAFETY: Valid popup HWND.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
        }
        self.visible = false;
        self.last_rendered = None;
    }

    fn render_into_surface(
        &mut self,
        doc: &PopupDocument,
        theme: &ThemeTokens,
        width: u32,
        height: u32,
        dpi: u32,
    ) -> Result<(), RenderError> {
        if self.surface.is_none() {
            self.surface = Some(PopupSurface::new(self.hwnd, width, height, dpi)?);
        }

        let res = if let Some(surface) = self.surface.as_mut() {
            surface.resize(width, height, dpi)?;
            surface.render_document(doc, theme)
        } else {
            Ok(())
        };

        if let Err(RenderError::DeviceLost { .. }) = res {
            // Drop and recreate once on D2D/DXGI device loss.
            self.surface.take();
            let mut surface = PopupSurface::new(self.hwnd, width, height, dpi)?;
            surface.render_document(doc, theme)?;
            self.surface = Some(surface);
            return Ok(());
        }

        res
    }
}

impl Drop for PopupController {
    fn drop(&mut self) {
        self.hide_window_only();
        // Release DXGI/D2D COM objects before destroying the owning HWND.
        self.surface.take();
        if !self.hwnd.is_invalid() {
            // SAFETY: `self.hwnd` was created and owned by `PopupController`.
            let _ = unsafe { DestroyWindow(self.hwnd) };
            self.hwnd = HWND::default();
        }
    }
}

/// Bridges a right-click on the main strip directly to `platform::tray::show_context_menu`
/// using screen coordinates `(screen_x, screen_y)` so the menu is never clipped by the 200 px strip.
pub fn handle_strip_right_click(
    owner_hwnd: isize,
    screen_x: i32,
    screen_y: i32,
    menu_state: &MenuState,
) -> Option<TrayAction> {
    if owner_hwnd == 0 {
        return None;
    }
    tray::show_context_menu(owner_hwnd, screen_x, screen_y, menu_state)
}

/// Converts strip client-area coordinates `(client_x, client_y)` into physical screen coordinates.
pub fn client_to_screen_point(hwnd: isize, client_x: i32, client_y: i32) -> Option<(i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    let mut pt = POINT {
        x: client_x,
        y: client_y,
    };
    let handle = HWND(hwnd as *mut c_void);
    // SAFETY: `handle` is non-null and `pt` is a valid mutable `POINT`.
    if unsafe { ClientToScreen(handle, &mut pt) }.as_bool() {
        Some((pt.x, pt.y))
    } else {
        None
    }
}

/// Convenience wrapper for `WM_RBUTTONUP` handlers receiving strip client coordinates:
/// converts to screen coordinates via `ClientToScreen` and opens [`handle_strip_right_click`].
pub fn handle_strip_client_right_click(
    owner_hwnd: isize,
    client_x: i32,
    client_y: i32,
    menu_state: &MenuState,
) -> Option<TrayAction> {
    let (screen_x, screen_y) = client_to_screen_point(owner_hwnd, client_x, client_y)?;
    handle_strip_right_click(owner_hwnd, screen_x, screen_y, menu_state)
}

fn ensure_popup_class_registered() -> Result<(), PopupError> {
    let result = CLASS_REGISTER.get_or_init(|| {
        // SAFETY: Querying current module HINSTANCE.
        let hmodule = unsafe { GetModuleHandleW(None) }
            .map_err(|e| format!("GetModuleHandleW failed: {e}"))?;
        let hinstance = HINSTANCE(hmodule.0);

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(popup_wnd_proc),
            hInstance: hinstance,
            lpszClassName: POPUP_CLASS_NAME,
            ..Default::default()
        };

        // SAFETY: `wc` is properly initialized with valid `cbSize`, `lpfnWndProc`, and static class name.
        let atom = unsafe { RegisterClassExW(&wc) };
        if atom == 0 {
            // SAFETY: `GetLastError` is always safe.
            let err = unsafe { GetLastError() };
            // ERROR_CLASS_ALREADY_EXISTS (1410) is benign.
            if err.0 != 1410 {
                return Err(format!(
                    "RegisterClassExW failed with Win32 error {}",
                    err.0
                ));
            }
        }
        Ok(())
    });

    match result {
        Ok(()) => Ok(()),
        Err(msg) => Err(PopupError::Win32 {
            api: "RegisterClassExW",
            code: 0,
            message: msg.clone(),
        }),
    }
}

fn create_popup_hwnd() -> Result<HWND, PopupError> {
    // SAFETY: Querying current module HINSTANCE.
    let hmodule = unsafe { GetModuleHandleW(None) }.map_err(|e| PopupError::Win32 {
        api: "GetModuleHandleW",
        code: e.code().0 as u32,
        message: e.message(),
    })?;
    let hinstance = HINSTANCE(hmodule.0);

    let ex_style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST;
    let style = WS_POPUP;

    // SAFETY: Class is registered; window starts hidden (no `WS_VISIBLE`) and never activates.
    let hwnd = unsafe {
        CreateWindowExW(
            ex_style,
            POPUP_CLASS_NAME,
            w!(""),
            style,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| PopupError::Win32 {
        api: "CreateWindowExW",
        code: e.code().0 as u32,
        message: e.message(),
    })?;

    // Disable DWM non-client drop shadow and Win11 system rounding (best-effort).
    let nc_policy = DWMNCRP_DISABLED;
    // SAFETY: Pointer and byte size match `DWMNCRENDERINGPOLICY`.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            (&nc_policy as *const _) as *const c_void,
            size_of_val(&nc_policy) as u32,
        )
    };
    let corner_pref = DWMWCP_DONOTROUND;
    // SAFETY: Pointer and byte size match `DWM_WINDOW_CORNER_PREFERENCE`.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const _) as *const c_void,
            size_of_val(&corner_pref) as u32,
        )
    };

    Ok(hwnd)
}

unsafe extern "system" fn popup_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_ERASEBKGND => LRESULT(1),
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

fn create_minimum_power_d3d11_device(
    _dxgi_factory: &IDXGIFactory2,
) -> Result<(ID3D11Device, ID3D11DeviceContext), RenderError> {
    let feature_levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];

    // Use WARP software rasterizer for the low-frequency 2D popup so neither AMD nor NVIDIA
    // D3D11 user-mode drivers are loaded and sleeping discrete GPUs are never woken.
    let mut device: Option<ID3D11Device> = None;
    let mut ctx: Option<ID3D11DeviceContext> = None;
    // SAFETY: Standard D3D11 WARP creation.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
    }?;

    match (device, ctx) {
        (Some(d), Some(c)) => Ok((d, c)),
        _ => Err(RenderError::Other(
            "D3D11CreateDevice(WARP) returned null device or context".to_string(),
        )),
    }
}

fn create_swapchain_target_bitmap(
    swap_chain: &IDXGISwapChain1,
    d2d_ctx: &ID2D1DeviceContext,
    dpi: u32,
) -> Result<ID2D1Bitmap1, RenderError> {
    // SAFETY: Backbuffer 0 is always present on a valid flip-discard swapchain.
    let surface: IDXGISurface = unsafe { swap_chain.GetBuffer(0) }?;
    let props = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: dpi as f32,
        dpiY: dpi as f32,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        colorContext: std::mem::ManuallyDrop::new(None),
    };
    // SAFETY: `surface` and `props` match BGRA8 opaque format.
    let bitmap = unsafe { d2d_ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props)) }?;
    Ok(bitmap)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{mock_frame, TempMetrics};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowLongPtrW, IsWindowVisible, GWL_EXSTYLE, GWL_STYLE,
        WS_EX_APPWINDOW,
    };

    fn portrait_display2() -> MonitorRect {
        MonitorRect {
            hmonitor: 2,
            device_name: r"\\.\DISPLAY2".to_string(),
            x: -1440,
            y: -572,
            width: 1440,
            height: 2560,
            work_x: -1440,
            work_y: -572,
            work_width: 1440,
            work_height: 2512,
            dpi: 96,
            is_primary: false,
        }
    }

    #[test]
    fn compute_popup_rect_clamps_left_and_right_monitor_edges() {
        let mon = portrait_display2();
        let strip_top = mon.y; // -572
        let strip_bottom = mon.y + 200; // -372
        let popup_size = (320, 180);

        // Normal middle block (CPU at strip-local x = 196)
        let mid = compute_popup_rect(
            RectF::new(196.0, 16.0, 140.0, 168.0),
            popup_size,
            &mon,
            Anchor::Top,
            strip_top,
            strip_bottom,
        );
        assert_eq!(mid.x, mon.x + 196);
        assert_eq!(mid.y, strip_bottom + POPUP_GAP_Y);
        assert_eq!(mid.width, 320);
        assert_eq!(mid.height, 180);

        // Extreme left edge (x = 0) -> clamped to monitor.x + 8
        let left = compute_popup_rect(
            RectF::new(0.0, 16.0, 140.0, 168.0),
            popup_size,
            &mon,
            Anchor::Top,
            strip_top,
            strip_bottom,
        );
        assert_eq!(left.x, mon.x + POPUP_MARGIN_X);
        assert!(left.x >= mon.x + 8);

        // Extreme right block (PROC at strip-local x = 1280) -> clamped to monitor.x + width - popup_w - 8
        let right = compute_popup_rect(
            RectF::new(1280.0, 16.0, 140.0, 168.0),
            popup_size,
            &mon,
            Anchor::Top,
            strip_top,
            strip_bottom,
        );
        assert_eq!(right.x, mon.x + mon.width - popup_size.0 - POPUP_MARGIN_X);
        assert_eq!(right.right(), mon.x + mon.width - POPUP_MARGIN_X);
    }

    #[test]
    fn compute_popup_rect_flips_above_strip_for_bottom_anchor() {
        let mon = portrait_display2();
        let strip_bottom = mon.y + mon.height; // 1988
        let strip_top = strip_bottom - 200; // 1788
        let popup_size = (312, 185);

        let rect = compute_popup_rect(
            RectF::new(196.0, 16.0, 140.0, 168.0),
            popup_size,
            &mon,
            Anchor::Bottom,
            strip_top,
            strip_bottom,
        );

        assert_eq!(rect.y, strip_top - popup_size.1 - POPUP_GAP_Y);
        assert!(rect.bottom() <= strip_top - POPUP_GAP_Y);
        assert!(rect.y >= mon.y + POPUP_GAP_Y);
    }

    #[test]
    fn compute_popup_rect_auto_flips_when_top_anchor_would_overflow_bottom() {
        let mon = portrait_display2();
        let strip_bottom = mon.y + mon.height - 20;
        let strip_top = strip_bottom - 200;
        let popup_size = (300, 180);

        let rect = compute_popup_rect(
            RectF::new(196.0, 16.0, 140.0, 168.0),
            popup_size,
            &mon,
            Anchor::Top,
            strip_top,
            strip_bottom,
        );
        assert_eq!(rect.y, strip_top - popup_size.1 - POPUP_GAP_Y);
    }

    #[test]
    fn hover_debounce_enforces_200ms_show_and_80ms_hide() {
        let mut sm = HoverDebounce::new();
        let t0 = Instant::now();

        assert_eq!(sm.state(), HoverState::Hidden);
        assert_eq!(sm.visible_block(), None);

        // Enter CPU at t0 -> PendingShow, still hidden before 200 ms.
        sm.on_hover(Some(BlockKind::Cpu), t0);
        assert_eq!(sm.tick(t0 + Duration::from_millis(199)), None);
        assert!(matches!(
            sm.state(),
            HoverState::PendingShow {
                block: BlockKind::Cpu,
                ..
            }
        ));

        // Moving slightly within the same block does NOT reset the 200 ms timer.
        sm.on_hover(Some(BlockKind::Cpu), t0 + Duration::from_millis(150));
        assert_eq!(
            sm.tick(t0 + Duration::from_millis(200)),
            Some(BlockKind::Cpu)
        );
        assert_eq!(
            sm.state(),
            HoverState::Visible {
                block: BlockKind::Cpu
            }
        );

        // Gliding directly to MEM while visible switches immediately without flicker.
        let t1 = t0 + Duration::from_millis(250);
        sm.on_hover(Some(BlockKind::Mem), t1);
        assert_eq!(sm.tick(t1), Some(BlockKind::Mem));

        // Leaving strip starts 80 ms hide debounce (stays visible until 80 ms elapsed).
        let t2 = t1 + Duration::from_millis(50);
        sm.on_hover(None, t2);
        assert_eq!(
            sm.tick(t2 + Duration::from_millis(79)),
            Some(BlockKind::Mem)
        );
        assert!(matches!(
            sm.state(),
            HoverState::PendingHide {
                block: BlockKind::Mem,
                ..
            }
        ));

        // Re-entering before 80 ms cancels pending hide and keeps popup open.
        let t3 = t2 + Duration::from_millis(40);
        sm.on_hover(Some(BlockKind::Gpu), t3);
        assert_eq!(
            sm.tick(t3 + Duration::from_millis(60)),
            Some(BlockKind::Gpu)
        );

        // Leaving again for full 80 ms hides cleanly.
        let t4 = t3 + Duration::from_millis(100);
        sm.on_hover(None, t4);
        assert_eq!(sm.tick(t4 + Duration::from_millis(80)), None);
        assert_eq!(sm.state(), HoverState::Hidden);

        // Quick sweep (< 200 ms) never opens popup.
        let t5 = t4 + Duration::from_millis(100);
        sm.on_hover(Some(BlockKind::Net), t5);
        sm.on_hover(None, t5 + Duration::from_millis(120));
        assert_eq!(sm.tick(t5 + Duration::from_millis(300)), None);
        assert_eq!(sm.state(), HoverState::Hidden);
    }

    #[test]
    fn popup_documents_adapt_height_for_16_32_64_cores_and_cover_all_blocks() {
        let mut frame = mock_frame();
        frame.snap.temp = Some(TempMetrics {
            cpu_pkg_c: Some(74.0),
            gpu_c: Some(62.0),
            fan_rpm: Some(2400),
            source: "LHM".to_string(),
        });

        for block in [
            BlockKind::Clock,
            BlockKind::Cpu,
            BlockKind::Mem,
            BlockKind::Gpu,
            BlockKind::Net,
            BlockKind::Disk,
            BlockKind::Temp,
            BlockKind::Proc,
        ] {
            let doc = build_popup_document(block, &frame);
            let (w, h) = doc.logical_size();
            assert!((260.0..=320.0).contains(&w), "block {block:?} width={w}");
            assert!((90.0..=360.0).contains(&h), "block {block:?} height={h}");
        }

        // Verify key reconciliation strings are present for MEM and GPU.
        let mem_doc = build_popup_document(BlockKind::Mem, &frame);
        let mem_labels: Vec<&str> = mem_doc
            .items
            .iter()
            .filter_map(|it| match it {
                PopupItem::KeyValue { label, .. } => Some(label.as_str()),
                PopupItem::Note(n) => Some(n.as_str()),
                _ => None,
            })
            .collect();
        assert!(mem_labels.iter().any(|s| s.contains("系统已用")));
        assert!(mem_labels.iter().any(|s| s.contains("进程私有WS合计")));
        assert!(mem_labels.iter().any(|s| s.contains("进程工作集合计")));
        assert!(mem_labels.iter().any(|s| s.contains("系统已提交")));
        assert!(mem_labels.iter().any(|s| s.contains("共享页只算一次")));

        let gpu_doc = build_popup_document(BlockKind::Gpu, &frame);
        let gpu_text: Vec<&str> = gpu_doc
            .items
            .iter()
            .filter_map(|it| match it {
                PopupItem::SectionHeader { title, .. } => Some(title.as_str()),
                PopupItem::KeyValue { value, .. } => Some(value.as_str()),
                PopupItem::Note(n) => Some(n.as_str()),
                _ => None,
            })
            .collect();
        assert!(gpu_text.iter().any(|s| s.contains("RTX 4080")));
        assert!(gpu_text.iter().any(|s| s.contains("610M")));
        assert!(gpu_text.iter().any(|s| s.contains("SLEEP")));

        // Verify CPU popup height dynamically adjusts with 16 / 32 / 64 core heatmap sizes.
        frame.snap.cpu.core_count = 16;
        let (_, h16) = build_popup_document(BlockKind::Cpu, &frame).logical_size();
        frame.snap.cpu.core_count = 32;
        let (_, h32) = build_popup_document(BlockKind::Cpu, &frame).logical_size();
        frame.snap.cpu.core_count = 64;
        let (_, h64) = build_popup_document(BlockKind::Cpu, &frame).logical_size();

        assert_eq!((h32 - h16).round() as i32, 14);
        assert_eq!((h64 - h32).round() as i32, 28);
    }

    #[test]
    fn popup_window_has_noactivate_toolwindow_topmost_and_never_steals_focus() {
        let mut popup = PopupController::new().expect("PopupController::new should succeed");
        let hwnd = HWND(popup.hwnd() as *mut c_void);
        assert!(!hwnd.is_invalid());

        // SAFETY: Querying styles on the HWND we just created.
        let (style, ex_style, initially_visible) = unsafe {
            (
                GetWindowLongPtrW(hwnd, GWL_STYLE) as u32,
                GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32,
                IsWindowVisible(hwnd).as_bool(),
            )
        };

        assert_ne!(style & WS_POPUP.0, 0, "must be WS_POPUP");
        assert_ne!(
            ex_style & WS_EX_TOOLWINDOW.0,
            0,
            "must have WS_EX_TOOLWINDOW (hidden from taskbar/Alt+Tab)"
        );
        assert_ne!(
            ex_style & WS_EX_NOACTIVATE.0,
            0,
            "must have WS_EX_NOACTIVATE (never steals focus)"
        );
        assert_ne!(ex_style & WS_EX_TOPMOST.0, 0, "must have WS_EX_TOPMOST");
        assert_eq!(
            ex_style & WS_EX_APPWINDOW.0,
            0,
            "must not have WS_EX_APPWINDOW"
        );
        assert!(!initially_visible, "popup must start hidden");

        // Record foreground window before showing popup via SW_SHOWNOACTIVATE.
        // SAFETY: `GetForegroundWindow` has no preconditions.
        let fg_before = unsafe { GetForegroundWindow() };

        let mon = portrait_display2();
        let frame = mock_frame();
        let theme = ThemeTokens::steel();
        let t0 = Instant::now();

        popup.on_hover_change_at(
            Some((BlockKind::Cpu, RectF::new(196.0, 16.0, 140.0, 168.0))),
            &mon,
            mon.y + 200,
            t0,
        );
        // Before 200 ms: still hidden.
        popup.tick_at(&frame, &theme, t0 + Duration::from_millis(100));
        assert!(!popup.is_visible());

        // At 200 ms: renders Direct2D + heatmap and shows via SW_SHOWNOACTIVATE.
        popup.tick_at(&frame, &theme, t0 + Duration::from_millis(200));
        assert!(popup.is_visible());

        // SAFETY: Querying current foreground window after popup becomes visible.
        let fg_after = unsafe { GetForegroundWindow() };
        assert_ne!(fg_after, hwnd, "popup must NEVER become foreground window");
        assert_eq!(
            fg_after, fg_before,
            "showing popup must not steal foreground focus"
        );

        // Immediately hide cleans up visibility.
        popup.hide_immediately();
        assert!(!popup.is_visible());
    }

    #[test]
    fn handle_strip_right_click_rejects_null_hwnd() {
        let state = MenuState::default();
        assert_eq!(handle_strip_right_click(0, 100, 100, &state), None);
        assert_eq!(client_to_screen_point(0, 10, 10), None);
        assert_eq!(handle_strip_client_right_click(0, 10, 10, &state), None);
    }
}
