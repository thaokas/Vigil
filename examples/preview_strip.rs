use std::cell::RefCell;
use std::ffi::c_void;
use std::mem::{size_of, size_of_val};
use std::path::PathBuf;
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Dwm::{
    DwmSetWindowAttribute, DWMNCRP_DISABLED, DWMWA_NCRENDERING_POLICY,
    DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_DONOTROUND,
};
use windows::Win32::Graphics::Gdi::{BeginPaint, EndPaint, InvalidateRect, PAINTSTRUCT};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassExW, SetTimer,
    SetWindowLongPtrW, ShowWindow, TranslateMessage, UnregisterClassW, CS_HREDRAW, CS_VREDRAW,
    GWLP_USERDATA, IDC_ARROW, MSG, SW_SHOW, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ERASEBKGND,
    WM_KEYDOWN, WM_MOUSEMOVE, WM_PAINT, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_EX_APPWINDOW, WS_POPUP,
};

use vigil::config::{Config, WindowMode};
use vigil::metrics::{mock_frame, FrameData, NvmlStatus, TempMetrics};
use vigil::platform::monitor::find_target_monitor;
use vigil::platform::window::enable_per_monitor_dpi_v2;
use vigil::ui::layout::hit_test;
use vigil::ui::renderer::D2DRenderer;
use vigil::ui::{RenderState, Renderer};

const BASE_WIDTH_DIP: f32 = 1440.0;
const BASE_HEIGHT_DIP: f32 = 200.0;
const TIMER_TICK_ID: usize = 1;
const TIMER_TICK_MS: u32 = 1000;
const TIMER_EXIT_ID: usize = 2;
const WM_MOUSELEAVE: u32 = 0x02A3;

struct Args {
    blocks: u8,
    theme: String,
    mode: WindowMode,
    width: Option<f32>,
    height: Option<f32>,
    display: Option<String>,
    night: bool,
    stale: bool,
    gpu_sleep: bool,
    grid: bool,
    interact: bool,
    duration_secs: Option<u64>,
    dump_bmp: Option<PathBuf>,
}

struct PreviewState {
    renderer: D2DRenderer,
    frame: FrameData,
    config: Config,
    render_state: RenderState,
    blocks: u8,
    gpu_sleep: bool,
    tracking_mouse: bool,
    dump_bmp: Option<PathBuf>,
    bmp_dumped: bool,
    started_at: Instant,
    tick_count: u64,
}

impl PreviewState {
    fn apply_block_mode(&mut self) {
        if self.blocks == 8 {
            self.frame.snap.temp = Some(TempMetrics {
                cpu_pkg_c: Some(84.0),
                gpu_c: Some(62.0),
                fan_rpm: Some(2400),
                source: "LHM-mock".to_string(),
            });
        } else {
            self.frame.snap.temp = None;
        }
    }

    fn apply_gpu_sleep(&mut self) {
        if let Some(gpu) = self.frame.snap.gpu.as_mut() {
            if let Some(adapter) = gpu.adapters.get_mut(gpu.active_index) {
                adapter.nvml = if self.gpu_sleep {
                    NvmlStatus::Sleeping
                } else {
                    NvmlStatus::Active {
                        temp_c: 62,
                        power_w: 118.0,
                    }
                };
            }
        }
    }

    fn bump_1hz_tick(&mut self) {
        self.tick_count += 1;
        self.frame.snap.seq = self.frame.snap.seq.saturating_add(1);
        self.frame.snap.ts_qpc_secs += 1.0;
        self.frame.snap.uptime_s = self.frame.snap.uptime_s.saturating_add(1);

        let wt = &mut self.frame.snap.wall_time;
        wt.second += 1;
        if wt.second >= 60 {
            wt.second = 0;
            wt.minute += 1;
            if wt.minute >= 60 {
                wt.minute = 0;
                wt.hour = (wt.hour + 1) % 24;
            }
        }
    }

    fn render_now(&mut self) {
        if !self.bmp_dumped {
            if let Some(path) = self.dump_bmp.clone() {
                self.renderer.schedule_bmp_capture(path);
                self.bmp_dumped = true;
            }
        }
        if let Err(err) = self
            .renderer
            .render(&self.frame, &self.config, &self.render_state)
        {
            log::error!("D2DRenderer::render failed: {err}");
        }
    }
}

