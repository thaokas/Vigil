//! Spike S2: Rendering Stack Gate Verification (`eframe/egui` + `glow` backend).
//!
//! Creates a 1440x200 opaque borderless status strip on `\\.\DISPLAY2` (or primary fallback),
//! loads monospace digits + system `msyh.ttc` (Microsoft YaHei UI), enforces
//! `pixels_per_point = dpi / 96.0`, renders representative HUD regions from `design/mockup.html`
//! (CLOCK, CPU, MEM with 2-segment commit bar & 12px Chinese sub-readout, GPU, NET, DISK,
//! PROCESSES, 1px slotted dividers, and 4-corner L-shaped ticks), and updates strictly at 1 Hz
//! hard-cut (`request_repaint_after(1s)`, zero tween animations).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Pos2, Rect,
    Stroke, Vec2, ViewportBuilder, ViewportCommand,
};
use eframe::glow::HasContext as _;
use windows::core::{BOOL, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFOEXW,
};
use windows::Win32::UI::HiDpi::{
    GetDpiForMonitor, GetDpiForWindow, SetProcessDpiAwarenessContext,
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, MDT_EFFECTIVE_DPI,
};
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, SWP_NOACTIVATE,
    SWP_NOZORDER, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
};

const WINDOW_TITLE: &str = "VIGIL_SPIKE_S2_EGUI";
const STRIP_WIDTH: f32 = 1440.0;
const STRIP_HEIGHT: f32 = 200.0;

// ---- Design tokens (`docs/PRODUCT_PLAN.md` §6.3 & `design/mockup.html`) ----
const BG_BASE: Color32 = Color32::from_rgb(0x07, 0x08, 0x0A);
const TOP_BORDER: Color32 = Color32::from_rgb(0x1D, 0x22, 0x26);
const CORNER_TICK: Color32 = Color32::from_rgb(0x2A, 0x30, 0x36);
const LINE_HAIR: Color32 = Color32::from_rgb(0x17, 0x19, 0x1C);
const TRACK_BG: Color32 = Color32::from_rgb(0x14, 0x16, 0x1A);

const TEXT_PRIMARY: Color32 = Color32::from_rgb(0xE8, 0xEC, 0xEF);
const TEXT_SECONDARY: Color32 = Color32::from_rgb(0x9A, 0xA3, 0xAA);
const TEXT_LABEL: Color32 = Color32::from_rgb(0x7A, 0x82, 0x88);
const TEXT_PROC_NAME: Color32 = Color32::from_rgb(0xB6, 0xBE, 0xC4);
const TEXT_HOST_BOLD: Color32 = Color32::from_rgb(0x7E, 0x88, 0x90);

const ACCENT_CYAN: Color32 = Color32::from_rgb(0x22, 0xD3, 0xEE);
const ACCENT_WARN: Color32 = Color32::from_rgb(0xF5, 0xA5, 0x24);
const ACCENT_DANGER: Color32 = Color32::from_rgb(0xFF, 0x5A, 0x3C);

