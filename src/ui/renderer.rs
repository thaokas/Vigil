use std::ffi::c_void;
use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use windows::core::Interface;
use windows::Win32::Foundation::{D2DERR_RECREATE_TARGET, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_IGNORE, D2D1_COLOR_F, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory1,
    ID2D1SolidColorBrush, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_BRUSH_PROPERTIES, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
    D3D_FEATURE_LEVEL_11_1,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED,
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
use windows::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::WindowsAndMessaging::GetClientRect;

use crate::config::{
    AlertsConfig, Config, LayoutConfig, ProcConfig, ThemeConfig, UiConfig, WindowMode,
};
use crate::metrics::FrameData;
use crate::ui::dashboard::{compute_dashboard_layout, draw_dashboard, DashboardLayout};
use crate::ui::format::AlertTracker;
use crate::ui::layout::{compute_layout, divider_y_range, StripLayout};
use crate::ui::theme::{resolve_theme, ThemeTokens};
use crate::ui::widgets::{
    blend_over, metric_cell, proc_table, rgba_to_d2d, D2DCanvas, FontRegistry, TextAlign,
    TextStyle, TextWeight,
};
use crate::ui::{AlertLevel, BlockKind, RectF, RenderError, RenderState, Renderer};

/// Corner L-tick inset and arm length (`design/mockup.html`: `top:6px; left:6px; 12x12px`).
const CORNER_INSET_PX: f32 = 6.0;
const CORNER_ARM_PX: f32 = 12.0;

/// Grid pitch in DIPs when `config.ui.show_grid` is enabled.
const GRID_STEP_PX: f32 = 8.0;

#[derive(Clone, Debug, PartialEq)]
struct RenderKey {
    seq: u64,
    snap_stale: bool,
    has_temp: bool,
    has_gpu: bool,
    window_mode: WindowMode,
    always_on_top: bool,
    surface: (u32, u32, u32),
    state: RenderState,
    theme: ThemeConfig,
    layout: LayoutConfig,
    alerts: AlertsConfig,
    proc: ProcConfig,
    ui: UiConfig,
    net_bandwidth_mbps: u64,
}

impl RenderKey {
    fn from_inputs(
        frame: &FrameData,
        config: &Config,
        state: &RenderState,
        surface: (u32, u32, u32),
    ) -> Self {
        Self {
            seq: frame.snap.seq,
            snap_stale: frame.snap.stale,
            has_temp: has_readable_temp(frame),
            has_gpu: has_readable_gpu(frame),
            window_mode: config.window.mode,
            always_on_top: config.window.always_on_top,
            surface,
            state: state.clone(),
            theme: config.theme.clone(),
            layout: config.layout.clone(),
            alerts: config.alerts.clone(),
            proc: config.proc.clone(),
            ui: config.ui.clone(),
            net_bandwidth_mbps: config.net.bandwidth_mbps,
        }
    }
}

struct GpuResources {
    hwnd: HWND,
    d3d_device: ID3D11Device,
    d3d_ctx: ID3D11DeviceContext,
    swap_chain: IDXGISwapChain1,
    d2d_factory: ID2D1Factory1,
    _d2d_device: ID2D1Device,
    d2d_ctx: ID2D1DeviceContext,
    target_bitmap: Option<ID2D1Bitmap1>,
    brush: ID2D1SolidColorBrush,
    fonts: FontRegistry,
    adapter_name: String,
    width: u32,
    height: u32,
    dpi: u32,
}

/// Native Windows Direct2D / DirectWrite / DXGI renderer locked by Gate 1 (`T05`).
///
/// Guarantees:
/// - Explicitly selects a minimum-power non-NVIDIA iGPU (or falls back to WARP), never waking a
///   sleeping discrete RTX GPU on hybrid laptops.
/// - Renders onto an opaque `DXGI_ALPHA_MODE_IGNORE` surface with ClearType text and physical-pixel
///   aligned 1 px hairlines.
/// - Strictly enforces **1 Hz hard-cut**: skips GPU work completely when neither `frame.snap.seq`,
///   `RenderState`, nor visual configuration has changed.
pub struct D2DRenderer {
    gpu: Option<GpuResources>,
    alert_tracker: AlertTracker,
    last_key: Option<RenderKey>,
    last_layout: Option<StripLayout>,
    last_dashboard_layout: Option<DashboardLayout>,
    force_redraw: bool,
    rendered_frames: u64,
    skipped_frames: u64,
    pending_bmp_capture: Option<PathBuf>,
}

impl Default for D2DRenderer {
    fn default() -> Self {
        Self::new()
    }
}

impl D2DRenderer {
    pub fn new() -> Self {
        Self {
            gpu: None,
            alert_tracker: AlertTracker::new(),
            last_key: None,
            last_layout: None,
            last_dashboard_layout: None,
            force_redraw: true,
            rendered_frames: 0,
            skipped_frames: 0,
            pending_bmp_capture: None,
        }
    }

    /// Resolves the ordered active block list for `frame` and `config`:
    /// - Parses configured block names in order (deduplicated).
    /// - Hides `GPU` if `frame.snap.gpu` has no adapters.
    /// - Auto-expands `TEMP` right before `PROC` when an external temperature bridge yields data;
    ///   hides `TEMP` when no readable temperature is present so default 7-block layout stays tight.
    pub fn active_blocks(frame: &FrameData, config: &Config) -> Vec<BlockKind> {
        resolve_active_blocks(frame, config)
    }

    /// Returns the most recently computed [`StripLayout`] (in logical DIPs) for pointer hit-testing.
    pub fn current_layout(&self) -> Option<&StripLayout> {
        self.last_layout.as_ref()
    }

    /// Returns the most recently computed [`DashboardLayout`] (in logical DIPs) in Window mode.
    pub fn current_dashboard_layout(&self) -> Option<&DashboardLayout> {
        self.last_dashboard_layout.as_ref()
    }

    /// Returns the name of the selected DXGI adapter (e.g. `"AMD Radeon(TM) 610M"` or `"WARP"`).
    pub fn adapter_name(&self) -> &str {
        self.gpu
            .as_ref()
            .map(|g| g.adapter_name.as_str())
            .unwrap_or("uninitialized")
    }

    /// Total frames actually submitted to Direct2D/DXGI (`Present` calls).
    pub fn rendered_frames(&self) -> u64 {
        self.rendered_frames
    }

    /// Total `render()` calls skipped because `seq`, `RenderState`, and config were unchanged.
    pub fn skipped_frames(&self) -> u64 {
        self.skipped_frames
    }

    /// Forces the next `render()` call to redraw even if `seq` and `RenderState` are unchanged
    /// (e.g., after `WM_DISPLAYCHANGE` or explicit expose).
    pub fn mark_dirty(&mut self) {
        self.force_redraw = true;
    }

    /// Resets sustained alert timers (e.g., after sleep/resume).
    pub fn reset_alerts(&mut self) {
        self.alert_tracker.reset();
    }

    /// Re-initializes Direct2D/DXGI resources on the same HWND after a `RenderError::DeviceLost`.
    pub fn recover(&mut self) -> Result<(), RenderError> {
        let Some(prev) = self.gpu.take() else {
            return Err(RenderError::NotInitialized);
        };
        let hwnd = prev.hwnd.0 as isize;
        let width = prev.width;
        let height = prev.height;
        let dpi = prev.dpi;
        drop(prev);

        self.init(hwnd, dpi)?;
        if width > 0 && height > 0 {
            self.resize(width, height, dpi)?;
        }
        self.force_redraw = true;
        Ok(())
    }

    /// Schedules a 1:1 24-bit BMP capture of the next rendered frame immediately after `EndDraw`
    /// and before `Present` (required for `DXGI_SWAP_EFFECT_FLIP_DISCARD` backbuffer readback).
    pub fn schedule_bmp_capture(&mut self, path: PathBuf) {
        self.pending_bmp_capture = Some(path);
        self.force_redraw = true;
    }

    /// Captures the current DXGI swapchain backbuffer into a 1:1 24-bit BMP file.
    pub fn capture_bmp(&self, path: &Path) -> Result<(), RenderError> {
        let gpu = self.gpu.as_ref().ok_or(RenderError::NotInitialized)?;
        capture_gpu_backbuffer_to_bmp(gpu, path)
    }

    /// Renders a frame with a custom slot-drawing callback, allowing layout preset extensions
    /// (`src/ui/presets.rs`) to reuse `D2DRenderer`'s device, container chrome, and 1 Hz gate.
    pub fn render_with<F>(
        &mut self,
        frame: &FrameData,
        config: &Config,
        state: &RenderState,
        mut draw_body: F,
    ) -> Result<bool, RenderError>
    where
        F: FnMut(&mut D2DCanvas<'_>, &StripLayout, &crate::ui::format::BlockAlerts, f32, f32),
    {
        let gpu = self.gpu.as_mut().ok_or(RenderError::NotInitialized)?;
        let surface = (gpu.width, gpu.height, gpu.dpi);
        let key = RenderKey::from_inputs(frame, config, state, surface);

        if !self.force_redraw && self.last_key.as_ref() == Some(&key) {
            self.skipped_frames = self.skipped_frames.saturating_add(1);
            return Ok(false);
        }

        gpu.fonts
            .update_cjk_fallbacks(&config.ui.font_cjk_fallbacks);

        let dpi_scale = (gpu.dpi as f32 / 96.0).max(0.5);
        let logical_w = gpu.width as f32 / dpi_scale;
        let logical_h = gpu.height as f32 / dpi_scale;

        let theme = resolve_theme(&config.theme, state.night_active);
        let is_windowed = config.window.mode == WindowMode::Window;
        let active_blocks = resolve_active_blocks(frame, config);
        let strip_layout = if is_windowed {
            None
        } else {
            Some(compute_layout(
                logical_w,
                logical_h,
                config.layout.preset,
                &active_blocks,
            ))
        };
        let dash_layout = if is_windowed {
            Some(compute_dashboard_layout(
                logical_w,
                logical_h,
                has_readable_gpu(frame),
            ))
        } else {
            None
        };

        let mut alerts =
            self.alert_tracker
                .update(&frame.snap, frame.snap.ts_qpc_secs, &config.alerts);
        if state.stale || frame.snap.stale {
            alerts.clock = AlertLevel::Stale;
            alerts.cpu = AlertLevel::Stale;
            alerts.mem = AlertLevel::Stale;
            alerts.gpu = AlertLevel::Stale;
            alerts.net = AlertLevel::Stale;
            alerts.disk = AlertLevel::Stale;
            alerts.temp = AlertLevel::Stale;
            alerts.proc = AlertLevel::Stale;
        }

        // SAFETY: `d2d_ctx` has an active target bitmap and is single-threaded.
        unsafe {
            gpu.d2d_ctx.BeginDraw();
            let clear = rgba_to_d2d(theme.bg_base);
            gpu.d2d_ctx.Clear(Some(&clear));
        }

        {
            let mut canvas = D2DCanvas {
                ctx: &gpu.d2d_ctx,
                d2d_factory: &gpu.d2d_factory,
                brush: &gpu.brush,
                fonts: &mut gpu.fonts,
                theme: &theme,
                dpi_scale,
            };

            if let Some(ref dl) = dash_layout {
                draw_dashboard(&mut canvas, dl, frame, config, state, &alerts);
            } else if let Some(ref sl) = strip_layout {
                draw_container_chrome(&mut canvas, logical_w, logical_h, config, state, &theme);
                draw_body(&mut canvas, sl, &alerts, logical_w, logical_h);
            }
        }

        // SAFETY: Paired with `BeginDraw()`.
        let end_res = unsafe { gpu.d2d_ctx.EndDraw(None, None) };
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

        // Capture backbuffer after EndDraw and BEFORE Present (flip-discard invalidates buffer 0 on Present).
        if let Some(capture_path) = self.pending_bmp_capture.take() {
            if let Err(err) = capture_gpu_backbuffer_to_bmp(gpu, &capture_path) {
                log::warn!(
                    "Scheduled BMP capture to {} failed: {err}",
                    capture_path.display()
                );
            } else {
                log::info!("Captured 1:1 BMP snapshot -> {}", capture_path.display());
            }
        }

        // Present with VSync interval 1 (executes at most once per second at 1 Hz).
        // SAFETY: `swap_chain` is valid and bound to `hwnd`.
        let present_hr = unsafe { gpu.swap_chain.Present(1, DXGI_PRESENT(0)) };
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

        self.last_layout = strip_layout;
        self.last_dashboard_layout = dash_layout;
        self.last_key = Some(key);
        self.force_redraw = false;
        self.rendered_frames = self.rendered_frames.saturating_add(1);
        Ok(true)
    }
}

impl Renderer for D2DRenderer {
    fn init(&mut self, hwnd: isize, dpi: u32) -> Result<(), RenderError> {
        if hwnd == 0 {
            return Err(RenderError::InvalidHwnd(hwnd));
        }
        if dpi == 0 {
            return Err(RenderError::InvalidSurface {
                width: 0,
                height: 0,
                dpi,
            });
        }

        // Best-effort STA COM initialization (harmless if already initialized on this thread).
        // SAFETY: Standard Win32 COM initialization.
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };

        let handle = HWND(hwnd as *mut c_void);
        let (width, height) = query_client_size(handle);

        let dxgi_factory: IDXGIFactory2 =
            // SAFETY: Standard DXGI factory creation.
            unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }?;

        let (d3d_device, d3d_ctx, adapter_name) = create_minimum_power_d3d11_device(&dxgi_factory)?;
        log::info!(
            "D2DRenderer initialized on adapter '{}' ({}x{} @ {} DPI)",
            adapter_name,
            width,
            height,
            dpi
        );

        let swap_desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: width,
            Height: height,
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

        // SAFETY: `d3d_device`, `handle`, and `swap_desc` are valid.
        let swap_chain = unsafe {
            dxgi_factory.CreateSwapChainForHwnd(&d3d_device, handle, &swap_desc, None, None)
        }?;
        // Disable automatic Alt+Enter fullscreen transition on this HUD window.
        // SAFETY: Valid HWND and factory.
        let _ = unsafe { dxgi_factory.MakeWindowAssociation(handle, DXGI_MWA_NO_ALT_ENTER) };

        // SAFETY: Standard single-threaded Direct2D 1.1 factory.
        let d2d_factory: ID2D1Factory1 =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }?;
        let dxgi_device: IDXGIDevice = d3d_device.cast()?;
        // SAFETY: `dxgi_device` belongs to `d3d_device`.
        let d2d_device = unsafe { d2d_factory.CreateDevice(&dxgi_device) }?;
        // SAFETY: Valid `ID2D1Device`.
        let d2d_ctx = unsafe { d2d_device.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }?;

        let target_bitmap = create_swapchain_target_bitmap(&swap_chain, &d2d_ctx, dpi)?;
        // SAFETY: Valid `d2d_ctx` and `target_bitmap`.
        unsafe {
            d2d_ctx.SetTarget(&target_bitmap);
            d2d_ctx.SetDpi(dpi as f32, dpi as f32);
            d2d_ctx.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        }

        let initial_color = D2D1_COLOR_F {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        };
        // SAFETY: Valid `d2d_ctx`.
        let brush = unsafe { d2d_ctx.CreateSolidColorBrush(&initial_color, None) }?;

        // SAFETY: Shared DirectWrite factory (reuses Windows system FontCache without heap bloat).
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }?;
        let default_cjk = Config::default().ui.font_cjk_fallbacks;
        let fonts = FontRegistry::new(dwrite, &default_cjk)?;

        self.gpu = Some(GpuResources {
            hwnd: handle,
            d3d_device,
            d3d_ctx,
            swap_chain,
            d2d_factory,
            _d2d_device: d2d_device,
            d2d_ctx,
            target_bitmap: Some(target_bitmap),
            brush,
            fonts,
            adapter_name,
            width,
            height,
            dpi,
        });
        self.last_key = None;
        self.force_redraw = true;
        Ok(())
    }

    fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<(), RenderError> {
        let gpu = self.gpu.as_mut().ok_or(RenderError::NotInitialized)?;
        if width == 0 || height == 0 || dpi == 0 {
            return Err(RenderError::InvalidSurface { width, height, dpi });
        }
        if gpu.width == width && gpu.height == height && gpu.dpi == dpi {
            return Ok(());
        }

        // Release all references to swapchain backbuffers before `ResizeBuffers`.
        // SAFETY: Unbinding render target before dropping bitmap.
        unsafe {
            gpu.d2d_ctx.SetTarget(None);
        }
        gpu.target_bitmap.take();

        // SAFETY: All backbuffer references have been released.
        unsafe {
            gpu.swap_chain.ResizeBuffers(
                0,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )
        }?;

        let target_bitmap = create_swapchain_target_bitmap(&gpu.swap_chain, &gpu.d2d_ctx, dpi)?;
        // SAFETY: Rebinding recreated target bitmap and updating DPI.
        unsafe {
            gpu.d2d_ctx.SetTarget(&target_bitmap);
            gpu.d2d_ctx.SetDpi(dpi as f32, dpi as f32);
            gpu.d2d_ctx
                .SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE);
        }

        gpu.target_bitmap = Some(target_bitmap);
        gpu.width = width;
        gpu.height = height;
        gpu.dpi = dpi;
        self.force_redraw = true;
        Ok(())
    }

    fn render(
        &mut self,
        frame: &FrameData,
        config: &Config,
        state: &RenderState,
    ) -> Result<(), RenderError> {
        self.render_with(
            frame,
            config,
            state,
            |canvas, strip_layout, alerts, _, logical_h| {
                draw_scheme_a_slots(
                    canvas,
                    strip_layout,
                    frame,
                    config,
                    state,
                    alerts,
                    logical_h,
                );
            },
        )?;
        Ok(())
    }
}