fn parse_args() -> Result<Args, String> {
    let mut pargs = pico_args::Arguments::from_env();

    if pargs.contains(["-h", "--help"]) {
        print_usage();
        std::process::exit(0);
    }

    let blocks: u8 = pargs
        .opt_value_from_str("--blocks")
        .map_err(|e| format!("invalid --blocks: {e}"))?
        .unwrap_or(7);
    if blocks != 7 && blocks != 8 {
        return Err(format!("--blocks must be 7 or 8 (got {blocks})"));
    }

    let theme: String = pargs
        .opt_value_from_str("--theme")
        .map_err(|e| format!("invalid --theme: {e}"))?
        .unwrap_or_else(|| "pi-light".to_string());

    let mode_str: String = pargs
        .opt_value_from_str("--mode")
        .map_err(|e| format!("invalid --mode: {e}"))?
        .unwrap_or_else(|| "appbar".to_string());
    let mode = match mode_str.to_ascii_lowercase().as_str() {
        "window" => WindowMode::Window,
        "overlay" => WindowMode::Overlay,
        _ => WindowMode::AppBar,
    };

    let width: Option<f32> = pargs
        .opt_value_from_str("--width")
        .map_err(|e| format!("invalid --width: {e}"))?;
    let height: Option<f32> = pargs
        .opt_value_from_str("--height")
        .map_err(|e| format!("invalid --height: {e}"))?;

    let display: Option<String> = pargs
        .opt_value_from_str("--display")
        .map_err(|e| format!("invalid --display: {e}"))?;

    let night = pargs.contains("--night");
    let stale = pargs.contains("--stale");
    let gpu_sleep = pargs.contains("--gpu-sleep");
    let grid = pargs.contains("--grid");
    let interact = pargs.contains("--interact");

    let duration_secs: Option<u64> = pargs
        .opt_value_from_str("--duration")
        .map_err(|e| format!("invalid --duration: {e}"))?;

    let dump_bmp: Option<PathBuf> = pargs
        .opt_value_from_str("--dump-bmp")
        .map_err(|e| format!("invalid --dump-bmp: {e}"))?;

    let remaining = pargs.finish();
    if !remaining.is_empty() {
        return Err(format!("unexpected arguments: {remaining:?}"));
    }

    Ok(Args {
        blocks,
        theme,
        mode,
        width,
        height,
        display,
        night,
        stale,
        gpu_sleep,
        grid,
        interact,
        duration_secs,
        dump_bmp,
    })
}

fn print_usage() {
    println!(
        "VIGIL T12 Preview Strip (Scheme A · Direct2D/DirectWrite · 1 Hz hard-cut)\n\
         \n\
         USAGE:\n\
           cargo run --example preview_strip -- [OPTIONS]\n\
         \n\
         OPTIONS:\n\
           --blocks <7|8>                       7 (default) or 8 (with TEMP block)\n\
           --theme <steel|mono-amber|high-contrast>\n\
           --display <name>                     Target display (e.g. DISPLAY2)\n\
           --night                              Preview night low-glare tokens\n\
           --stale                              Preview 40% dimmed STALE state\n\
           --gpu-sleep                          Preview GPU NvmlStatus::Sleeping\n\
           --grid                               Show optional 8 px faint dot grid\n\
           --interact                           Preview Overlay INTERACT top cyan indicator\n\
           --duration <secs>                    Auto-exit after N seconds (prints 1 fps stats)\n\
           --dump-bmp <path>                    Capture 1:1 24-bit BMP after first frame\n\
           -h, --help                           Show this help\n\
         \n\
         HOTKEYS (when window focused):\n\
           7 / 8   Switch 7-block vs 8-block (TEMP)\n\
           S       Toggle STALE state\n\
           G       Toggle GPU Active / SLEEP\n\
           N       Toggle Night mode\n\
           I       Toggle INTERACT top border\n\
           T       Cycle theme presets\n\
           Esc     Exit"
    );
}