#[derive(Debug, Clone)]
struct CliConfig {
    display_name: String,
    pos_override: Option<(i32, i32)>,
    duration_secs: Option<u64>,
    cjk_face_index: u32,
    dump_bmp: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct MonitorTarget {
    device_name: String,
    rect: RECT,
    dpi: u32,
}

fn parse_cli() -> CliConfig {
    let mut args = pico_args::Arguments::from_env();
    let display_name = args
        .opt_value_from_str("--display")
        .ok()
        .flatten()
        .unwrap_or_else(|| r"\\.\DISPLAY2".to_string());
    let pos_override = args
        .opt_value_from_str::<_, String>("--pos")
        .ok()
        .flatten()
        .and_then(|s| {
            let (x, y) = s.split_once(',')?;
            Some((x.trim().parse().ok()?, y.trim().parse().ok()?))
        });
    let duration_secs = args.opt_value_from_str("--duration").ok().flatten();
    let cjk_face_index = args
        .opt_value_from_str("--cjk-face")
        .ok()
        .flatten()
        .unwrap_or(1);
    let dump_bmp = args
        .opt_value_from_str::<_, String>("--dump-bmp")
        .ok()
        .flatten()
        .map(PathBuf::from);

    CliConfig {
        display_name,
        pos_override,
        duration_secs,
        cjk_face_index,
        dump_bmp,
    }
}

fn to_wide_null(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

unsafe extern "system" fn enum_monitor_cb(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _lprect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let monitors = unsafe { &mut *(lparam.0 as *mut Vec<MonitorTarget>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(hmonitor, &mut info.monitorInfo) }.as_bool() {
        let len = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        let device_name = String::from_utf16_lossy(&info.szDevice[..len]);
        let mut dpi_x: u32 = 96;
        let mut dpi_y: u32 = 96;
        let _ = unsafe { GetDpiForMonitor(hmonitor, MDT_EFFECTIVE_DPI, &mut dpi_x, &mut dpi_y) };
        monitors.push(MonitorTarget {
            device_name,
            rect: info.monitorInfo.rcMonitor,
            dpi: dpi_x,
        });
    }
    BOOL(1)
}

fn find_target_monitor(requested: &str) -> MonitorTarget {
    let mut monitors: Vec<MonitorTarget> = Vec::new();
    let lparam = LPARAM(&mut monitors as *mut Vec<MonitorTarget> as isize);
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(enum_monitor_cb), lparam);
    }

    for m in &monitors {
        eprintln!(
            "[monitor] {} rect=({}, {})..({}, {}) dpi={}",
            m.device_name, m.rect.left, m.rect.top, m.rect.right, m.rect.bottom, m.dpi
        );
    }

    monitors
        .iter()
        .find(|m| {
            m.device_name.eq_ignore_ascii_case(requested)
                || m.device_name
                    .trim_start_matches(r"\\.\")
                    .eq_ignore_ascii_case(requested.trim_start_matches(r"\\.\"))
        })
        .cloned()
        .or_else(|| monitors.into_iter().next())
        .unwrap_or(MonitorTarget {
            device_name: "FALLBACK".to_string(),
            rect: RECT {
                left: 0,
                top: 0,
                right: 1440,
                bottom: 200,
            },
            dpi: 96,
        })
}

fn load_first_file(candidates: &[&str]) -> Option<(String, Vec<u8>)> {
    for &path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            return Some((path.to_string(), bytes));
        }
    }
    None
}

fn install_fonts(ctx: &egui::Context, cjk_face_index: u32) {
    let mut fonts = FontDefinitions::default();

    // 1) Monospace digits: embedded/local JetBrains Mono subset if present, else Cascadia Mono / Consolas.
    let mono_candidates = [
        "assets/fonts/JetBrainsMono-Subset.ttf",
        r"C:\Windows\Fonts\CascadiaMono.ttf",
        r"C:\Windows\Fonts\consolab.ttf",
        r"C:\Windows\Fonts\consola.ttf",
    ];
    if let Some((path, bytes)) = load_first_file(&mono_candidates) {
        eprintln!("[font] mono loaded: {} ({} bytes)", path, bytes.len());
        fonts
            .font_data
            .insert("vigil_mono".into(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "vigil_mono".into());
    } else {
        eprintln!("[font] WARN: no system monospace font found, using egui default Hack");
    }

    // 2) CJK UI font: system Microsoft YaHei UI (`msyh.ttc`, face index 1) or fallback.
    let cjk_candidates = [
        r"C:\Windows\Fonts\msyh.ttc",
        r"C:\Windows\Fonts\msyhl.ttc",
        r"C:\Windows\Fonts\simhei.ttf",
    ];
    if let Some((path, bytes)) = load_first_file(&cjk_candidates) {
        let idx = if path.to_ascii_lowercase().ends_with(".ttc") {
            cjk_face_index
        } else {
            0
        };
        eprintln!(
            "[font] cjk loaded: {} ({} bytes, face_index={})",
            path,
            bytes.len(),
            idx
        );
        let font_data = FontData::from_blob(Arc::new(bytes), idx);
        fonts
            .font_data
            .insert("vigil_cjk".into(), Arc::new(font_data));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "vigil_cjk".into());
        // Also append as fallback for Monospace so mixed CJK/ASCII never renders missing glyphs.
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .push("vigil_cjk".into());
    } else {
        eprintln!("[font] WARN: no system CJK font found!");
    }

    ctx.set_fonts(fonts);
}

#[derive(Clone)]
struct Ring60 {
    buf: [f32; 60],
    head: usize,
}

impl Ring60 {
    fn from_slice(src: &[f32; 60]) -> Self {
        Self { buf: *src, head: 0 }
    }

    fn push(&mut self, v: f32) {
        self.buf[self.head] = v;
        self.head = (self.head + 1) % 60;
    }

    fn get(&self, idx: usize) -> f32 {
        self.buf[(self.head + idx) % 60]
    }
}

struct MockMetrics {
    tick: u64,
    cpu_pct: f32,
    cpu_ghz: f32,
    cpu_util: u32,
    mem_pct: f32,
    mem_used_gb: f32,
    mem_commit_gb: f32,
    mem_commit_ratio: f32,
    mem_priv_commit_ratio: f32,
    gpu_pct: u32,
    gpu_vram_gb: f32,
    gpu_temp_c: u32,
    net_down_mbs: f32,
    net_up_mbs: f32,
    net_bar_pct: f32,
    disk_pct: u32,
    disk_mbs: f32,
    disk_q: f32,
    cpu_hist: Ring60,
    mem_hist: Ring60,
    gpu_hist: Ring60,
    net_hist: Ring60,
    disk_hist: Ring60,
}

impl MockMetrics {
    fn initial() -> Self {
        let cpu_seed: [f32; 60] = [
            18.0, 22.0, 20.0, 26.0, 31.0, 28.0, 35.0, 33.0, 30.0, 38.0, 42.0, 40.0, 36.0, 39.0,
            44.0, 41.0, 38.0, 43.0, 47.0, 44.0, 40.0, 42.0, 45.0, 43.0, 39.0, 41.0, 44.0, 42.0,
            38.0, 40.0, 43.0, 41.0, 42.0, 40.0, 43.0, 42.0, 44.0, 41.0, 43.0, 42.0, 45.0, 42.0,
            44.0, 43.0, 42.0, 45.0, 43.0, 42.0, 44.0, 43.0, 42.0, 44.0, 43.0, 42.0, 44.0, 43.0,
            42.0, 44.0, 43.0, 42.7,
        ];
        let mem_seed: [f32; 60] = [
            52.0, 52.0, 53.0, 53.0, 54.0, 54.0, 55.0, 55.0, 55.0, 56.0, 56.0, 57.0, 57.0, 57.0,
            58.0, 58.0, 58.0, 57.0, 57.0, 58.0, 58.0, 58.0, 59.0, 59.0, 59.0, 58.0, 58.0, 58.0,
            58.0, 59.0, 59.0, 58.0, 58.0, 57.0, 57.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0,
            58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0, 58.0,
            58.0, 58.0, 58.0, 58.0,
        ];
        let gpu_seed: [f32; 60] = [
            12.0, 10.0, 8.0, 6.0, 5.0, 4.0, 6.0, 9.0, 14.0, 22.0, 35.0, 48.0, 55.0, 61.0, 66.0,
            70.0, 74.0, 78.0, 82.0, 85.0, 88.0, 90.0, 92.0, 94.0, 95.0, 96.0, 97.0, 97.0, 96.0,
            95.0, 96.0, 97.0, 98.0, 97.0, 96.0, 95.0, 96.0, 97.0, 97.0, 98.0, 97.0, 96.0, 97.0,
            98.0, 97.0, 96.0, 97.0, 97.0, 98.0, 97.0, 96.0, 97.0, 98.0, 97.0, 96.0, 97.0, 97.0,
            98.0, 97.0, 97.0,
        ];
        let net_seed: [f32; 60] = [
            2.0, 3.0, 4.0, 3.0, 2.0, 2.0, 3.0, 5.0, 8.0, 12.0, 18.0, 22.0, 26.0, 24.0, 20.0, 18.0,
            22.0, 28.0, 34.0, 38.0, 32.0, 26.0, 22.0, 18.0, 14.0, 12.0, 10.0, 8.0, 6.0, 5.0, 4.0,
            3.0, 3.0, 4.0, 5.0, 7.0, 9.0, 12.0, 16.0, 20.0, 18.0, 15.0, 12.0, 10.0, 8.0, 7.0, 6.0,
            5.0, 4.0, 3.0, 4.0, 5.0, 7.0, 9.0, 11.0, 12.0, 13.0, 12.0, 12.0, 12.4,
        ];
        let disk_seed: [f32; 60] = [
            4.0, 8.0, 6.0, 3.0, 2.0, 5.0, 12.0, 18.0, 22.0, 16.0, 10.0, 7.0, 5.0, 4.0, 6.0, 9.0,
            14.0, 20.0, 26.0, 30.0, 24.0, 18.0, 14.0, 10.0, 8.0, 6.0, 5.0, 7.0, 11.0, 15.0, 19.0,
            23.0, 20.0, 16.0, 12.0, 9.0, 7.0, 6.0, 8.0, 12.0, 16.0, 20.0, 24.0, 28.0, 26.0, 22.0,
            18.0, 14.0, 10.0, 8.0, 9.0, 12.0, 16.0, 20.0, 24.0, 28.0, 30.0, 32.0, 33.0, 34.0,
        ];

        Self {
            tick: 0,
            cpu_pct: 42.7,
            cpu_ghz: 3.9,
            cpu_util: 61,
            mem_pct: 58.0,
            mem_used_gb: 18.5,
            mem_commit_gb: 29.1,
            mem_commit_ratio: 0.754,
            mem_priv_commit_ratio: 0.549,
            gpu_pct: 97,
            gpu_vram_gb: 8.4,
            gpu_temp_c: 62,
            net_down_mbs: 12.4,
            net_up_mbs: 1.2,
            net_bar_pct: 0.33,
            disk_pct: 34,
            disk_mbs: 128.5,
            disk_q: 0.4,
            cpu_hist: Ring60::from_slice(&cpu_seed),
            mem_hist: Ring60::from_slice(&mem_seed),
            gpu_hist: Ring60::from_slice(&gpu_seed),
            net_hist: Ring60::from_slice(&net_seed),
            disk_hist: Ring60::from_slice(&disk_seed),
        }
    }

    /// Deterministic 1 Hz hard-cut step (zero interpolation).
    fn step(&mut self) {
        self.tick += 1;
        let phase = (self.tick % 12) as i32 - 6;
        self.cpu_pct = (42.7 + phase as f32 * 1.3).clamp(12.0, 88.0);
        self.cpu_ghz = (3.9 + (phase as f32 * 0.08)).clamp(2.5, 5.2);
        self.cpu_util = ((self.cpu_pct * 1.43) as u32).clamp(15, 130);

        self.mem_pct = (58.0 + (self.tick % 5) as f32 * 0.2).clamp(50.0, 75.0);
        self.mem_used_gb = 32.0 * (self.mem_pct / 100.0);
        self.mem_commit_gb = 29.1 + ((self.tick % 4) as f32 * 0.1);
        self.mem_commit_ratio = (self.mem_commit_gb / 38.6).clamp(0.0, 1.0);
        self.mem_priv_commit_ratio = ((self.mem_commit_gb - 7.9) / 38.6).clamp(0.0, 1.0);

        self.gpu_pct = (95 + (self.tick % 4) as u32).min(99);
        self.gpu_vram_gb = 8.4 + ((self.tick % 3) as f32 * 0.1);
        self.gpu_temp_c = 62 + (self.tick % 3) as u32;

        self.net_down_mbs = (12.4 + phase as f32 * 1.1).clamp(1.2, 36.0);
        self.net_up_mbs = (1.2 + (self.tick % 5) as f32 * 0.2).clamp(0.2, 8.0);
        self.net_bar_pct = (self.net_down_mbs / 37.5).clamp(0.03, 1.0);

        self.disk_pct = (34i32 + phase * 2).clamp(4, 85) as u32;
        self.disk_mbs = (128.5 + phase as f32 * 11.5).clamp(10.0, 420.0);
        self.disk_q = (0.4 + (self.tick % 4) as f32 * 0.2).clamp(0.0, 4.0);

        self.cpu_hist.push(self.cpu_pct);
        self.mem_hist.push(self.mem_pct);
        self.gpu_hist.push(self.gpu_pct as f32);
        self.net_hist.push(self.net_down_mbs);
        self.disk_hist.push(self.disk_pct as f32);
    }
}

struct SpikeRenderApp {
    cli: CliConfig,
    target_monitor: MonitorTarget,
    launch_instant: Instant,
    first_frame_logged: bool,
    hwnd_configured: bool,
    last_tick: Instant,
    frame_count: u64,
    bmp_dumped: bool,
    metrics: MockMetrics,
}

impl SpikeRenderApp {
    fn new(
        cc: &eframe::CreationContext<'_>,
        cli: CliConfig,
        target_monitor: MonitorTarget,
        launch_instant: Instant,
    ) -> Self {
        install_fonts(&cc.egui_ctx, cli.cjk_face_index);
        cc.egui_ctx
            .set_pixels_per_point(target_monitor.dpi as f32 / 96.0);

        if let Some(gl) = &cc.gl {
            unsafe {
                let vendor = gl.get_parameter_string(eframe::glow::VENDOR);
                let renderer = gl.get_parameter_string(eframe::glow::RENDERER);
                let version = gl.get_parameter_string(eframe::glow::VERSION);
                eprintln!("[gl] VENDOR   = {}", vendor);
                eprintln!("[gl] RENDERER = {}", renderer);
                eprintln!("[gl] VERSION  = {}", version);
            }
        } else {
            eprintln!("[gl] WARN: glow context unavailable");
        }

        Self {
            cli,
            target_monitor,
            launch_instant,
            first_frame_logged: false,
            hwnd_configured: false,
            last_tick: Instant::now(),
            frame_count: 0,
            bmp_dumped: false,
            metrics: MockMetrics::initial(),
        }
    }

    fn ensure_win32_position_and_dpi(&mut self, ctx: &egui::Context) {
        if self.hwnd_configured {
            return;
        }
        let title_w = to_wide_null(WINDOW_TITLE);
        let hwnd = unsafe { FindWindowW(None, PCWSTR::from_raw(title_w.as_ptr())) };
        if let Ok(hwnd) = hwnd {
            if hwnd != HWND::default() {
                let (x, y) = self
                    .cli
                    .pos_override
                    .unwrap_or((self.target_monitor.rect.left, self.target_monitor.rect.top));
                unsafe {
                    let cur_ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                    let new_ex = cur_ex | WS_EX_NOACTIVATE.0 as isize | WS_EX_TOOLWINDOW.0 as isize;
                    SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
                    let _ = SetWindowPos(
                        hwnd,
                        None,
                        x,
                        y,
                        STRIP_WIDTH as i32,
                        STRIP_HEIGHT as i32,
                        SWP_NOZORDER | SWP_NOACTIVATE,
                    );
                }
                let win_dpi = unsafe { GetDpiForWindow(hwnd) };
                let effective_dpi = if win_dpi >= 96 {
                    win_dpi
                } else {
                    self.target_monitor.dpi
                };
                let ppp = effective_dpi as f32 / 96.0;
                ctx.set_pixels_per_point(ppp);
                eprintln!(
                    "[win32] hwnd={:?} pos=({}, {}) size=1440x200 win_dpi={} native_ppp={:?} enforced_ppp={}",
                    hwnd.0,
                    x,
                    y,
                    win_dpi,
                    ctx.native_pixels_per_point(),
                    ctx.pixels_per_point()
                );
                self.hwnd_configured = true;
            }
        }
    }

    fn schedule_bmp_dump(&mut self, painter: &egui::Painter, rect: Rect) {
        if self.bmp_dumped || self.frame_count < 2 {
            return;
        }
        let Some(path) = self.cli.dump_bmp.clone() else {
            return;
        };
        self.bmp_dumped = true;
        let callback = eframe::egui_glow::CallbackFn::new(move |_info, gl_painter| {
            let gl = gl_painter.gl();
            let w = STRIP_WIDTH as usize;
            let h = STRIP_HEIGHT as usize;
            let mut rgba = vec![0u8; w * h * 4];
            unsafe {
                gl.finish();
                gl.read_pixels(
                    0,
                    0,
                    w as i32,
                    h as i32,
                    eframe::glow::RGBA,
                    eframe::glow::UNSIGNED_BYTE,
                    eframe::glow::PixelPackData::Slice(Some(&mut rgba)),
                );
            }
            if let Err(err) = write_bmp_24(&path, w, h, &rgba) {
                eprintln!("[bmp] failed to write {}: {}", path.display(), err);
            } else {
                eprintln!(
                    "[bmp] dumped exact {}x{} rendered GL framebuffer to {}",
                    w,
                    h,
                    path.display()
                );
            }
        });
        painter.add(egui::PaintCallback {
            rect,
            callback: Arc::new(callback),
        });
    }
}

/// Write bottom-up RGBA pixel buffer (from `glReadPixels`) as an uncompressed 24-bit BMP.
fn write_bmp_24(
    path: &PathBuf,
    width: usize,
    height: usize,
    rgba_bottom_up: &[u8],
) -> std::io::Result<()> {
    let row_stride = (width * 3 + 3) & !3;
    let pixel_bytes = row_stride * height;
    let file_size = 54 + pixel_bytes;

    let mut out = Vec::with_capacity(file_size);
    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(height as i32).to_le_bytes()); // positive = bottom-up (matches glReadPixels)
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&3780i32.to_le_bytes());
    out.extend_from_slice(&3780i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let pad = row_stride - width * 3;
    for y in 0..height {
        let row_start = y * width * 4;
        for x in 0..width {
            let p = row_start + x * 4;
            out.push(rgba_bottom_up[p + 2]); // B
            out.push(rgba_bottom_up[p + 1]); // G
            out.push(rgba_bottom_up[p]); // R
        }
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    std::fs::write(path, out)
}

#[inline]
fn snap(v: f32) -> f32 {
    v.floor() + 0.5
}

fn draw_corner_ticks(painter: &egui::Painter, rect: Rect) {
    let stroke = Stroke::new(1.0, CORNER_TICK);
    let inset = 6.0;
    let len = 12.0;

    // Top-left
    let tl_x = snap(rect.left() + inset);
    let tl_y = snap(rect.top() + inset);
    painter.line_segment([Pos2::new(tl_x, tl_y), Pos2::new(tl_x + len, tl_y)], stroke);
    painter.line_segment([Pos2::new(tl_x, tl_y), Pos2::new(tl_x, tl_y + len)], stroke);

    // Top-right
    let tr_x = snap(rect.right() - inset - 1.0);
    let tr_y = tl_y;
    painter.line_segment([Pos2::new(tr_x - len, tr_y), Pos2::new(tr_x, tr_y)], stroke);
    painter.line_segment([Pos2::new(tr_x, tr_y), Pos2::new(tr_x, tr_y + len)], stroke);

    // Bottom-left
    let bl_x = tl_x;
    let bl_y = snap(rect.bottom() - inset - 1.0);
    painter.line_segment([Pos2::new(bl_x, bl_y), Pos2::new(bl_x + len, bl_y)], stroke);
    painter.line_segment([Pos2::new(bl_x, bl_y - len), Pos2::new(bl_x, bl_y)], stroke);

    // Bottom-right
    let br_x = tr_x;
    let br_y = bl_y;
    painter.line_segment([Pos2::new(br_x - len, br_y), Pos2::new(br_x, br_y)], stroke);
    painter.line_segment([Pos2::new(br_x, br_y - len), Pos2::new(br_x, br_y)], stroke);
}

fn draw_slotted_divider(painter: &egui::Painter, x: f32, strip_rect: Rect) {
    let sx = snap(x);
    painter.line_segment(
        [
            Pos2::new(sx, strip_rect.top() + 24.0),
            Pos2::new(sx, strip_rect.bottom() - 24.0),
        ],
        Stroke::new(1.0, LINE_HAIR),
    );
}

fn draw_sparkline(
    painter: &egui::Painter,
    rect: Rect,
    hist: &Ring60,
    min_v: f32,
    max_v: f32,
    color: Color32,
    line_alpha: u8,
) {
    let pad = 3.0;
    let span = (max_v - min_v).max(1.0);
    let h = (rect.height() - pad * 2.0).max(1.0);
    let w = rect.width().max(1.0);

    let mut pts = Vec::with_capacity(60);
    for i in 0..60 {
        let v = hist.get(i).clamp(min_v, max_v);
        let x = rect.left() + (i as f32 / 59.0) * w;
        let y = rect.bottom() - pad - ((v - min_v) / span) * h;
        pts.push(Pos2::new(x, y));
    }

    let stroke_color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), line_alpha);
    painter.line(pts.clone(), Stroke::new(1.0, stroke_color));
    if let Some(&last) = pts.last() {
        painter.rect_filled(
            Rect::from_center_size(last, Vec2::splat(3.0)),
            CornerRadius::ZERO,
            color,
        );
    }
}