/// Draws container chrome: optional 8 px dot grid, 1 px top edge line (accent in interact mode),
/// top-left & bottom-right 12×12 px `1 px` L-ticks, and subtle `INTERACT · ESC` badge when active.
pub fn draw_container_chrome(
    canvas: &mut D2DCanvas<'_>,
    logical_w: f32,
    logical_h: f32,
    config: &Config,
    state: &RenderState,
    theme: &ThemeTokens,
) {
    // Optional subtle 8 px dot grid (`grid/faint`).
    if config.ui.show_grid {
        let px = canvas.one_px();
        let mut y = GRID_STEP_PX;
        while y < logical_h {
            let mut x = GRID_STEP_PX;
            while x < logical_w {
                canvas.fill_rect(RectF::new(x, y, px, px), theme.grid_faint);
                x += GRID_STEP_PX;
            }
            y += GRID_STEP_PX;
        }
    }

    // Top 1 px hairline (`#1D2226` normally, bright `theme.accent` when Overlay interact is active).
    let top_color = if state.interact_active {
        theme.accent
    } else {
        theme.line_top
    };
    canvas.draw_hline(0.0, logical_w, 0.0, top_color);

    // Top-left 12×12 px `1 px` L-tick (`#2A3036`).
    let px = canvas.one_px();
    canvas.draw_hline(
        CORNER_INSET_PX,
        CORNER_INSET_PX + CORNER_ARM_PX,
        CORNER_INSET_PX,
        theme.line_corner,
    );
    canvas.draw_vline(
        CORNER_INSET_PX,
        CORNER_INSET_PX,
        CORNER_INSET_PX + CORNER_ARM_PX,
        theme.line_corner,
    );

    // Bottom-right 12×12 px `1 px` L-tick (`#2A3036`).
    let br_x = (logical_w - CORNER_INSET_PX).max(CORNER_ARM_PX);
    let br_y = (logical_h - CORNER_INSET_PX).max(CORNER_ARM_PX);
    canvas.draw_hline(br_x - CORNER_ARM_PX, br_x, br_y - px, theme.line_corner);
    canvas.draw_vline(br_x - px, br_y - CORNER_ARM_PX, br_y, theme.line_corner);

    // Subtle Overlay interact indicator at top-right.
    if state.interact_active {
        canvas.draw_text(
            "INTERACT · ESC",
            RectF::new((logical_w - 160.0).max(0.0), 3.0, 136.0, 14.0),
            TextStyle::mono(10.0, TextWeight::Medium)
                .with_align(TextAlign::Right)
                .with_letter_spacing(0.08)
                .with_ellipsis(false),
            theme.accent,
        );
    }
}