fn main() {
    let _ =
        simplelog::SimpleLogger::init(simplelog::LevelFilter::Info, simplelog::Config::default());

    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("error: {msg}\n");
            print_usage();
            std::process::exit(2);
        }
    };

    enable_per_monitor_dpi_v2();

    let target_mon = match args.display.as_deref() {
        Some(name) => find_target_monitor(name),
        None => find_target_monitor(""),
    };

    let base_w = args.width.unwrap_or(if args.mode == WindowMode::Window {
        1120.0
    } else {
        BASE_WIDTH_DIP
    });
    let base_h = args.height.unwrap_or(if args.mode == WindowMode::Window {
        700.0
    } else {
        BASE_HEIGHT_DIP
    });

    let (win_x, win_y, dpi) = if let Some(mon) = target_mon {
        let scale = mon.dpi as f32 / 96.0;
        let phys_w = (base_w * scale).round() as i32;
        let x = if args.display.is_some() {
            mon.x
        } else {
            mon.x + ((mon.width - phys_w) / 2).max(0)
        };
        let y = if args.display.is_some() {
            mon.y
        } else {
            mon.y + 40
        };
        (x, y, mon.dpi)
    } else {
        (80, 40, 96)
    };

    let scale = dpi as f32 / 96.0;
    let phys_w = (base_w * scale).round() as i32;
    let phys_h = (base_h * scale).round() as i32;

    let mut config = Config::default();
    config.window.mode = args.mode;
    config.theme.name = args.theme;
    config.ui.show_grid = args.grid;
    config.net.bandwidth_mbps = 300; // Matches mockup.html "宽带 33%"

    let preview = Box::new(RefCell::new(PreviewState {
        renderer: D2DRenderer::new(),
        frame: mock_frame(),
        config,
        render_state: RenderState {
            night_active: args.night,
            stale: args.stale,
            interact_active: args.interact,
            dpi_scale: scale,
            ..RenderState::default()
        },
        blocks: args.blocks,
        gpu_sleep: args.gpu_sleep,
        tracking_mouse: false,
        dump_bmp: args.dump_bmp,
        bmp_dumped: false,
        started_at: Instant::now(),
        tick_count: 0,
    }));

    {
        let mut st = preview.borrow_mut();
        st.apply_block_mode();
        st.apply_gpu_sleep();
    }

    let class_name = w!("VigilPreviewStripWindow");
    // SAFETY: Standard Win32 module handle lookup.
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .expect("GetModuleHandleW")
        .into();

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance,
        // SAFETY: Standard system arrow cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: class_name,
        ..Default::default()
    };

    // SAFETY: `wc` is valid and registered once per process.
    let atom = unsafe { RegisterClassExW(&wc) };
    assert!(atom != 0, "RegisterClassExW failed");

    // SAFETY: Creating a borderless opaque popup window at exact 1440x200 physical dimensions.
    let hwnd = unsafe {
        CreateWindowExW(
            WS_EX_APPWINDOW,
            class_name,
            w!("VIGIL Preview Strip"),
            WS_POPUP,
            win_x,
            win_y,
            phys_w,
            phys_h,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .expect("CreateWindowExW failed");

    disable_dwm_decorations(hwnd);

    // SAFETY: Window handle is valid.
    let actual_dpi = unsafe { GetDpiForWindow(hwnd) };
    let eff_dpi = if actual_dpi > 0 { actual_dpi } else { dpi };

    {
        let mut st = preview.borrow_mut();
        st.render_state.dpi_scale = eff_dpi as f32 / 96.0;
        st.renderer
            .init(hwnd.0 as isize, eff_dpi)
            .expect("D2DRenderer::init failed");
        st.renderer
            .resize(phys_w as u32, phys_h as u32, eff_dpi)
            .expect("D2DRenderer::resize failed");
        println!(
            "[preview_strip] adapter='{}' size={}x{} dpi={} blocks={}",
            st.renderer.adapter_name(),
            phys_w,
            phys_h,
            eff_dpi,
            st.blocks
        );
    }

    let state_ptr = Box::into_raw(preview);
    // SAFETY: Storing valid pointer in GWLP_USERDATA; reclaimed after message loop exits.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let _ = ShowWindow(hwnd, SW_SHOW);
        let _ = InvalidateRect(Some(hwnd), None, false);
        let _ = SetTimer(Some(hwnd), TIMER_TICK_ID, TIMER_TICK_MS, None);
        if let Some(secs) = args.duration_secs {
            let ms = (secs.saturating_mul(1000)).min(u32::MAX as u64) as u32;
            let _ = SetTimer(Some(hwnd), TIMER_EXIT_ID, ms.max(100), None);
        }
    }

    let mut msg = MSG::default();
    // SAFETY: Standard Win32 blocking message loop (0% CPU while idle between 1 Hz ticks).
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
        let _ = UnregisterClassW(class_name, Some(hinstance));
    }

    // SAFETY: Pointer was created via `Box::into_raw` and detached from HWND above.
    let preview = unsafe { Box::from_raw(state_ptr) };
    let st = preview.borrow();
    let elapsed = st.started_at.elapsed().max(Duration::from_millis(1));
    let fps = st.renderer.rendered_frames() as f64 / elapsed.as_secs_f64();
    println!(
        "[preview_strip] done: elapsed={:.2}s ticks={} rendered_frames={} skipped_frames={} avg_fps={:.2}",
        elapsed.as_secs_f64(),
        st.tick_count,
        st.renderer.rendered_frames(),
        st.renderer.skipped_frames(),
        fps
    );
}