fn draw_single_bar(painter: &egui::Painter, rect: Rect, ratio: f32, color: Color32, danger: bool) {
    painter.rect_filled(rect, CornerRadius::ZERO, TRACK_BG);
    let fill_w = (rect.width() * ratio.clamp(0.0, 1.0)).round();
    if fill_w > 0.0 {
        let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
        painter.rect_filled(fill_rect, CornerRadius::ZERO, color);
    }
    if danger {
        // Colorblind-safe redundant 3px left accent edge in danger state.
        let edge = Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height()));
        painter.rect_filled(edge, CornerRadius::ZERO, TEXT_PRIMARY);
    }
}

fn draw_two_segment_bar(
    painter: &egui::Painter,
    rect: Rect,
    total_commit_ratio: f32,
    private_commit_ratio: f32,
    color: Color32,
) {
    painter.rect_filled(rect, CornerRadius::ZERO, TRACK_BG);
    let shared_w = (rect.width() * total_commit_ratio.clamp(0.0, 1.0)).round();
    if shared_w > 0.0 {
        let shared_color = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), 97); // ~38%
        painter.rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(shared_w, rect.height())),
            CornerRadius::ZERO,
            shared_color,
        );
    }
    let priv_w = (rect.width() * private_commit_ratio.clamp(0.0, 1.0)).round();
    if priv_w > 0.0 {
        painter.rect_filled(
            Rect::from_min_size(rect.min, Vec2::new(priv_w, rect.height())),
            CornerRadius::ZERO,
            color,
        );
    }
}