/// Draws all Scheme A (default 7-block / auto-expanded 8-block) dividers and cells.
pub fn draw_scheme_a_slots(
    canvas: &mut D2DCanvas<'_>,
    strip_layout: &StripLayout,
    frame: &FrameData,
    config: &Config,
    state: &RenderState,
    alerts: &crate::ui::format::BlockAlerts,
    logical_h: f32,
) {
    let ox = state.oled_offset.0 as f32;
    let oy = state.oled_offset.1 as f32;
    let has_oled_shift = state.oled_offset != (0, 0);
    if has_oled_shift {
        let mut transform = D2D1_BRUSH_PROPERTIES::default().transform;
        transform.m11 = 1.0;
        transform.m22 = 1.0;
        transform.m31 = ox;
        transform.m32 = oy;
        // SAFETY: Valid D2D device context inside BeginDraw/EndDraw.
        unsafe {
            canvas.ctx.SetTransform(&transform);
        }
    }

    let (div_top, div_bottom) = divider_y_range(logical_h);

    for slot in &strip_layout.slots {
        if let Some(dx) = slot.divider_x {
            canvas.draw_vline(dx, div_top, div_bottom, canvas.theme.line_hair);
        }

        let shifted_rect = slot.rect;
        let alert = alerts.get(slot.kind);

        // Subtle hover highlight without shifting text baselines.
        if state.hovered == Some(slot.kind) {
            let hover_rect = RectF::new(
                shifted_rect.x - 4.0,
                shifted_rect.y - 2.0,
                shifted_rect.w + 8.0,
                shifted_rect.h + 4.0,
            );
            canvas.fill_rect(hover_rect, canvas.theme.bg_raise);
            canvas.stroke_rect_1px(hover_rect, canvas.theme.line_corner);
        }

        // Danger breathing 1 px border (only while `danger_pulse_alpha` is `Some`).
        if matches!(alert, AlertLevel::Danger) {
            if let Some(alpha) = state.danger_pulse_alpha {
                let border_color = blend_over(canvas.theme.danger, canvas.theme.bg_base, alpha);
                let pulse_rect = RectF::new(
                    shifted_rect.x - 4.0,
                    shifted_rect.y - 2.0,
                    shifted_rect.w + 8.0,
                    shifted_rect.h + 4.0,
                );
                canvas.stroke_rect_1px(pulse_rect, border_color);
            }
        }

        match slot.kind {
            BlockKind::Clock => {
                metric_cell::draw_clock_cell(canvas, shifted_rect, logical_h, frame, alert);
            }
            BlockKind::Cpu => {
                metric_cell::draw_cpu_cell(
                    canvas,
                    shifted_rect,
                    logical_h,
                    frame,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Mem => {
                metric_cell::draw_mem_cell(
                    canvas,
                    shifted_rect,
                    logical_h,
                    frame,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Gpu => {
                metric_cell::draw_gpu_cell(
                    canvas,
                    shifted_rect,
                    logical_h,
                    frame,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Net => {
                metric_cell::draw_net_cell(
                    canvas,
                    shifted_rect,
                    logical_h,
                    frame,
                    config,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Disk => {
                metric_cell::draw_disk_cell(
                    canvas,
                    shifted_rect,
                    logical_h,
                    frame,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Temp => {
                metric_cell::draw_temp_cell(
                    canvas,
                    shifted_rect,
                    logical_h,
                    frame,
                    alert,
                    state.danger_pulse_alpha,
                );
            }
            BlockKind::Proc => {
                proc_table::draw_proc_table(canvas, shifted_rect, logical_h, frame, config, alert);
            }
        }
    }

    if has_oled_shift {
        let mut identity = D2D1_BRUSH_PROPERTIES::default().transform;
        identity.m11 = 1.0;
        identity.m22 = 1.0;
        // SAFETY: Restoring identity transform inside BeginDraw/EndDraw.
        unsafe {
            canvas.ctx.SetTransform(&identity);
        }
    }
}

fn has_readable_temp(frame: &FrameData) -> bool {
    frame
        .snap
        .temp
        .as_ref()
        .is_some_and(|t| t.cpu_pkg_c.is_some() || t.gpu_c.is_some())
}

fn has_readable_gpu(frame: &FrameData) -> bool {
    frame
        .snap
        .gpu
        .as_ref()
        .is_some_and(|g| !g.adapters.is_empty())
}

fn resolve_active_blocks(frame: &FrameData, config: &Config) -> Vec<BlockKind> {
    let has_temp = has_readable_temp(frame);
    let has_gpu = has_readable_gpu(frame);

    let mut blocks: Vec<BlockKind> = Vec::with_capacity(config.layout.blocks.len() + 1);
    for name in &config.layout.blocks {
        let Some(kind) = BlockKind::from_name(name) else {
            continue;
        };
        if blocks.contains(&kind) {
            continue;
        }
        if kind == BlockKind::Gpu && !has_gpu {
            continue;
        }
        if kind == BlockKind::Temp && !has_temp {
            continue;
        }
        blocks.push(kind);
    }

    // Auto-expand `TEMP` immediately before `PROC` when external temperature bridge reports data.
    if has_temp && !blocks.contains(&BlockKind::Temp) {
        if let Some(proc_pos) = blocks.iter().position(|&k| k == BlockKind::Proc) {
            blocks.insert(proc_pos, BlockKind::Temp);
        } else {
            blocks.push(BlockKind::Temp);
        }
    }

    blocks
}

fn query_client_size(hwnd: HWND) -> (u32, u32) {
    let mut rc = RECT::default();
    // SAFETY: `hwnd` was validated non-null.
    let ok = unsafe { GetClientRect(hwnd, &mut rc) }.is_ok();
    if ok {
        let w = (rc.right - rc.left).max(1) as u32;
        let h = (rc.bottom - rc.top).max(1) as u32;
        (w, h)
    } else {
        (1440, 200)
    }
}

fn create_minimum_power_d3d11_device(
    _dxgi_factory: &IDXGIFactory2,
) -> Result<(ID3D11Device, ID3D11DeviceContext, String), RenderError> {
    let feature_levels = [
        D3D_FEATURE_LEVEL_11_1,
        D3D_FEATURE_LEVEL_11_0,
        D3D_FEATURE_LEVEL_10_1,
        D3D_FEATURE_LEVEL_10_0,
    ];

    // Prefer D3D11 WARP software rasterizer for the 1 Hz 2D HUD:
    // - Renders 1440x200 @ 1 Hz in < 1 ms CPU (~0.05% CPU), keeping full DirectWrite ClearType.
    // - Avoids loading 70-160 MB AMD/NVIDIA D3D11 user-mode drivers (amdxx64 / nvwgf2umx) and
    //   prevents DXGI cross-adapter swapchain presentation from opening a C+G context on RTX 4080
    //   when external displays (DISPLAY2) are wired to the discrete GPU on hybrid laptops.
    let mut device: Option<ID3D11Device> = None;
    let mut ctx: Option<ID3D11DeviceContext> = None;
    // SAFETY: Standard D3D11 WARP device creation.
    unsafe {
        D3D11CreateDevice(
            None,
            D3D_DRIVER_TYPE_WARP,
            windows::Win32::Foundation::HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&feature_levels),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            Some(&mut ctx),
        )
    }?;
    match (device, ctx) {
        (Some(d), Some(c)) => Ok((d, c, "Microsoft Basic Render Driver (WARP)".to_string())),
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
    // SAFETY: `surface` and `props` match the BGRA8 opaque swapchain format.
    let bitmap = unsafe { d2d_ctx.CreateBitmapFromDxgiSurface(&surface, Some(&props)) }?;
    Ok(bitmap)
}

fn capture_gpu_backbuffer_to_bmp(gpu: &GpuResources, path: &Path) -> Result<(), RenderError> {
    // SAFETY: Swapchain buffer 0 holds the just-rendered BGRA8 frame before `Present`.
    let back_tex: ID3D11Texture2D = unsafe { gpu.swap_chain.GetBuffer(0) }?;

    let mut desc = D3D11_TEXTURE2D_DESC::default();
    // SAFETY: `back_tex` is valid.
    unsafe { back_tex.GetDesc(&mut desc) };

    let staging_desc = D3D11_TEXTURE2D_DESC {
        Width: desc.Width,
        Height: desc.Height,
        MipLevels: 1,
        ArraySize: 1,
        Format: desc.Format,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_STAGING,
        BindFlags: 0,
        CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
        MiscFlags: 0,
    };

    let mut staging_tex: Option<ID3D11Texture2D> = None;
    // SAFETY: `staging_desc` is valid for a CPU-readable staging texture.
    unsafe {
        gpu.d3d_device
            .CreateTexture2D(&staging_desc, None, Some(&mut staging_tex))
    }?;
    let staging_tex = staging_tex
        .ok_or_else(|| RenderError::Other("CreateTexture2D returned None".to_string()))?;

    // SAFETY: Both textures have matching dimensions and format.
    unsafe {
        gpu.d3d_ctx.CopyResource(&staging_tex, &back_tex);
    }

    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: Staging texture was created with `D3D11_CPU_ACCESS_READ`.
    unsafe {
        gpu.d3d_ctx
            .Map(&staging_tex, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
    }?;

    let write_result = write_bgra_to_bmp24(
        path,
        mapped.pData as *const u8,
        mapped.RowPitch as usize,
        desc.Width,
        desc.Height,
    );

    // SAFETY: Paired with `Map`.
    unsafe {
        gpu.d3d_ctx.Unmap(&staging_tex, 0);
    }

    write_result
}

fn write_bgra_to_bmp24(
    path: &Path,
    bgra_ptr: *const u8,
    row_pitch: usize,
    width: u32,
    height: u32,
) -> Result<(), RenderError> {
    if bgra_ptr.is_null() || width == 0 || height == 0 {
        return Err(RenderError::Other(
            "invalid backbuffer memory for BMP capture".to_string(),
        ));
    }

    let w = width as usize;
    let h = height as usize;
    let dst_stride = (w * 3 + 3) & !3;
    let pixel_bytes = (dst_stride * h) as u32;
    let file_size = 54u32.saturating_add(pixel_bytes);

    let file = File::create(path)
        .map_err(|e| RenderError::Other(format!("failed to create {}: {e}", path.display())))?;
    let mut writer = BufWriter::new(file);

    // 14-byte BITMAPFILEHEADER
    let mut hdr = [0u8; 54];
    hdr[0] = b'B';
    hdr[1] = b'M';
    hdr[2..6].copy_from_slice(&file_size.to_le_bytes());
    hdr[10..14].copy_from_slice(&54u32.to_le_bytes());
    // 40-byte BITMAPINFOHEADER
    hdr[14..18].copy_from_slice(&40u32.to_le_bytes());
    hdr[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    hdr[22..26].copy_from_slice(&(height as i32).to_le_bytes());
    hdr[26..28].copy_from_slice(&1u16.to_le_bytes());
    hdr[28..30].copy_from_slice(&24u16.to_le_bytes());
    hdr[34..38].copy_from_slice(&pixel_bytes.to_le_bytes());

    writer
        .write_all(&hdr)
        .map_err(|e| RenderError::Other(format!("BMP header write failed: {e}")))?;

    let mut row_buf = vec![0u8; dst_stride];
    // BMP stores rows bottom-to-top.
    for y in (0..h).rev() {
        // SAFETY: `bgra_ptr` points to a valid mapped texture of `height` rows with stride `row_pitch`.
        let src_row = unsafe { std::slice::from_raw_parts(bgra_ptr.add(y * row_pitch), w * 4) };
        for x in 0..w {
            let si = x * 4;
            let di = x * 3;
            row_buf[di] = src_row[si]; // B
            row_buf[di + 1] = src_row[si + 1]; // G
            row_buf[di + 2] = src_row[si + 2]; // R
        }
        writer
            .write_all(&row_buf)
            .map_err(|e| RenderError::Other(format!("BMP pixel write failed: {e}")))?;
    }

    writer
        .flush()
        .map_err(|e| RenderError::Other(format!("BMP flush failed: {e}")))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::{mock_frame, TempMetrics};

    #[test]
    fn active_blocks_defaults_to_7_and_auto_expands_temp_to_8() {
        let mut frame = mock_frame();
        let cfg = Config::default();

        // Default mock_frame has temp = None -> 7 blocks.
        let blocks7 = D2DRenderer::active_blocks(&frame, &cfg);
        assert_eq!(
            blocks7,
            vec![
                BlockKind::Clock,
                BlockKind::Cpu,
                BlockKind::Mem,
                BlockKind::Gpu,
                BlockKind::Net,
                BlockKind::Disk,
                BlockKind::Proc,
            ]
        );

        // Attach readable temp -> auto-inserts TEMP before PROC (8 blocks).
        frame.snap.temp = Some(TempMetrics {
            cpu_pkg_c: Some(84.0),
            gpu_c: Some(62.0),
            fan_rpm: Some(2400),
            source: "mock".to_string(),
        });
        let blocks8 = D2DRenderer::active_blocks(&frame, &cfg);
        assert_eq!(
            blocks8,
            vec![
                BlockKind::Clock,
                BlockKind::Cpu,
                BlockKind::Mem,
                BlockKind::Gpu,
                BlockKind::Net,
                BlockKind::Disk,
                BlockKind::Temp,
                BlockKind::Proc,
            ]
        );

        // Missing GPU hides GPU block gracefully.
        frame.snap.gpu = None;
        let blocks_no_gpu = D2DRenderer::active_blocks(&frame, &cfg);
        assert!(!blocks_no_gpu.contains(&BlockKind::Gpu));
    }

    #[test]
    fn renderer_rejects_zero_hwnd_and_uninitialized_calls() {
        let mut r = D2DRenderer::new();
        let frame = mock_frame();
        let cfg = Config::default();
        let state = RenderState::default();

        assert!(matches!(r.init(0, 96), Err(RenderError::InvalidHwnd(0))));
        assert!(matches!(
            r.resize(1440, 200, 96),
            Err(RenderError::NotInitialized)
        ));
        assert!(matches!(
            r.render(&frame, &cfg, &state),
            Err(RenderError::NotInitialized)
        ));
    }
}