fn disable_dwm_decorations(hwnd: HWND) {
    let nc_policy = DWMNCRP_DISABLED;
    // SAFETY: Valid HWND and attribute buffer.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_NCRENDERING_POLICY,
            (&nc_policy as *const _) as *const c_void,
            size_of_val(&nc_policy) as u32,
        )
    };
    let corner_pref = DWMWCP_DONOTROUND;
    // SAFETY: Valid HWND and attribute buffer.
    let _ = unsafe {
        DwmSetWindowAttribute(
            hwnd,
            DWMWA_WINDOW_CORNER_PREFERENCE,
            (&corner_pref as *const _) as *const c_void,
            size_of_val(&corner_pref) as u32,
        )
    };
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<PreviewState>;
    if ptr.is_null() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: Pointer remains valid for the lifetime of the message loop.
    let state_cell = unsafe { &*ptr };

    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.render_now();
            }
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_TIMER => {
            if wparam.0 == TIMER_TICK_ID {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.bump_1hz_tick();
                    st.render_now();
                }
                return LRESULT(0);
            }
            if wparam.0 == TIMER_EXIT_ID {
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            if w > 0 && h > 0 {
                let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.render_state.dpi_scale = dpi as f32 / 96.0;
                    if let Err(err) = st.renderer.resize(w, h, dpi) {
                        log::warn!("resize failed: {err}");
                    } else {
                        st.render_now();
                    }
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            let dpi = (wparam.0 & 0xFFFF) as u32;
            if dpi > 0 {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.render_state.dpi_scale = dpi as f32 / 96.0;
                    st.renderer.mark_dirty();
                    st.render_now();
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let px = (lparam.0 & 0xFFFF) as i16 as f32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                if !st.tracking_mouse {
                    let mut tme = TRACKMOUSEEVENT {
                        cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                        dwFlags: TME_LEAVE,
                        hwndTrack: hwnd,
                        dwHoverTime: 0,
                    };
                    let _ = unsafe { TrackMouseEvent(&mut tme) };
                    st.tracking_mouse = true;
                }
                let scale = st.render_state.dpi_scale.max(0.5);
                let next_hover = st
                    .renderer
                    .current_layout()
                    .and_then(|l| hit_test(l, px / scale, py / scale));
                if next_hover != st.render_state.hovered {
                    st.render_state.hovered = next_hover;
                    st.render_now();
                }
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.tracking_mouse = false;
                if st.render_state.hovered.is_some() {
                    st.render_state.hovered = None;
                    st.render_now();
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            let vk = wparam.0 as u16;
            if vk == VK_ESCAPE.0 {
                let _ = unsafe { DestroyWindow(hwnd) };
                return LRESULT(0);
            }
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                let mut changed = true;
                match vk {
                    0x37 => {
                        // '7'
                        st.blocks = 7;
                        st.apply_block_mode();
                    }
                    0x38 => {
                        // '8'
                        st.blocks = 8;
                        st.apply_block_mode();
                    }
                    0x53 => {
                        // 'S'
                        st.render_state.stale = !st.render_state.stale;
                    }
                    0x47 => {
                        // 'G'
                        st.gpu_sleep = !st.gpu_sleep;
                        st.apply_gpu_sleep();
                        st.renderer.mark_dirty();
                    }
                    0x4E => {
                        // 'N'
                        st.render_state.night_active = !st.render_state.night_active;
                    }
                    0x49 => {
                        // 'I'
                        st.render_state.interact_active = !st.render_state.interact_active;
                    }
                    0x54 => {
                        // 'T'
                        st.config.theme.name = match st.config.theme.name.as_str() {
                            "steel" => "mono-amber".to_string(),
                            "mono-amber" => "high-contrast".to_string(),
                            _ => "steel".to_string(),
                        };
                    }
                    _ => changed = false,
                }
                if changed {
                    st.render_now();
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_TICK_ID) };
            let _ = unsafe { KillTimer(Some(hwnd), TIMER_EXIT_ID) };
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