fn draw_clock_cell(painter: &egui::Painter, cell: Rect, tick: u64) {
    let x = cell.left();
    let y = cell.top();
    painter.text(
        Pos2::new(x, y),
        Align2::LEFT_TOP,
        "LOCAL",
        FontId::proportional(12.0),
        TEXT_LABEL,
    );

    let minute = 32 + ((tick / 60) % 28);
    let hh = "14";
    let mm = format!("{:02}", minute);
    let time_y = y + 20.0;
    let time_font = FontId::monospace(44.0);
    let r_hh = painter.text(
        Pos2::new(x, time_y),
        Align2::LEFT_TOP,
        hh,
        time_font.clone(),
        TEXT_PRIMARY,
    );
    let colon_color = Color32::from_rgba_unmultiplied(
        ACCENT_CYAN.r(),
        ACCENT_CYAN.g(),
        ACCENT_CYAN.b(),
        if tick.is_multiple_of(2) { 220 } else { 150 },
    );
    let r_colon = painter.text(
        Pos2::new(r_hh.right(), time_y),
        Align2::LEFT_TOP,
        ":",
        time_font.clone(),
        colon_color,
    );
    painter.text(
        Pos2::new(r_colon.right(), time_y),
        Align2::LEFT_TOP,
        mm,
        time_font,
        TEXT_PRIMARY,
    );

    // Date line: 12px Chinese ("周三") to allow direct 100% DPI clarity inspection per T03 §3.2
    painter.text(
        Pos2::new(x, y + 76.0),
        Align2::LEFT_TOP,
        "2026-12-03 周三",
        FontId::proportional(12.0),
        TEXT_SECONDARY,
    );
    // Additional 11px Chinese reference line matching mockup CLOCK spec
    painter.text(
        Pos2::new(x, y + 96.0),
        Align2::LEFT_TOP,
        "11px参考: 周三 · 提交",
        FontId::proportional(11.0),
        TEXT_LABEL,
    );

    // Host / Uptime footer
    let r_host = painter.text(
        Pos2::new(x, cell.bottom() - 14.0),
        Align2::LEFT_TOP,
        "THALATTA",
        FontId::monospace(10.0),
        TEXT_HOST_BOLD,
    );
    painter.text(
        Pos2::new(r_host.right() + 4.0, cell.bottom() - 14.0),
        Align2::LEFT_TOP,
        "· UP 3d 04h",
        FontId::monospace(10.0),
        TEXT_LABEL,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_metric_cell(
    painter: &egui::Painter,
    cell: Rect,
    label: &str,
    label_right: Option<&str>,
    value_str: &str,
    unit_suffix: Option<&str>,
    value_color: Color32,
    bar_color: Color32,
    bar_ratio: f32,
    two_seg_priv_ratio: Option<f32>,
    danger: bool,
    hist: &Ring60,
    min_v: f32,
    max_v: f32,
    sub_text: &str,
) {
    let x = cell.left();
    let y = cell.top();

    // L1: 12px label
    painter.text(
        Pos2::new(x, y),
        Align2::LEFT_TOP,
        label,
        FontId::proportional(12.0),
        TEXT_LABEL,
    );
    if let Some(right) = label_right {
        painter.text(
            Pos2::new(cell.right(), y + 1.0),
            Align2::RIGHT_TOP,
            right,
            FontId::monospace(11.0),
            TEXT_SECONDARY,
        );
    }

    // L2: 40px monospace primary figure + optional 14px unit
    let val_rect = painter.text(
        Pos2::new(x, y + 18.0),
        Align2::LEFT_TOP,
        value_str,
        FontId::monospace(40.0),
        value_color,
    );
    if let Some(unit) = unit_suffix {
        painter.text(
            Pos2::new(val_rect.right() + 2.0, val_rect.bottom() - 16.0),
            Align2::LEFT_TOP,
            unit,
            FontId::monospace(14.0),
            TEXT_SECONDARY,
        );
    }

    // L3: 4px hard-edge bar
    let bar_rect = Rect::from_min_size(Pos2::new(x, y + 76.0), Vec2::new(cell.width(), 4.0));
    if let Some(priv_ratio) = two_seg_priv_ratio {
        draw_two_segment_bar(painter, bar_rect, bar_ratio, priv_ratio, bar_color);
    } else {
        draw_single_bar(painter, bar_rect, bar_ratio, bar_color, danger);
    }

    // L4: 60-point 1px sparkline
    let spark_rect = Rect::from_min_size(Pos2::new(x, y + 86.0), Vec2::new(cell.width(), 38.0));
    draw_sparkline(
        painter,
        spark_rect,
        hist,
        min_v,
        max_v,
        bar_color,
        if danger { 230 } else { 158 },
    );

    // L5: 12px sub-readout
    painter.text(
        Pos2::new(x, cell.bottom() - 16.0),
        Align2::LEFT_TOP,
        sub_text,
        FontId::proportional(12.0),
        TEXT_SECONDARY,
    );
}

fn draw_proc_cell(painter: &egui::Painter, cell: Rect, m: &MockMetrics) {
    let x = cell.left();
    let y = cell.top();

    let r_lbl = painter.text(
        Pos2::new(x, y),
        Align2::LEFT_TOP,
        "PROCESSES",
        FontId::proportional(12.0),
        TEXT_LABEL,
    );
    painter.text(
        Pos2::new(r_lbl.right() + 8.0, y),
        Align2::LEFT_TOP,
        "按名聚合 · 私有工作集",
        FontId::proportional(12.0),
        TEXT_LABEL,
    );

    let cpu_col_r = cell.right();
    let mem_col_r = cell.right() - 52.0;

    // Header
    let hdr_y = y + 20.0;
    painter.text(
        Pos2::new(x, hdr_y),
        Align2::LEFT_TOP,
        "NAME",
        FontId::proportional(10.0),
        TEXT_LABEL,
    );
    painter.text(
        Pos2::new(mem_col_r, hdr_y),
        Align2::RIGHT_TOP,
        "MEM",
        FontId::proportional(10.0),
        TEXT_LABEL,
    );
    painter.text(
        Pos2::new(cpu_col_r, hdr_y),
        Align2::RIGHT_TOP,
        "CPU",
        FontId::proportional(10.0),
        TEXT_LABEL,
    );

    let rows = [
        ("Code", Some("(12)"), "3.2GB", "12%", true),
        ("chrome", Some("(18)"), "1.8GB", "6%", false),
        ("python", Some("(2)"), "980MB", "24%", false),
        ("msedgewebview2", Some("(9)"), "412MB", "1%", false),
        ("explorer", None, "220MB", "0%", false),
    ];

    let mut row_y = hdr_y + 18.0;
    for (name, cnt, mem, cpu, hot) in rows {
        let nm_color = if hot { TEXT_PRIMARY } else { TEXT_PROC_NAME };
        let mem_color = if hot { ACCENT_WARN } else { TEXT_SECONDARY };
        let r_nm = painter.text(
            Pos2::new(x, row_y),
            Align2::LEFT_TOP,
            name,
            FontId::proportional(12.0),
            nm_color,
        );
        if let Some(c) = cnt {
            painter.text(
                Pos2::new(r_nm.right() + 4.0, row_y + 1.0),
                Align2::LEFT_TOP,
                c,
                FontId::monospace(10.0),
                TEXT_LABEL,
            );
        }
        painter.text(
            Pos2::new(mem_col_r, row_y),
            Align2::RIGHT_TOP,
            mem,
            FontId::monospace(12.0),
            mem_color,
        );
        painter.text(
            Pos2::new(cpu_col_r, row_y),
            Align2::RIGHT_TOP,
            cpu,
            FontId::monospace(12.0),
            TEXT_LABEL,
        );
        row_y += 22.0;
    }

    let footer = format!(
        "私有工作集 9.6GB · 已用 {:.1}GB · 提交 {:.1}GB",
        m.mem_used_gb, m.mem_commit_gb
    );
    painter.text(
        Pos2::new(x, cell.bottom() - 16.0),
        Align2::LEFT_TOP,
        footer,
        FontId::proportional(12.0),
        TEXT_SECONDARY,
    );
}

impl eframe::App for SpikeRenderApp {
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        BG_BASE.to_normalized_gamma_f32()
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.ensure_win32_position_and_dpi(&ctx);

        // Allow Esc to close cleanly in interactive mode (when --duration is not set)
        if self.cli.duration_secs.is_none() && ctx.input(|i| i.key_pressed(egui::Key::Escape)) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
            return;
        }

        // Optional timed auto-exit for automated benchmarks
        if let Some(dur) = self.cli.duration_secs {
            if self.launch_instant.elapsed() >= Duration::from_secs(dur) {
                eprintln!(
                    "[exit] duration {}s reached; total_frames={} ticks={}",
                    dur, self.frame_count, self.metrics.tick
                );
                ctx.send_viewport_cmd(ViewportCommand::Close);
                return;
            }
        }

        // Strict 1 Hz hard-cut tick (no tween interpolation)
        let now = Instant::now();
        if now.duration_since(self.last_tick) >= Duration::from_secs(1) {
            self.last_tick = now;
            self.metrics.step();
        }
        let next_wait = Duration::from_secs(1).saturating_sub(now.duration_since(self.last_tick));
        ctx.request_repaint_after(next_wait.max(Duration::from_millis(50)));

        let panel_frame = egui::Frame::NONE.fill(BG_BASE);
        egui::CentralPanel::default()
            .frame(panel_frame)
            .show(ui, |ui| {
                let strip_rect = ui.max_rect();
                let painter = ui.painter_at(strip_rect);

                // Background + 1px top border + 4-corner L-shaped ticks
                painter.rect_filled(strip_rect, CornerRadius::ZERO, BG_BASE);
                let top_y = snap(strip_rect.top());
                painter.line_segment(
                    [
                        Pos2::new(strip_rect.left(), top_y),
                        Pos2::new(strip_rect.right(), top_y),
                    ],
                    Stroke::new(1.0, TOP_BORDER),
                );
                draw_corner_ticks(&painter, strip_rect);

                // 7-block layout matching `design/mockup.html` Plan A:
                // 24 pad + 160 + 5*(12+140) + (12+460) + 24 pad = 1440 exact
                let inner_top = strip_rect.top() + 16.0;
                let inner_h = (strip_rect.height() - 32.0).max(100.0);
                let mut cursor_x = strip_rect.left() + 24.0;

                // 1) CLOCK (160px)
                let clock_rect =
                    Rect::from_min_size(Pos2::new(cursor_x, inner_top), Vec2::new(160.0, inner_h));
                draw_clock_cell(&painter, clock_rect, self.metrics.tick);
                cursor_x += 160.0;

                // 2) CPU (140px)
                draw_slotted_divider(&painter, cursor_x + 6.0, strip_rect);
                cursor_x += 12.0;
                let cpu_rect =
                    Rect::from_min_size(Pos2::new(cursor_x, inner_top), Vec2::new(140.0, inner_h));
                let cpu_val = format!("{:.1}", self.metrics.cpu_pct);
                let cpu_sub = format!(
                    "{:.1}GHz · U {}%",
                    self.metrics.cpu_ghz, self.metrics.cpu_util
                );
                let (cpu_vc, cpu_bc, cpu_danger) = if self.metrics.cpu_pct > 90.0 {
                    (ACCENT_DANGER, ACCENT_DANGER, true)
                } else if self.metrics.cpu_pct > 70.0 {
                    (ACCENT_WARN, ACCENT_WARN, false)
                } else {
                    (TEXT_PRIMARY, ACCENT_CYAN, false)
                };
                draw_metric_cell(
                    &painter,
                    cpu_rect,
                    "CPU",
                    None,
                    &cpu_val,
                    Some("%"),
                    cpu_vc,
                    cpu_bc,
                    self.metrics.cpu_pct / 100.0,
                    None,
                    cpu_danger,
                    &self.metrics.cpu_hist,
                    0.0,
                    100.0,
                    &cpu_sub,
                );
                cursor_x += 140.0;

                // 3) MEM (140px) — 2-segment commit bar + 12px Chinese sub-readout (`私有工作集 · 提交 29.1GB`)
                draw_slotted_divider(&painter, cursor_x + 6.0, strip_rect);
                cursor_x += 12.0;
                let mem_rect =
                    Rect::from_min_size(Pos2::new(cursor_x, inner_top), Vec2::new(140.0, inner_h));
                let mem_val = format!("{:.1}", self.metrics.mem_pct);
                let mem_sub = format!("私有工作集 · 提交 {:.1}GB", self.metrics.mem_commit_gb);
                draw_metric_cell(
                    &painter,
                    mem_rect,
                    "MEM",
                    None,
                    &mem_val,
                    Some("%"),
                    TEXT_PRIMARY,
                    ACCENT_CYAN,
                    self.metrics.mem_commit_ratio,
                    Some(self.metrics.mem_priv_commit_ratio),
                    false,
                    &self.metrics.mem_hist,
                    0.0,
                    100.0,
                    &mem_sub,
                );
                cursor_x += 140.0;

                // 4) GPU 3D (140px)
                draw_slotted_divider(&painter, cursor_x + 6.0, strip_rect);
                cursor_x += 12.0;
                let gpu_rect =
                    Rect::from_min_size(Pos2::new(cursor_x, inner_top), Vec2::new(140.0, inner_h));
                let gpu_val = format!("{}", self.metrics.gpu_pct);
                let gpu_sub = format!(
                    "{:.1}/16GB · {}°C",
                    self.metrics.gpu_vram_gb, self.metrics.gpu_temp_c
                );
                draw_metric_cell(
                    &painter,
                    gpu_rect,
                    "GPU 3D",
                    None,
                    &gpu_val,
                    Some("%"),
                    ACCENT_DANGER,
                    ACCENT_DANGER,
                    self.metrics.gpu_pct as f32 / 100.0,
                    None,
                    true,
                    &self.metrics.gpu_hist,
                    0.0,
                    100.0,
                    &gpu_sub,
                );
                cursor_x += 140.0;

                // 5) NET (140px)
                draw_slotted_divider(&painter, cursor_x + 6.0, strip_rect);
                cursor_x += 12.0;
                let net_rect =
                    Rect::from_min_size(Pos2::new(cursor_x, inner_top), Vec2::new(140.0, inner_h));
                let net_val = format!("{:.1}", self.metrics.net_down_mbs);
                let net_sub = format!(
                    "↑ {:.1}MB/s · 宽带 {}%",
                    self.metrics.net_up_mbs,
                    (self.metrics.net_bar_pct * 100.0).round() as u32
                );
                let mut net_max = 1.0f32;
                for i in 0..60 {
                    net_max = net_max.max(self.metrics.net_hist.get(i) * 1.2);
                }
                draw_metric_cell(
                    &painter,
                    net_rect,
                    "NET",
                    Some("MB/s"),
                    &net_val,
                    None,
                    TEXT_PRIMARY,
                    ACCENT_CYAN,
                    self.metrics.net_bar_pct,
                    None,
                    false,
                    &self.metrics.net_hist,
                    0.0,
                    net_max,
                    &net_sub,
                );
                cursor_x += 140.0;

                // 6) DISK (140px)
                draw_slotted_divider(&painter, cursor_x + 6.0, strip_rect);
                cursor_x += 12.0;
                let disk_rect =
                    Rect::from_min_size(Pos2::new(cursor_x, inner_top), Vec2::new(140.0, inner_h));
                let disk_val = format!("{}", self.metrics.disk_pct);
                let disk_sub = format!(
                    "{:.1}MB/s · Q {:.1}",
                    self.metrics.disk_mbs, self.metrics.disk_q
                );
                draw_metric_cell(
                    &painter,
                    disk_rect,
                    "DISK",
                    None,
                    &disk_val,
                    Some("%"),
                    TEXT_PRIMARY,
                    ACCENT_CYAN,
                    self.metrics.disk_pct as f32 / 100.0,
                    None,
                    false,
                    &self.metrics.disk_hist,
                    0.0,
                    100.0,
                    &disk_sub,
                );
                cursor_x += 140.0;

                // 7) PROCESSES (remaining width up to right margin 24px = 460px)
                draw_slotted_divider(&painter, cursor_x + 6.0, strip_rect);
                cursor_x += 12.0;
                let proc_w = (strip_rect.right() - 24.0 - cursor_x).max(200.0);
                let proc_rect =
                    Rect::from_min_size(Pos2::new(cursor_x, inner_top), Vec2::new(proc_w, inner_h));
                draw_proc_cell(&painter, proc_rect, &self.metrics);

                self.schedule_bmp_dump(&painter, strip_rect);
            });

        self.frame_count += 1;
        if !self.first_frame_logged {
            let elapsed_ms = self.launch_instant.elapsed().as_secs_f64() * 1000.0;
            eprintln!(
                "[perf] cold_start_to_first_frame_ms={:.2} pid={}",
                elapsed_ms,
                std::process::id()
            );
            self.first_frame_logged = true;
        }
    }
}

fn main() -> eframe::Result {
    let launch_instant = Instant::now();
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }

    let cli = parse_cli();
    let target_monitor = find_target_monitor(&cli.display_name);
    let (init_x, init_y) = cli
        .pos_override
        .unwrap_or((target_monitor.rect.left, target_monitor.rect.top));

    eprintln!(
        "[init] target={} pos=({}, {}) dpi={} renderer=glow transparent=false",
        target_monitor.device_name, init_x, init_y, target_monitor.dpi
    );

    let native_options = eframe::NativeOptions {
        renderer: eframe::Renderer::Glow,
        persist_window: false,
        viewport: ViewportBuilder::default()
            .with_title(WINDOW_TITLE)
            .with_inner_size([STRIP_WIDTH, STRIP_HEIGHT])
            .with_position([init_x as f32, init_y as f32])
            .with_decorations(false)
            .with_transparent(false)
            .with_resizable(false)
            .with_taskbar(false),
        ..Default::default()
    };

    eframe::run_native(
        WINDOW_TITLE,
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(SpikeRenderApp::new(
                cc,
                cli,
                target_monitor,
                launch_instant,
            )))
        }),
    )
}
