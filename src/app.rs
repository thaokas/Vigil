use std::cell::RefCell;
use std::collections::VecDeque;
use std::ffi::c_void;
use std::mem::size_of;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;
use thiserror::Error;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, EndPaint, InvalidateRect, ScreenToClient, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT, VK_ESCAPE,
};
use windows::Win32::UI::Shell::{ShellExecuteW, ABN_POSCHANGED};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW, GetMessageW,
    GetSystemMetrics, GetWindowLongPtrW, KillTimer, LoadCursorW, MessageBoxW, PostMessageW,
    PostQuitMessage, RegisterClassExW, RegisterWindowMessageW, SetTimer, SetWindowLongPtrW,
    TranslateMessage, UnregisterClassW, CS_DBLCLKS, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
    HTBOTTOM, HTBOTTOMLEFT, HTBOTTOMRIGHT, HTCAPTION, HTCLIENT, HTLEFT, HTRIGHT, HTTOP, HTTOPLEFT,
    HTTOPRIGHT, IDC_ARROW, MA_NOACTIVATE, MB_ICONINFORMATION, MB_OK, MB_TOPMOST, MINMAXINFO, MSG,
    NCCALCSIZE_PARAMS, SIZE_MINIMIZED, SM_CXPADDEDBORDER, SM_CXSIZEFRAME, SM_CYSIZEFRAME,
    SW_SHOWNORMAL, WM_APP, WM_CLOSE, WM_DESTROY, WM_DPICHANGED, WM_ENDSESSION, WM_ERASEBKGND,
    WM_EXITSIZEMOVE, WM_GETMINMAXINFO, WM_KEYDOWN, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MOUSEACTIVATE, WM_MOUSEMOVE, WM_NCCALCSIZE, WM_NCHITTEST, WM_NCMOUSEMOVE, WM_PAINT,
    WM_RBUTTONUP, WM_SETTINGCHANGE, WM_SIZE, WM_TIMER, WNDCLASSEXW, WS_CLIPCHILDREN,
    WS_EX_APPWINDOW, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_OVERLAPPEDWINDOW, WS_POPUP,
};

use crate::config::{
    self, Config, ConfigWatcher, LayoutPreset, ProcSortBy, WindowMode, WINDOW_HEIGHT_MIN,
    WINDOW_WIDTH_MIN,
};
use crate::metrics::sampler::SamplerHandle;
use crate::metrics::{mock_frame, FrameData};
use crate::platform::appbar::{install_appbar_panic_hook, AppBarGuard};
use crate::platform::fullscreen::is_target_monitor_fullscreen;
use crate::platform::hotkey::{handle_hotkey_message, HotkeyManager};
use crate::platform::instance::SingleInstance;
use crate::platform::monitor::{device_name_matches, find_monitor_strict, find_target_monitor};
use crate::platform::power::{handle_system_message, PowerMonitor};
use crate::platform::tray::{
    handle_tray_message, show_context_menu_at_cursor, TrayIcon, TrayNotification,
};
use crate::platform::window::{
    apply_strip_base_styles, apply_windowed_styles, clear_topmost, compute_strip_rect,
    compute_windowed_rect, ensure_topmost, get_window_rect, hide_window, is_window_maximized,
    is_window_minimized, minimize_window, set_click_through, set_window_rect,
    show_window_no_activate, show_window_normal, toggle_maximize_window,
};
use crate::platform::{autostart, MenuState, MonitorRect, PlatformEvent, RectI, TrayAction};
use crate::ui::format::{AlertTracker, STALE_TIMEOUT_SECS};
use crate::ui::layout::hit_test;
use crate::ui::night::AmbientController;
use crate::ui::popup::{client_to_screen_point, PopupController};
use crate::ui::presets::render_preset;
use crate::ui::renderer::D2DRenderer;
use crate::ui::theme::{next_theme_name, normalize_theme_name, resolve_theme};
use crate::ui::{BlockKind, RectF, RenderError, RenderState, Renderer, UiControl};
use crate::util::qpc_now_secs;

/// Win32 window class name for the main VIGIL status strip.
pub const MAIN_WINDOW_CLASS: PCWSTR = w!("VigilMainStripWindow");

const WM_VIGIL_NEW_FRAME: u32 = WM_APP + 0x30;
const WM_VIGIL_PLATFORM_EVENT: u32 = WM_APP + 0x31;
const WM_VIGIL_WAKE: u32 = WM_APP + 0x32;
const WM_MOUSELEAVE: u32 = 0x02A3;

const TIMER_HOUSEKEEPING_ID: usize = 1;
const TIMER_HOUSEKEEPING_MS: u32 = 1000;
const TIMER_UI_FAST_ID: usize = 2;
const TIMER_UI_FAST_MS: u32 = 40;
const TIMER_MOCK_TICK_ID: usize = 3;
const TIMER_MOCK_TICK_MS: u32 = 1000;

const FIRST_SNAPSHOT_WAIT_TIMEOUT: Duration = Duration::from_millis(1500);
const TRAY_TOOLTIP: &str = "VIGIL · 系统仪表盘";

static ABOUT_DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

/// Top-level runtime errors returned by [`run`].
#[derive(Debug, Error)]
pub enum AppError {
    #[error("Win32 API `{api}` failed: {message}")]
    Win32 { api: &'static str, message: String },
    #[error("No display monitor available")]
    NoMonitor,
    #[error("Renderer initialization failed: {0}")]
    Render(#[from] RenderError),
}

/// Fully initialized inputs passed from `main.rs` into [`run`].
pub struct AppLaunch {
    pub config_path: PathBuf,
    pub initial_config: Config,
    pub startup_config_error: Option<String>,
    pub mock_mode: bool,
    pub single_instance: SingleInstance,
}

/// Attempts to notify an already-running VIGIL instance to reveal itself.
///
/// Returns `true` if an existing VIGIL strip window was located and notified.
pub fn notify_existing_instance() -> bool {
    // SAFETY: `MAIN_WINDOW_CLASS` is a valid static NUL-terminated UTF-16 string.
    let Ok(hwnd) = (unsafe { FindWindowW(MAIN_WINDOW_CLASS, None) }) else {
        return false;
    };
    if hwnd.is_invalid() {
        return false;
    }
    // SAFETY: Posting a private `WM_APP` wake message to the existing top-level window.
    unsafe { PostMessageW(Some(hwnd), WM_VIGIL_WAKE, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// Pure four-source visibility condition tracker (T16 §3.2 #1).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VisibilityState {
    pub manual_hidden: bool,
    pub target_fullscreen: bool,
    pub session_locked: bool,
    pub display_off: bool,
}

impl VisibilityState {
    /// Returns `true` when the strip must enter the hidden state.
    pub const fn should_hide(&self) -> bool {
        self.manual_hidden || self.target_fullscreen || self.session_locked || self.display_off
    }

    /// Returns `true` when AppBar work-area reservation should be temporarily released
    /// (manual hide or target-monitor fullscreen).
    pub const fn should_release_appbar(&self) -> bool {
        self.manual_hidden || self.target_fullscreen
    }
}

/// Side-effect plan produced by [`plan_visibility_transition`] for deterministic unit testing.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VisibilityPlan {
    pub next_hidden: bool,
    pub hide_window: bool,
    pub show_window: bool,
    pub hide_popup: bool,
    pub exit_interact: bool,
    pub unregister_appbar: bool,
    pub register_appbar: bool,
    pub set_sampler_paused: Option<bool>,
    pub notify_power_resume: bool,
}

/// Pure state transition function reconciling [`VisibilityState`] against the current window state.
pub fn plan_visibility_transition(
    currently_hidden: bool,
    vis: VisibilityState,
    mode: WindowMode,
    appbar_registered: bool,
    pause_when_hidden: bool,
) -> VisibilityPlan {
    let next_hidden = vis.should_hide();
    let release_appbar = vis.should_release_appbar();

    if !currently_hidden && next_hidden {
        VisibilityPlan {
            next_hidden: true,
            hide_window: true,
            show_window: false,
            hide_popup: true,
            exit_interact: true,
            unregister_appbar: mode == WindowMode::AppBar && release_appbar && appbar_registered,
            register_appbar: false,
            set_sampler_paused: Some(pause_when_hidden),
            notify_power_resume: false,
        }
    } else if currently_hidden && next_hidden {
        VisibilityPlan {
            next_hidden: true,
            hide_window: false,
            show_window: false,
            hide_popup: false,
            exit_interact: false,
            unregister_appbar: mode == WindowMode::AppBar && release_appbar && appbar_registered,
            register_appbar: false,
            set_sampler_paused: Some(pause_when_hidden),
            notify_power_resume: false,
        }
    } else if currently_hidden && !next_hidden {
        VisibilityPlan {
            next_hidden: false,
            hide_window: false,
            show_window: true,
            hide_popup: false,
            exit_interact: false,
            unregister_appbar: false,
            register_appbar: mode == WindowMode::AppBar && !appbar_registered,
            set_sampler_paused: Some(false),
            notify_power_resume: true,
        }
    } else {
        VisibilityPlan {
            next_hidden: false,
            hide_window: false,
            show_window: false,
            hide_popup: false,
            exit_interact: false,
            unregister_appbar: false,
            register_appbar: false,
            set_sampler_paused: None,
            notify_power_resume: false,
        }
    }
}

/// Computes the physical pixel height of the strip on `monitor` from logical DIP `height_px`,
/// clamping safely so it never exceeds half the monitor height.
pub fn compute_physical_strip_height(height_dip: u32, monitor: &MonitorRect) -> i32 {
    let dpi = if monitor.dpi > 0 { monitor.dpi } else { 96 };
    let scale = (dpi as f32 / 96.0).max(0.5);
    let scaled = ((height_dip as f32) * scale).round() as i32;
    let max_h = (monitor.height / 2).max(1);
    scaled.clamp(1, max_h)
}

/// Returns `true` only when short-lived UI animations/debounces require the 40 ms fast timer.
/// During normal steady-state idle this returns `false` (strictly 1 Hz / 0% idle GPU).
pub const fn should_run_fast_ui_timer(
    currently_hidden: bool,
    popup_debouncing: bool,
    danger_pulsing: bool,
    interact_active: bool,
) -> bool {
    !currently_hidden && (popup_debouncing || danger_pulsing || interact_active)
}

/// Executes the full VIGIL GUI lifecycle following `PRODUCT_PLAN.md` §10.4.
pub fn run(launch: AppLaunch) -> Result<(), AppError> {
    let startup_t0 = Instant::now();
    let _single_instance = launch.single_instance;

    let shared_cfg = Arc::new(ArcSwap::from_pointee(launch.initial_config.sanitized()));
    let initial_cfg = shared_cfg.load_full();

    // 1. Start ConfigWatcher before creating the window (events queue up safely until bridged).
    let (event_tx, event_rx) = mpsc::channel::<PlatformEvent>();
    let config_watcher = match ConfigWatcher::start(launch.config_path.clone(), event_tx) {
        Ok(w) => Some(w),
        Err(err) => {
            log::warn!(
                "Failed to start ConfigWatcher on `{}`: {err}",
                launch.config_path.display()
            );
            None
        }
    };

    // 2. Start background sampler thread (unless `--mock`) so its ~250 ms warm-up overlaps with
    //    window + Direct2D creation, minimizing cold-start latency.
    let target_hwnd_atomic = Arc::new(AtomicIsize::new(0));
    let first_frame_signal = Arc::new((Mutex::new(false), Condvar::new()));

    let sampler = if launch.mock_mode {
        None
    } else {
        let hwnd_ref = Arc::clone(&target_hwnd_atomic);
        let ready_ref = Arc::clone(&first_frame_signal);
        let on_new_frame = Box::new(move || {
            let (lock, cv) = &*ready_ref;
            if let Ok(mut ready) = lock.lock() {
                if !*ready {
                    *ready = true;
                    cv.notify_all();
                }
            }
            let raw = hwnd_ref.load(Ordering::Acquire);
            if raw != 0 {
                let hwnd = HWND(raw as *mut c_void);
                // SAFETY: Posting custom `WM_APP` wake notification to our live main HWND.
                let _ =
                    unsafe { PostMessageW(Some(hwnd), WM_VIGIL_NEW_FRAME, WPARAM(0), LPARAM(0)) };
            }
        });
        Some(SamplerHandle::start(
            Arc::clone(&shared_cfg),
            None,
            on_new_frame,
        ))
    };

    // 3. Locate target monitor & compute initial hidden window/strip geometry.
    let monitor = find_target_monitor(&initial_cfg.window.display).ok_or(AppError::NoMonitor)?;
    let is_windowed = initial_cfg.window.mode == WindowMode::Window;
    let phys_h = compute_physical_strip_height(initial_cfg.window.height_px, &monitor);
    let initial_rect = if is_windowed {
        compute_windowed_rect(
            &monitor,
            initial_cfg.window.width_px,
            initial_cfg.window.window_height_px,
            initial_cfg.window.window_x,
            initial_cfg.window.window_y,
        )
    } else {
        compute_strip_rect(&monitor, phys_h, initial_cfg.window.anchor)
    };

    // 4. Register window class and create a **hidden** HWND (zero white flash).
    // SAFETY: Standard Win32 module handle lookup.
    let hinstance: HINSTANCE = unsafe { GetModuleHandleW(None) }
        .map_err(|e| AppError::Win32 {
            api: "GetModuleHandleW",
            message: e.message(),
        })?
        .into();

    let wc = WNDCLASSEXW {
        cbSize: size_of::<WNDCLASSEXW>() as u32,
        style: CS_HREDRAW | CS_VREDRAW | CS_DBLCLKS,
        lpfnWndProc: Some(main_wnd_proc),
        hInstance: hinstance,
        // SAFETY: Standard system arrow cursor.
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW) }.unwrap_or_default(),
        lpszClassName: MAIN_WINDOW_CLASS,
        ..Default::default()
    };

    // SAFETY: `wc` is initialized with valid static class name and `lpfnWndProc`.
    let atom = unsafe { RegisterClassExW(&wc) };
    if atom == 0 {
        let err = unsafe { GetLastError() };
        if err.0 != 1410 {
            return Err(AppError::Win32 {
                api: "RegisterClassExW",
                message: format!("Win32 error {}", err.0),
            });
        }
    }

    let (create_ex, create_style) = if is_windowed {
        (WS_EX_APPWINDOW, WS_OVERLAPPEDWINDOW | WS_CLIPCHILDREN)
    } else {
        (WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE, WS_POPUP)
    };

    // Create initially HIDDEN (no WS_VISIBLE) so the first frame is presented before showing.
    // SAFETY: Window class is registered; dimensions are valid.
    let hwnd = unsafe {
        CreateWindowExW(
            create_ex,
            MAIN_WINDOW_CLASS,
            w!("VIGIL"),
            create_style,
            initial_rect.x,
            initial_rect.y,
            initial_rect.width,
            initial_rect.height,
            None,
            None,
            Some(hinstance),
            None,
        )
    }
    .map_err(|e| AppError::Win32 {
        api: "CreateWindowExW",
        message: e.message(),
    })?;
    let raw_hwnd = hwnd.0 as isize;

    // 5. Apply mode-specific chrome styles.
    if is_windowed {
        apply_windowed_styles(raw_hwnd);
    } else {
        apply_strip_base_styles(raw_hwnd);
    }

    // Register TaskbarCreated message for Explorer restart recovery.
    // SAFETY: Static NUL-terminated wide string.
    let taskbar_created_msg = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

    // 6. Initialize Window / AppBar / Overlay positioning + install panic hook fallback.
    let mut appbar = AppBarGuard::new(raw_hwnd);
    install_appbar_panic_hook(raw_hwnd);

    let strip_rect = match initial_cfg.window.mode {
        WindowMode::Window => {
            set_window_rect(raw_hwnd, initial_rect);
            if initial_cfg.window.always_on_top {
                ensure_topmost(raw_hwnd);
            } else {
                clear_topmost(raw_hwnd);
            }
            initial_rect
        }
        WindowMode::AppBar => match appbar.register(&monitor, phys_h, initial_cfg.window.anchor) {
            Ok(rect) => rect,
            Err(err) => {
                log::warn!(
                    "Initial AppBar registration failed ({err}); falling back to window rect"
                );
                set_window_rect(raw_hwnd, initial_rect);
                initial_rect
            }
        },
        WindowMode::Overlay => {
            set_window_rect(raw_hwnd, initial_rect);
            ensure_topmost(raw_hwnd);
            set_click_through(raw_hwnd, initial_cfg.window.click_through);
            initial_rect
        }
    };

    // 7. Initialize Direct2D / DirectWrite renderer on minimum-power iGPU / WARP.
    // SAFETY: `hwnd` is valid.
    let win_dpi = unsafe { GetDpiForWindow(hwnd) };
    let eff_dpi = if win_dpi > 0 {
        win_dpi
    } else if monitor.dpi > 0 {
        monitor.dpi
    } else {
        96
    };

    let mut renderer = D2DRenderer::new();
    renderer.init(raw_hwnd, eff_dpi)?;
    renderer.resize(strip_rect.width as u32, strip_rect.height as u32, eff_dpi)?;

    // 8. Initialize independent popup window, hotkeys, Win32 tray icon, and power/lock monitor.
    let popup = match PopupController::new() {
        Ok(mut p) => {
            p.set_strip_bounds(initial_cfg.window.anchor, strip_rect.y, strip_rect.height);
            Some(p)
        }
        Err(err) => {
            log::warn!("PopupController initialization failed: {err}");
            None
        }
    };

    let mut hotkeys = HotkeyManager::new(raw_hwnd);
    let hotkey_warnings = hotkeys.register_all(&initial_cfg.hotkeys);

    let tray = match TrayIcon::new(raw_hwnd, TRAY_TOOLTIP) {
        Ok(t) => Some(t),
        Err(err) => {
            log::warn!("TrayIcon registration failed: {err}");
            None
        }
    };

    let power_monitor = match PowerMonitor::register(raw_hwnd) {
        Ok(pm) => Some(pm),
        Err(err) => {
            log::warn!("PowerMonitor registration failed: {err}");
            None
        }
    };

    // Deliver startup balloons (broken config / hotkey conflicts) once tray is up.
    if let Some(ref err_msg) = launch.startup_config_error {
        log::warn!("Startup config error (using defaults): {err_msg}");
        if let Some(ref t) = tray {
            t.show_balloon("VIGIL 配置解析失败（已使用默认配置）", err_msg);
        }
    }
    if !hotkey_warnings.is_empty() {
        let joined = hotkey_warnings.join("\n");
        if let Some(ref t) = tray {
            t.show_balloon("VIGIL 全局热键提示", &joined);
        }
    }

    // 9. Bridge ConfigWatcher mpsc channel into main window messages (0% idle CPU).
    let pending_events = Arc::new(Mutex::new(VecDeque::<PlatformEvent>::new()));
    let event_bridge = spawn_event_bridge(event_rx, Arc::clone(&pending_events), raw_hwnd);

    // 10. Wait for the first real snapshot before showing the window (zero blank flash, §10.4).
    let mock_data = if launch.mock_mode {
        let mut mf = mock_frame();
        mf.snap.ts_qpc_secs = qpc_now_secs();
        Some(mf)
    } else {
        wait_for_first_snapshot(&first_frame_signal, FIRST_SNAPSHOT_WAIT_TIMEOUT);
        None
    };

    // Enable live sampler notifications now that the window exists.
    target_hwnd_atomic.store(raw_hwnd, Ordering::Release);

    let now_qpc = qpc_now_secs();
    let mut ambient = AmbientController::new();
    ambient.set_oled_epoch(now_qpc);

    let render_state = RenderState {
        dpi_scale: (eff_dpi as f32 / 96.0).max(0.5),
        ..RenderState::default()
    };

    let app_state = Box::new(RefCell::new(AppState {
        hwnd,
        raw_hwnd,
        config_path: launch.config_path,
        shared_cfg,
        sampler,
        mock_data,
        config_watcher,
        event_bridge: Some(event_bridge),
        pending_events,
        renderer,
        popup,
        appbar,
        tray,
        hotkeys: Some(hotkeys),
        power_monitor,
        alert_tracker: AlertTracker::new(),
        ambient,
        render_state,
        current_monitor: monitor,
        strip_rect,
        vis: VisibilityState::default(),
        currently_hidden: false,
        tracking_mouse: false,
        fast_timer_running: false,
        repositioning_appbar: false,
        housekeeping_ticks: 0,
        last_resume_qpc: now_qpc,
        taskbar_created_msg,
        shutdown_done: false,
    }));

    // Render the very first real frame while STILL HIDDEN, then show cleanly!
    {
        let mut st = app_state.borrow_mut();
        st.render_current(true);
        let cfg = st.shared_cfg.load_full();
        if cfg.window.mode == WindowMode::Window {
            show_window_normal(st.raw_hwnd);
        } else if cfg.window.hide_on_fullscreen
            && is_target_monitor_fullscreen(&st.current_monitor, st.raw_hwnd)
        {
            st.vis.target_fullscreen = true;
            st.reconcile_visibility();
        } else {
            show_window_no_activate(st.raw_hwnd);
        }
        log::info!(
            "VIGIL ready in {:.1} ms (mode={:?}, display='{}', rect={}x{} @ {} DPI, adapter='{}', mock={})",
            startup_t0.elapsed().as_secs_f64() * 1000.0,
            cfg.window.mode,
            st.current_monitor.device_name,
            st.strip_rect.width,
            st.strip_rect.height,
            eff_dpi,
            st.renderer.adapter_name(),
            launch.mock_mode,
        );
    }

    let state_ptr = Box::into_raw(app_state);
    // SAFETY: Storing valid boxed pointer into GWLP_USERDATA; reclaimed after GetMessageW loop ends.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
        let _ = SetTimer(
            Some(hwnd),
            TIMER_HOUSEKEEPING_ID,
            TIMER_HOUSEKEEPING_MS,
            None,
        );
        if launch.mock_mode {
            let _ = SetTimer(Some(hwnd), TIMER_MOCK_TICK_ID, TIMER_MOCK_TICK_MS, None);
        }
        // Drain any events that arrived during startup before the message loop began.
        let _ = PostMessageW(Some(hwnd), WM_VIGIL_PLATFORM_EVENT, WPARAM(0), LPARAM(0));
    }

    // 11. Standard blocking Win32 message loop (0% CPU between 1 Hz frame ticks).
    let mut msg = MSG::default();
    // SAFETY: Standard Win32 message pump.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        target_hwnd_atomic.store(0, Ordering::Release);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }

    // Reclaim AppState and guarantee deterministic cleanup before unregistering class.
    // SAFETY: Pointer was created via `Box::into_raw` and detached from HWND above.
    let mut app_state = unsafe { Box::from_raw(state_ptr) };
    {
        let st = app_state.get_mut();
        st.shutdown_subsystems();
        if let Some(handle) = st.event_bridge.take() {
            let _ = handle.join();
        }
    }
    drop(app_state);

    // SAFETY: Main window is destroyed and all state dropped.
    unsafe {
        let _ = UnregisterClassW(MAIN_WINDOW_CLASS, Some(hinstance));
    }

    log::info!("VIGIL exited cleanly");
    Ok(())
}

fn wait_for_first_snapshot(signal: &(Mutex<bool>, Condvar), timeout: Duration) {
    let (lock, cv) = signal;
    let Ok(mut ready) = lock.lock() else {
        return;
    };
    let deadline = Instant::now() + timeout;
    while !*ready {
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            log::warn!(
                "Timed out after {} ms waiting for first sampler snapshot; showing strip with initial data",
                timeout.as_millis()
            );
            break;
        }
        match cv.wait_timeout(ready, rem) {
            Ok((guard, wait_res)) => {
                ready = guard;
                if wait_res.timed_out() {
                    break;
                }
            }
            Err(_) => break,
        }
    }
}

fn spawn_event_bridge(
    rx: mpsc::Receiver<PlatformEvent>,
    queue: Arc<Mutex<VecDeque<PlatformEvent>>>,
    raw_hwnd: isize,
) -> JoinHandle<()> {
    thread::Builder::new()
        .name("vigil-event-bridge".to_string())
        .spawn(move || {
            while let Ok(ev) = rx.recv() {
                if let Ok(mut q) = queue.lock() {
                    q.push_back(ev);
                }
                if raw_hwnd != 0 {
                    let hwnd = HWND(raw_hwnd as *mut c_void);
                    // SAFETY: Posting custom `WM_APP` wake signal to the UI window.
                    let _ = unsafe {
                        PostMessageW(Some(hwnd), WM_VIGIL_PLATFORM_EVENT, WPARAM(0), LPARAM(0))
                    };
                }
            }
        })
        .expect("failed to spawn vigil-event-bridge thread")
}

struct AppState {
    hwnd: HWND,
    raw_hwnd: isize,
    config_path: PathBuf,
    shared_cfg: Arc<ArcSwap<Config>>,
    sampler: Option<SamplerHandle>,
    mock_data: Option<FrameData>,
    config_watcher: Option<ConfigWatcher>,
    event_bridge: Option<JoinHandle<()>>,
    pending_events: Arc<Mutex<VecDeque<PlatformEvent>>>,

    renderer: D2DRenderer,
    popup: Option<PopupController>,
    appbar: AppBarGuard,
    tray: Option<TrayIcon>,
    hotkeys: Option<HotkeyManager>,
    power_monitor: Option<PowerMonitor>,

    alert_tracker: AlertTracker,
    ambient: AmbientController,
    render_state: RenderState,
    current_monitor: MonitorRect,
    strip_rect: RectI,

    vis: VisibilityState,
    currently_hidden: bool,
    tracking_mouse: bool,
    fast_timer_running: bool,
    repositioning_appbar: bool,
    housekeeping_ticks: u64,
    last_resume_qpc: f64,
    taskbar_created_msg: u32,
    shutdown_done: bool,
}

impl AppState {
    fn current_frame(&self) -> Arc<FrameData> {
        if let Some(ref sampler) = self.sampler {
            sampler.latest()
        } else if let Some(ref mf) = self.mock_data {
            Arc::new(mf.clone())
        } else {
            Arc::new(FrameData::default())
        }
    }

    fn menu_state(&self) -> MenuState {
        let cfg = self.shared_cfg.load();
        MenuState {
            visible: !self.vis.manual_hidden && !self.currently_hidden,
            window_mode: cfg.window.mode,
            preset: cfg.layout.preset,
            theme_name: cfg.theme.name.clone(),
            always_on_top: cfg.window.always_on_top,
            autostart_enabled: autostart::is_enabled(),
        }
    }

    fn persist_config(&self, cfg: &Config) {
        if let Err(err) = config::save_config(&self.config_path, cfg) {
            log::warn!(
                "Failed to persist config to `{}`: {err}",
                self.config_path.display()
            );
        }
    }

    fn capture_windowed_bounds_to_cfg(&mut self, persist: bool) {
        let cfg = self.shared_cfg.load_full();
        if cfg.window.mode != WindowMode::Window
            || is_window_minimized(self.raw_hwnd)
            || is_window_maximized(self.raw_hwnd)
        {
            return;
        }
        let Some(rc) = get_window_rect(self.raw_hwnd) else {
            return;
        };
        if rc.width < 200 || rc.height < 120 {
            return;
        }
        let scale = self.render_state.dpi_scale.max(0.5);
        let logical_w = ((rc.width as f32) / scale).round() as u32;
        let logical_h = ((rc.height as f32) / scale).round() as u32;

        let mut updated = (*cfg).clone();
        updated.window.width_px = logical_w;
        updated.window.window_height_px = logical_h;
        updated.window.window_x = Some(rc.x);
        updated.window.window_y = Some(rc.y);
        updated.sanitize();
        if updated != *cfg {
            self.shared_cfg.store(Arc::new(updated.clone()));
            self.strip_rect = rc;
            if persist {
                self.persist_config(&updated);
            }
        }
    }

    fn update_fast_timer(&mut self) {
        let popup_debouncing = self.popup.as_ref().is_some_and(|p| p.is_debouncing());
        let danger_pulsing = self.render_state.danger_pulse_alpha.is_some();
        let interact_active = self.ambient.is_interact_active();
        let need_fast = should_run_fast_ui_timer(
            self.currently_hidden,
            popup_debouncing,
            danger_pulsing,
            interact_active,
        );

        if need_fast && !self.fast_timer_running {
            // SAFETY: Valid main HWND.
            let _ = unsafe { SetTimer(Some(self.hwnd), TIMER_UI_FAST_ID, TIMER_UI_FAST_MS, None) };
            self.fast_timer_running = true;
        } else if !need_fast && self.fast_timer_running {
            // SAFETY: Valid main HWND.
            let _ = unsafe { KillTimer(Some(self.hwnd), TIMER_UI_FAST_ID) };
            self.fast_timer_running = false;
        }
    }

    fn render_current(&mut self, force: bool) {
        if self.currently_hidden || self.shutdown_done {
            return;
        }

        let cfg = self.shared_cfg.load_full();
        let frame = self.current_frame();
        let now_qpc = qpc_now_secs();
        let local_hour = current_local_hour();

        // Evaluate alerts and staleness (with post-resume grace window so waking from sleep/unhide
        // never flashes STALE before the first fresh snapshot arrives).
        let alerts = self.alert_tracker.update(&frame.snap, now_qpc, &cfg.alerts);
        let since_resume = (now_qpc - self.last_resume_qpc).max(0.0);
        let stale_now = frame.snap.stale
            || (self.alert_tracker.is_stale() && since_resume > STALE_TIMEOUT_SECS);
        self.render_state.stale = stale_now;

        let any_danger = !stale_now && alerts.any_danger();
        let interact_expired = self.ambient.update_render_state(
            &mut self.render_state,
            &cfg,
            local_hour,
            any_danger,
            now_qpc,
        );
        if interact_expired {
            self.on_interact_exited(&cfg);
        }

        if force {
            self.renderer.mark_dirty();
        }

        let res = render_preset(&mut self.renderer, &frame, &cfg, &self.render_state);
        if let Err(RenderError::DeviceLost { hresult }) = res {
            log::warn!("D2DRenderer device lost ({hresult:#010x}); attempting recovery");
            if let Err(rec_err) = self.renderer.recover() {
                log::error!("D2DRenderer recovery failed: {rec_err}");
            } else if let Err(retry_err) =
                render_preset(&mut self.renderer, &frame, &cfg, &self.render_state)
            {
                log::warn!("D2DRenderer retry after recovery failed: {retry_err}");
            }
        } else if let Err(err) = res {
            log::warn!("D2DRenderer render error: {err}");
        }

        // Keep independent popup synchronized at 1 Hz when visible (e.g. live 32-core heatmap).
        let theme = resolve_theme(&cfg.theme, self.render_state.night_active);
        if let Some(popup) = self.popup.as_mut() {
            if popup.is_visible() || popup.is_debouncing() {
                popup.tick(&frame, &theme);
            }
        }

        self.update_fast_timer();
    }

    fn reconcile_visibility(&mut self) {
        if self.shutdown_done {
            return;
        }
        let cfg = self.shared_cfg.load_full();
        let plan = plan_visibility_transition(
            self.currently_hidden,
            self.vis,
            cfg.window.mode,
            self.appbar.is_registered(),
            cfg.sampling.pause_when_hidden,
        );

        if plan.hide_popup {
            if let Some(popup) = self.popup.as_mut() {
                popup.hide_immediately();
            }
            self.render_state.hovered = None;
        }

        if plan.exit_interact && self.ambient.is_interact_active() {
            self.ambient.exit_interact();
            self.render_state.interact_active = false;
            if cfg.window.mode == WindowMode::Overlay {
                set_click_through(self.raw_hwnd, cfg.window.click_through);
            }
        }

        if plan.hide_window {
            hide_window(self.raw_hwnd);
        }

        if plan.unregister_appbar {
            self.appbar.unregister();
        }

        if let Some(paused) = plan.set_sampler_paused {
            if let Some(ref sampler) = self.sampler {
                if plan.notify_power_resume {
                    sampler.notify_power_resume();
                }
                sampler.set_paused(paused);
            }
        }

        self.currently_hidden = plan.next_hidden;

        if plan.show_window {
            // Re-sync monitor & AppBar/Overlay before revealing.
            self.last_resume_qpc = qpc_now_secs();
            self.alert_tracker.reset();
            self.renderer.reset_alerts();
            self.ambient.reset();
            if cfg.window.mode == WindowMode::Window {
                self.render_current(true);
                show_window_normal(self.raw_hwnd);
            } else {
                self.sync_geometry(plan.register_appbar);
                self.render_current(true);
                show_window_no_activate(self.raw_hwnd);
            }
        }

        self.update_fast_timer();
    }

    fn sync_geometry(&mut self, force_reposition: bool) {
        if self.shutdown_done || self.repositioning_appbar {
            return;
        }

        let cfg = self.shared_cfg.load_full();
        let Some(monitor) = find_target_monitor(&cfg.window.display) else {
            log::warn!("sync_geometry: no display monitor available");
            return;
        };

        if cfg.window.mode == WindowMode::Window {
            if self.appbar.is_registered() {
                self.appbar.unregister();
            }
            let desired_rect = compute_windowed_rect(
                &monitor,
                cfg.window.width_px,
                cfg.window.window_height_px,
                cfg.window.window_x,
                cfg.window.window_y,
            );
            self.current_monitor = monitor.clone();
            if force_reposition {
                set_window_rect(self.raw_hwnd, desired_rect);
                if cfg.window.always_on_top {
                    ensure_topmost(self.raw_hwnd);
                } else {
                    clear_topmost(self.raw_hwnd);
                }
                self.strip_rect = desired_rect;
            }
            let win_dpi = unsafe { GetDpiForWindow(self.hwnd) };
            let eff_dpi = if win_dpi > 0 { win_dpi } else { 96 };
            self.render_state.dpi_scale = (eff_dpi as f32 / 96.0).max(0.5);
            self.render_state.window_maximized = is_window_maximized(self.raw_hwnd);
            if let Some(rc) = get_window_rect(self.raw_hwnd) {
                if rc.width > 0 && rc.height > 0 {
                    let _ = self
                        .renderer
                        .resize(rc.width as u32, rc.height as u32, eff_dpi);
                }
            }
            if !self.currently_hidden {
                self.render_current(true);
            }
            return;
        }

        let phys_h = compute_physical_strip_height(cfg.window.height_px, &monitor);
        let desired_rect = compute_strip_rect(&monitor, phys_h, cfg.window.anchor);
        let monitor_changed = monitor != self.current_monitor;
        let rect_changed = desired_rect != self.strip_rect;

        if !force_reposition && !monitor_changed && !rect_changed {
            return;
        }

        self.current_monitor = monitor.clone();
        self.repositioning_appbar = true;

        let new_rect = match cfg.window.mode {
            WindowMode::Window => unreachable!(),
            WindowMode::AppBar => {
                if self.currently_hidden && self.vis.should_release_appbar() {
                    if self.appbar.is_registered() {
                        self.appbar.unregister();
                    }
                    desired_rect
                } else {
                    let res = if self.appbar.is_registered() {
                        self.appbar.reposition(&monitor, phys_h, cfg.window.anchor)
                    } else {
                        self.appbar.register(&monitor, phys_h, cfg.window.anchor)
                    };
                    match res {
                        Ok(rect) => rect,
                        Err(err) => {
                            log::warn!(
                                "AppBar register/reposition failed ({err}); applying fallback rect"
                            );
                            set_window_rect(self.raw_hwnd, desired_rect);
                            desired_rect
                        }
                    }
                }
            }
            WindowMode::Overlay => {
                if self.appbar.is_registered() {
                    self.appbar.unregister();
                }
                set_window_rect(self.raw_hwnd, desired_rect);
                ensure_topmost(self.raw_hwnd);
                set_click_through(
                    self.raw_hwnd,
                    cfg.window.click_through && !self.ambient.is_interact_active(),
                );
                desired_rect
            }
        };

        self.repositioning_appbar = false;
        self.strip_rect = new_rect;

        // SAFETY: Valid main HWND.
        let win_dpi = unsafe { GetDpiForWindow(self.hwnd) };
        let eff_dpi = if win_dpi > 0 {
            win_dpi
        } else if monitor.dpi > 0 {
            monitor.dpi
        } else {
            96
        };
        self.render_state.dpi_scale = (eff_dpi as f32 / 96.0).max(0.5);

        if let Some(popup) = self.popup.as_mut() {
            popup.hide_immediately();
            popup.set_strip_bounds(cfg.window.anchor, new_rect.y, new_rect.height);
        }

        if let Err(err) =
            self.renderer
                .resize(new_rect.width as u32, new_rect.height as u32, eff_dpi)
        {
            log::warn!("Renderer resize in sync_geometry failed: {err}");
        }

        if !self.currently_hidden {
            self.render_current(true);
        }
    }

    fn switch_window_mode(&mut self, target_mode: WindowMode) {
        let old_cfg = self.shared_cfg.load_full();
        if old_cfg.window.mode == target_mode {
            return;
        }

        let mut updated = (*old_cfg).clone();
        updated.window.mode = target_mode;
        self.shared_cfg.store(Arc::new(updated.clone()));

        // Exit transient Overlay interact state when switching modes.
        self.ambient.exit_interact();
        self.render_state.interact_active = false;
        self.render_state.hovered = None;
        if let Some(popup) = self.popup.as_mut() {
            popup.hide_immediately();
        }

        match target_mode {
            WindowMode::Window => {
                self.appbar.unregister();
                set_click_through(self.raw_hwnd, false);
                apply_windowed_styles(self.raw_hwnd);
                if updated.window.always_on_top {
                    ensure_topmost(self.raw_hwnd);
                } else {
                    clear_topmost(self.raw_hwnd);
                }
                self.vis.target_fullscreen = false;
            }
            WindowMode::Overlay => {
                self.appbar.unregister();
                apply_strip_base_styles(self.raw_hwnd);
                set_click_through(self.raw_hwnd, updated.window.click_through);
                ensure_topmost(self.raw_hwnd);
            }
            WindowMode::AppBar => {
                apply_strip_base_styles(self.raw_hwnd);
                set_click_through(self.raw_hwnd, false);
                clear_topmost(self.raw_hwnd);
            }
        }

        self.sync_geometry(true);
        if target_mode == WindowMode::Window && !self.currently_hidden {
            show_window_normal(self.raw_hwnd);
        }
        self.persist_config(&updated);
        log::info!("Switched window mode to {:?}", target_mode);
    }

    fn set_theme_name(&mut self, name: &str) {
        let canonical = normalize_theme_name(name).to_string();
        let old_cfg = self.shared_cfg.load_full();
        if old_cfg.theme.name.eq_ignore_ascii_case(&canonical) {
            return;
        }
        let mut updated = (*old_cfg).clone();
        updated.theme.name = canonical;
        self.shared_cfg.store(Arc::new(updated.clone()));
        self.render_current(true);
        self.persist_config(&updated);
        log::info!("Switched theme to '{}'", updated.theme.name);
    }

    fn toggle_always_on_top(&mut self) {
        let old_cfg = self.shared_cfg.load_full();
        let mut updated = (*old_cfg).clone();
        updated.window.always_on_top = !updated.window.always_on_top;
        self.shared_cfg.store(Arc::new(updated.clone()));
        if updated.window.mode == WindowMode::Window {
            if updated.window.always_on_top {
                ensure_topmost(self.raw_hwnd);
            } else {
                clear_topmost(self.raw_hwnd);
            }
        }
        self.render_current(true);
        self.persist_config(&updated);
        log::info!("Window always_on_top={}", updated.window.always_on_top);
    }

    fn set_proc_sort(&mut self, sort_by: ProcSortBy) {
        let old_cfg = self.shared_cfg.load_full();
        if old_cfg.proc.sort_by == sort_by {
            return;
        }
        let mut updated = (*old_cfg).clone();
        updated.proc.sort_by = sort_by;
        self.shared_cfg.store(Arc::new(updated.clone()));
        self.render_current(true);
        self.persist_config(&updated);
        log::info!("Switched process sort_by to {:?}", sort_by);
    }

    fn toggle_interact_mode(&mut self) {
        let cfg = self.shared_cfg.load_full();
        if cfg.window.mode != WindowMode::Overlay || self.currently_hidden {
            return;
        }

        if self.ambient.is_interact_active() {
            self.ambient.exit_interact();
            self.on_interact_exited(&cfg);
            self.render_current(true);
        } else {
            let now_qpc = qpc_now_secs();
            self.ambient.enter_interact(now_qpc);
            // Clear any stale Esc press edge bit before polling.
            // SAFETY: `GetAsyncKeyState` is safe to call from any thread.
            let _ = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) };
            set_click_through(self.raw_hwnd, false);
            self.render_state.interact_active = true;
            self.render_current(true);
            log::info!("Overlay interactive mode enabled");
        }
    }

    fn on_interact_exited(&mut self, cfg: &Config) {
        self.render_state.interact_active = false;
        self.render_state.hovered = None;
        if let Some(popup) = self.popup.as_mut() {
            popup.hide_immediately();
        }
        if cfg.window.mode == WindowMode::Overlay {
            set_click_through(self.raw_hwnd, cfg.window.click_through);
        }
        log::info!(
            "Overlay interactive mode exited; click-through={}",
            cfg.window.click_through
        );
    }

    fn on_housekeeping_tick(&mut self) {
        if self.shutdown_done {
            return;
        }
        self.housekeeping_ticks = self.housekeeping_ticks.wrapping_add(1);
        let cfg = self.shared_cfg.load_full();

        // 1. Hotplug fallback recovery (only for docked AppBar/Overlay modes).
        if cfg.window.mode != WindowMode::Window
            && !cfg.window.display.trim().is_empty()
            && !device_name_matches(&self.current_monitor.device_name, &cfg.window.display)
            && find_monitor_strict(&cfg.window.display).is_some()
        {
            log::info!(
                "Configured display '{}' reappeared; restoring geometry",
                cfg.window.display
            );
            self.sync_geometry(true);
        }

        // 2. Per-monitor fullscreen check at 1 Hz (only applies in docked AppBar/Overlay modes).
        let next_fs = if cfg.window.mode != WindowMode::Window && cfg.window.hide_on_fullscreen {
            is_target_monitor_fullscreen(&self.current_monitor, self.raw_hwnd)
        } else {
            false
        };
        if next_fs != self.vis.target_fullscreen {
            log::info!("Target monitor fullscreen state changed: {next_fs}");
            self.vis.target_fullscreen = next_fs;
            self.reconcile_visibility();
        }

        if self.currently_hidden {
            return;
        }

        // 3. Low-frequency Overlay topmost self-healing (default every 10 s).
        if cfg.window.mode == WindowMode::Overlay
            && cfg.window.topmost_recheck_secs > 0
            && self
                .housekeeping_ticks
                .is_multiple_of(cfg.window.topmost_recheck_secs)
        {
            ensure_topmost(self.raw_hwnd);
        }

        // 4. Refresh ambient state (night window, OLED shift, interact timeout, stale timeout).
        let now_qpc = qpc_now_secs();
        let prev_night = self.render_state.night_active;
        let prev_oled = self.render_state.oled_offset;
        let prev_interact = self.render_state.interact_active;

        let expired = self.ambient.update_render_state(
            &mut self.render_state,
            &cfg,
            current_local_hour(),
            self.alert_tracker.alerts().any_danger(),
            now_qpc,
        );
        if expired {
            self.on_interact_exited(&cfg);
        }

        // Check staleness even if sampler stopped emitting WM_VIGIL_NEW_FRAME.
        let frame = self.current_frame();
        let _ = self.alert_tracker.update(&frame.snap, now_qpc, &cfg.alerts);
        let since_resume = (now_qpc - self.last_resume_qpc).max(0.0);
        let stale_now = frame.snap.stale
            || (self.alert_tracker.is_stale() && since_resume > STALE_TIMEOUT_SECS);
        let stale_changed = stale_now != self.render_state.stale;

        if expired
            || stale_changed
            || prev_night != self.render_state.night_active
            || prev_oled != self.render_state.oled_offset
            || prev_interact != self.render_state.interact_active
        {
            self.render_current(false);
        }
    }

    fn on_fast_ui_tick(&mut self) {
        if self.currently_hidden || self.shutdown_done {
            self.update_fast_timer();
            return;
        }

        let cfg = self.shared_cfg.load_full();
        let now_qpc = qpc_now_secs();

        // 1. Poll Escape key while Overlay interactive mode is active (window has WS_EX_NOACTIVATE
        //    so WM_KEYDOWN alone will not fire when another application retains keyboard focus).
        if self.ambient.is_interact_active() {
            // SAFETY: `GetAsyncKeyState` is safe to invoke on the UI thread.
            let esc_state = unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 };
            if (esc_state & 0x8001) != 0 {
                self.ambient.exit_interact();
                self.on_interact_exited(&cfg);
                self.render_current(true);
                return;
            }
        }

        // 2. Drive hover popup 200 ms show / 80 ms hide debounce.
        let frame = self.current_frame();
        let theme = resolve_theme(&cfg.theme, self.render_state.night_active);
        if let Some(popup) = self.popup.as_mut() {
            if popup.is_debouncing() {
                popup.tick(&frame, &theme);
            }
        }

        // 3. Drive danger breathing pulse (1.2 s sine for 10 s, then silent) and interact timeout.
        let prev_pulse = self.render_state.danger_pulse_alpha;
        let any_danger = !self.render_state.stale && self.alert_tracker.alerts().any_danger();
        let expired = self.ambient.update_render_state(
            &mut self.render_state,
            &cfg,
            current_local_hour(),
            any_danger,
            now_qpc,
        );
        if expired {
            self.on_interact_exited(&cfg);
            self.render_current(true);
            return;
        }

        if prev_pulse != self.render_state.danger_pulse_alpha {
            self.render_current(false);
        } else {
            self.update_fast_timer();
        }
    }

    fn on_mock_tick(&mut self) {
        if self.currently_hidden || self.shutdown_done {
            return;
        }
        if let Some(mf) = self.mock_data.as_mut() {
            mf.snap.seq = mf.snap.seq.saturating_add(1);
            mf.snap.ts_qpc_secs = qpc_now_secs();
            mf.snap.uptime_s = mf.snap.uptime_s.saturating_add(1);
            let wt = &mut mf.snap.wall_time;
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
        self.render_current(false);
    }

    fn drain_platform_events(&mut self) {
        loop {
            let next = self
                .pending_events
                .lock()
                .ok()
                .and_then(|mut q| q.pop_front());
            let Some(ev) = next else {
                break;
            };
            self.handle_platform_event(ev);
            if self.shutdown_done {
                break;
            }
        }
    }

    fn handle_platform_event(&mut self, event: PlatformEvent) {
        match event {
            PlatformEvent::HotkeyToggleInteract => self.toggle_interact_mode(),
            PlatformEvent::HotkeyToggleVisible => {
                self.vis.manual_hidden = !self.vis.manual_hidden;
                self.reconcile_visibility();
            }
            PlatformEvent::HotkeyQuit => self.request_quit(),
            PlatformEvent::Tray(action) => self.handle_tray_action(action),
            PlatformEvent::ConfigReloaded(new_cfg) => self.apply_config_reload(*new_cfg),
            PlatformEvent::ConfigError(err_msg) => self.handle_config_error(err_msg),
            PlatformEvent::SessionLocked(locked) => {
                log::info!("Session lock state changed: {locked}");
                self.vis.session_locked = locked;
                self.reconcile_visibility();
            }
            PlatformEvent::DisplayPowerOff(off) => {
                log::info!("Console display power-off state changed: {off}");
                self.vis.display_off = off;
                self.reconcile_visibility();
            }
            PlatformEvent::PowerResumed => {
                log::info!("System power resumed; resetting sampler differential baselines");
                self.last_resume_qpc = qpc_now_secs();
                if let Some(ref sampler) = self.sampler {
                    sampler.notify_power_resume();
                }
                self.alert_tracker.reset();
                self.renderer.reset_alerts();
                self.ambient.reset();
                self.sync_geometry(false);
            }
            PlatformEvent::DisplayChanged => {
                log::info!("WM_DISPLAYCHANGE received; recalculating monitor geometry");
                self.sync_geometry(true);
            }
            PlatformEvent::AppBarPosChanged => {
                log::info!("ABN_POSCHANGED received; repositioning AppBar");
                self.sync_geometry(true);
            }
        }
    }

    fn handle_tray_action(&mut self, action: TrayAction) {
        match action {
            TrayAction::ToggleVisible => {
                self.vis.manual_hidden = !self.vis.manual_hidden;
                self.reconcile_visibility();
            }
            TrayAction::ToggleAlwaysOnTop => self.toggle_always_on_top(),
            TrayAction::ToggleWindowMode => {
                let cur = self.shared_cfg.load().window.mode;
                let next = match cur {
                    WindowMode::Window => WindowMode::AppBar,
                    WindowMode::AppBar => WindowMode::Overlay,
                    WindowMode::Overlay => WindowMode::Window,
                };
                self.switch_window_mode(next);
            }
            TrayAction::SetWindowMode(mode) => self.switch_window_mode(mode),
            TrayAction::SetPreset(preset) => self.set_layout_preset(preset),
            TrayAction::SetTheme(theme) => self.set_theme_name(&theme),
            TrayAction::ToggleAutostart => self.toggle_autostart(),
            TrayAction::OpenConfig => self.open_config_file(),
            TrayAction::ReloadConfig => self.reload_config_manually(),
            TrayAction::About => self.show_about_dialog(),
            TrayAction::Quit => self.request_quit(),
        }
    }

    fn set_layout_preset(&mut self, preset: LayoutPreset) {
        let old_cfg = self.shared_cfg.load_full();
        if old_cfg.layout.preset == preset {
            return;
        }
        let mut updated = (*old_cfg).clone();
        updated.layout.preset = preset;
        self.shared_cfg.store(Arc::new(updated));

        self.render_state.hovered = None;
        if let Some(popup) = self.popup.as_mut() {
            popup.hide_immediately();
        }
        self.render_current(true);
        log::info!("Switched layout preset to {:?}", preset);
    }

    fn toggle_autostart(&mut self) {
        let res = if autostart::is_enabled() {
            autostart::uninstall()
        } else {
            match std::env::current_exe() {
                Ok(exe) => autostart::install(&exe),
                Err(err) => {
                    log::warn!("Failed to resolve current_exe for autostart: {err}");
                    if let Some(ref tray) = self.tray {
                        tray.show_balloon("VIGIL 开机自启设置失败", &err.to_string());
                    }
                    return;
                }
            }
        };

        if let Err(err) = res {
            log::warn!("Autostart toggle failed: {err}");
            if let Some(ref tray) = self.tray {
                tray.show_balloon("VIGIL 开机自启设置失败", &err.to_string());
            }
        } else {
            log::info!("Autostart enabled={}", autostart::is_enabled());
        }
    }

    fn open_config_file(&mut self) {
        if !self.config_path.exists() {
            let _ = config::load_or_create(&self.config_path);
        }
        let path_w: Vec<u16> = self
            .config_path
            .as_os_str()
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: Valid UTF-16 NUL-terminated path passed to ShellExecuteW("open").
        let ret = unsafe {
            ShellExecuteW(
                None,
                w!("open"),
                PCWSTR(path_w.as_ptr()),
                None,
                None,
                SW_SHOWNORMAL,
            )
        };
        if (ret.0 as isize) <= 32 {
            log::warn!(
                "ShellExecuteW failed to open `{}` (code={})",
                self.config_path.display(),
                ret.0 as isize
            );
            if let Some(ref tray) = self.tray {
                tray.show_balloon(
                    "VIGIL 无法打开配置",
                    &format!("请手动打开：{}", self.config_path.display()),
                );
            }
        }
    }

    fn reload_config_manually(&mut self) {
        match config::load_or_create(&self.config_path) {
            Ok((cfg, None)) => self.apply_config_reload(cfg),
            Ok((_, Some(err_msg))) => self.handle_config_error(err_msg),
            Err(err) => self.handle_config_error(format!("读取配置文件失败: {err}")),
        }
    }

    fn apply_config_reload(&mut self, new_cfg: Config) {
        let new_cfg = new_cfg.sanitized();
        let old_cfg = self.shared_cfg.load_full();
        self.shared_cfg.store(Arc::new(new_cfg.clone()));

        // 1. Re-register global hotkeys if bindings changed.
        if old_cfg.hotkeys != new_cfg.hotkeys {
            if let Some(hk) = self.hotkeys.as_mut() {
                let warnings = hk.reload(&new_cfg.hotkeys);
                if !warnings.is_empty() {
                    if let Some(ref tray) = self.tray {
                        tray.show_balloon("VIGIL 全局热键冲突提示", &warnings.join("\n"));
                    }
                }
            }
        }

        // 2. Apply window mode or geometry changes.
        if old_cfg.window.mode != new_cfg.window.mode {
            self.ambient.exit_interact();
            self.render_state.interact_active = false;
            match new_cfg.window.mode {
                WindowMode::Window => {
                    self.appbar.unregister();
                    set_click_through(self.raw_hwnd, false);
                    apply_windowed_styles(self.raw_hwnd);
                    if new_cfg.window.always_on_top {
                        ensure_topmost(self.raw_hwnd);
                    } else {
                        clear_topmost(self.raw_hwnd);
                    }
                    self.vis.target_fullscreen = false;
                }
                WindowMode::Overlay => {
                    self.appbar.unregister();
                    apply_strip_base_styles(self.raw_hwnd);
                    set_click_through(self.raw_hwnd, new_cfg.window.click_through);
                    ensure_topmost(self.raw_hwnd);
                }
                WindowMode::AppBar => {
                    apply_strip_base_styles(self.raw_hwnd);
                    set_click_through(self.raw_hwnd, false);
                    clear_topmost(self.raw_hwnd);
                }
            }
            self.sync_geometry(true);
            if new_cfg.window.mode == WindowMode::Window && !self.currently_hidden {
                show_window_normal(self.raw_hwnd);
            }
        } else if new_cfg.window.mode == WindowMode::Window {
            if old_cfg.window.always_on_top != new_cfg.window.always_on_top {
                if new_cfg.window.always_on_top {
                    ensure_topmost(self.raw_hwnd);
                } else {
                    clear_topmost(self.raw_hwnd);
                }
            }
            if old_cfg.window.width_px != new_cfg.window.width_px
                || old_cfg.window.window_height_px != new_cfg.window.window_height_px
                || old_cfg.window.display != new_cfg.window.display
            {
                self.sync_geometry(true);
            }
        } else if old_cfg.window.display != new_cfg.window.display
            || old_cfg.window.anchor != new_cfg.window.anchor
            || old_cfg.window.height_px != new_cfg.window.height_px
        {
            self.sync_geometry(true);
        } else if new_cfg.window.mode == WindowMode::Overlay && !self.ambient.is_interact_active() {
            set_click_through(self.raw_hwnd, new_cfg.window.click_through);
        }

        // 3. Reconcile fullscreen/pause flags if toggled in config.
        if !new_cfg.window.hide_on_fullscreen && self.vis.target_fullscreen {
            self.vis.target_fullscreen = false;
            self.reconcile_visibility();
        } else if self.currently_hidden {
            if let Some(ref sampler) = self.sampler {
                sampler.set_paused(new_cfg.sampling.pause_when_hidden);
            }
        }

        if let Some(popup) = self.popup.as_mut() {
            popup.hide_immediately();
        }
        self.render_state.hovered = None;
        self.render_current(true);
        log::info!("Configuration hot-reloaded successfully");
    }

    fn handle_config_error(&mut self, err_msg: String) {
        log::warn!("Config reload failed (retaining previous config): {err_msg}");
        if let Some(ref tray) = self.tray {
            tray.show_balloon("VIGIL 配置解析失败（已保留旧配置）", &err_msg);
        }
    }

    fn show_about_dialog(&self) {
        if ABOUT_DIALOG_OPEN
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_err()
        {
            return;
        }

        let cfg = self.shared_cfg.load_full();
        let text = format!(
            "VIGIL · 守望 v{}\n\
             竖屏顶部系统状态条（Direct2D / DirectWrite）\n\n\
             窗口模式：{:?}\n\
             布局预设：{:?}\n\
             目标显示器：{} ({}x{} @ {} DPI)\n\
             渲染设备：{}\n\
             配置文件：{}\n\n\
             快捷键：\n\
             · 穿透/交互：{}\n\
             · 显示/隐藏：{}\n\
             · 退出程序：{}",
            env!("CARGO_PKG_VERSION"),
            cfg.window.mode,
            cfg.layout.preset,
            self.current_monitor.device_name,
            self.current_monitor.width,
            self.current_monitor.height,
            self.current_monitor.dpi,
            self.renderer.adapter_name(),
            self.config_path.display(),
            cfg.hotkeys.toggle_interact,
            cfg.hotkeys.toggle_visible,
            cfg.hotkeys.quit,
        );

        let _ = thread::Builder::new()
            .name("vigil-about".to_string())
            .spawn(move || {
                let text_w: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
                let title_w: Vec<u16> = "关于 VIGIL"
                    .encode_utf16()
                    .chain(std::iter::once(0))
                    .collect();
                // SAFETY: Valid NUL-terminated UTF-16 buffers passed to MessageBoxW.
                unsafe {
                    let _ = MessageBoxW(
                        None,
                        PCWSTR(text_w.as_ptr()),
                        PCWSTR(title_w.as_ptr()),
                        MB_OK | MB_ICONINFORMATION | MB_TOPMOST,
                    );
                }
                ABOUT_DIALOG_OPEN.store(false, Ordering::SeqCst);
            });
    }

    fn on_mouse_move(&mut self, px: f32, py: f32) {
        if self.currently_hidden || self.shutdown_done {
            return;
        }
        if !self.tracking_mouse {
            let mut tme = TRACKMOUSEEVENT {
                cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                dwFlags: TME_LEAVE,
                hwndTrack: self.hwnd,
                dwHoverTime: 0,
            };
            // SAFETY: Valid `TRACKMOUSEEVENT` and main HWND.
            let _ = unsafe { TrackMouseEvent(&mut tme) };
            self.tracking_mouse = true;
        }

        if self.ambient.is_interact_active() {
            self.ambient.touch_interact(qpc_now_secs());
        }

        let scale = self.render_state.dpi_scale.max(0.5);
        let lx = px / scale;
        let ly = py / scale;

        let mode = self.shared_cfg.load().window.mode;
        if mode == WindowMode::Window {
            let next_ctrl = self
                .renderer
                .current_dashboard_layout()
                .and_then(|dl| dl.hit_control(lx, ly));
            let next_card = self
                .renderer
                .current_dashboard_layout()
                .and_then(|dl| dl.hit_card(lx, ly))
                .map(|c| c.to_block_kind());
            if next_ctrl != self.render_state.hovered_control
                || next_card != self.render_state.hovered
            {
                self.render_state.hovered_control = next_ctrl;
                self.render_state.hovered = next_card;
                self.render_current(false);
            }
            return;
        }

        let hovered_slot: Option<(BlockKind, RectF)> =
            self.renderer.current_layout().and_then(|layout| {
                let kind = hit_test(layout, lx, ly)?;
                let slot = layout.slots.iter().find(|s| s.kind == kind)?;
                Some((kind, slot.rect))
            });
        let hovered_kind = hovered_slot.map(|(k, _)| k);

        if hovered_kind != self.render_state.hovered {
            self.render_state.hovered = hovered_kind;
            if let Some(popup) = self.popup.as_mut() {
                popup.on_hover_change(
                    hovered_slot,
                    &self.current_monitor,
                    self.strip_rect.bottom(),
                );
            }
            self.render_current(false);
        }
    }

    fn on_mouse_leave(&mut self) {
        self.tracking_mouse = false;
        if self.render_state.hovered.is_some() || self.render_state.hovered_control.is_some() {
            self.render_state.hovered = None;
            self.render_state.hovered_control = None;
            if let Some(popup) = self.popup.as_mut() {
                popup.on_hover_change(None, &self.current_monitor, self.strip_rect.bottom());
            }
            self.render_current(false);
        }
    }

    fn on_left_click_up(&mut self, px: f32, py: f32) -> Option<(isize, MenuState, i32, i32)> {
        if self.shared_cfg.load().window.mode != WindowMode::Window {
            return None;
        }
        let scale = self.render_state.dpi_scale.max(0.5);
        let lx = px / scale;
        let ly = py / scale;
        let ctrl = self
            .renderer
            .current_dashboard_layout()
            .and_then(|dl| dl.hit_control(lx, ly))?;

        match ctrl {
            UiControl::ThemeCycle => {
                let cur = self.shared_cfg.load().theme.name.clone();
                let next = next_theme_name(&cur);
                self.set_theme_name(next);
            }
            UiControl::TogglePin => {
                self.toggle_always_on_top();
            }
            UiControl::OpenMenu => {
                if let Some((sx, sy)) = client_to_screen_point(self.raw_hwnd, px as i32, py as i32)
                {
                    return Some((self.raw_hwnd, self.menu_state(), sx, sy));
                }
            }
            UiControl::WinMinimize => {
                minimize_window(self.raw_hwnd);
            }
            UiControl::WinMaximize => {
                toggle_maximize_window(self.raw_hwnd);
                self.render_state.window_maximized = is_window_maximized(self.raw_hwnd);
                self.render_current(true);
            }
            UiControl::WinClose => {
                self.request_quit();
            }
            UiControl::SortProcMem => {
                self.set_proc_sort(ProcSortBy::PrivateWs);
            }
            UiControl::SortProcCpu => {
                self.set_proc_sort(ProcSortBy::Cpu);
            }
        }
        None
    }

    fn on_wake_from_second_instance(&mut self) {
        if self.vis.manual_hidden {
            self.vis.manual_hidden = false;
            self.reconcile_visibility();
        } else if self.shared_cfg.load().window.mode == WindowMode::Window {
            show_window_normal(self.raw_hwnd);
        } else if let Some(ref tray) = self.tray {
            tray.show_balloon("VIGIL 已在运行", "程序已运行，可通过托盘或热键控制显示。");
        }
    }

    fn on_taskbar_created(&mut self) {
        log::info!("Explorer TaskbarCreated received; restoring tray icon and AppBar");
        if let Some(tray) = self.tray.as_mut() {
            if let Err(err) = tray.recreate(TRAY_TOOLTIP) {
                log::warn!("TrayIcon recreate failed: {err}");
            }
        }
        let mode = self.shared_cfg.load().window.mode;
        if mode == WindowMode::AppBar && !self.currently_hidden {
            self.appbar.unregister();
            self.sync_geometry(true);
        }
    }

    fn on_left_double_click(&mut self, px: f32, py: f32) {
        let scale = self.render_state.dpi_scale.max(0.5);
        let hit = self
            .renderer
            .current_layout()
            .and_then(|l| hit_test(l, px / scale, py / scale));
        if hit == Some(BlockKind::Clock) {
            self.show_about_dialog();
        }
    }

    fn request_quit(&mut self) {
        self.capture_windowed_bounds_to_cfg(true);
        self.shutdown_subsystems();
        // SAFETY: Destroys main window and triggers WM_DESTROY -> PostQuitMessage(0).
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }

    /// Strict ordered shutdown per T16 §3.2 #3:
    /// `popup.hide` -> `appbar.unregister` -> `tray.drop` -> `hotkey.drop` -> `sampler.stop`.
    fn shutdown_subsystems(&mut self) {
        if self.shutdown_done {
            return;
        }
        self.shutdown_done = true;

        // Stop timers first so no further ticks fire during teardown.
        // SAFETY: Valid HWND; KillTimer is idempotent if a timer wasn't active.
        unsafe {
            let _ = KillTimer(Some(self.hwnd), TIMER_HOUSEKEEPING_ID);
            let _ = KillTimer(Some(self.hwnd), TIMER_UI_FAST_ID);
            let _ = KillTimer(Some(self.hwnd), TIMER_MOCK_TICK_ID);
        }
        self.fast_timer_running = false;

        // 1. Hide and drop independent popup.
        if let Some(mut popup) = self.popup.take() {
            popup.hide_immediately();
            drop(popup);
        }

        // 2. Unregister AppBar work-area reservation immediately.
        self.appbar.unregister();

        // 3. Remove and drop Win32 tray icon.
        if let Some(mut tray) = self.tray.take() {
            tray.remove();
            drop(tray);
        }

        // 4. Unregister and drop global hotkeys.
        if let Some(mut hotkeys) = self.hotkeys.take() {
            hotkeys.unregister_all();
            drop(hotkeys);
        }

        // 5. Unregister session lock / power notifications.
        if let Some(mut pm) = self.power_monitor.take() {
            pm.unregister();
            drop(pm);
        }

        // 6. Stop file watcher (also closes channel so event bridge thread exits cleanly).
        self.config_watcher.take();

        // 7. Stop and join background sampler thread.
        if let Some(sampler) = self.sampler.take() {
            sampler.stop();
        }
    }
}

fn current_local_hour() -> u8 {
    // SAFETY: `GetLocalTime` is always safe and returns local wall-clock time.
    unsafe { GetLocalTime().wHour as u8 }
}

unsafe extern "system" fn main_wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        return LRESULT(1);
    }

    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *const RefCell<AppState>;
    if ptr.is_null() {
        // Before AppState is attached, handle borderless WM_NCCALCSIZE cleanly for windowed creation.
        if msg == WM_NCCALCSIZE && wparam.0 != 0 {
            let style = unsafe {
                GetWindowLongPtrW(hwnd, windows::Win32::UI::WindowsAndMessaging::GWL_STYLE)
            } as u32;
            if (style & WS_POPUP.0) == 0 {
                return LRESULT(0);
            }
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: Pointer remains valid for the entire lifetime of the Win32 message loop.
    let state_cell = unsafe { &*ptr };

    // Prevent focus activation ONLY in docked AppBar/Overlay modes; Window mode focuses normally.
    if msg == WM_MOUSEACTIVATE {
        let is_windowed = state_cell
            .try_borrow()
            .ok()
            .is_some_and(|st| st.shared_cfg.load().window.mode == WindowMode::Window);
        if !is_windowed {
            return LRESULT(MA_NOACTIVATE as isize);
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }

    // 1. Hotkey messages (`WM_HOTKEY`).
    if let Some(ev) = handle_hotkey_message(msg, wparam.0) {
        if let Ok(mut st) = state_cell.try_borrow_mut() {
            st.handle_platform_event(ev);
        }
        return LRESULT(0);
    }

    // 2. System lifecycle messages (`WM_WTSSESSION_CHANGE`, `WM_POWERBROADCAST`, `WM_DISPLAYCHANGE`).
    if let Some(ev) = handle_system_message(msg, wparam.0, lparam.0) {
        if let Ok(mut st) = state_cell.try_borrow_mut() {
            st.handle_platform_event(ev);
        }
        return LRESULT(0);
    }

    // 3. Tray icon notifications (`WM_TRAY_ICON`).
    if let Some(notif) = handle_tray_message(msg, lparam.0) {
        match notif {
            TrayNotification::ContextMenu => {
                // Snapshot MenuState and drop borrow BEFORE modal TrackPopupMenu so 1 Hz strip
                // repaints and background events continue smoothly while the menu is open.
                let menu_ctx = state_cell.try_borrow_mut().ok().map(|mut st| {
                    if let Some(popup) = st.popup.as_mut() {
                        popup.hide_immediately();
                    }
                    (st.raw_hwnd, st.menu_state())
                });
                if let Some((owner_hwnd, menu_state)) = menu_ctx {
                    if let Some(action) = show_context_menu_at_cursor(owner_hwnd, &menu_state) {
                        if let Ok(mut st) = state_cell.try_borrow_mut() {
                            st.handle_tray_action(action);
                        }
                    }
                }
            }
            TrayNotification::LeftDoubleClick => {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.handle_tray_action(TrayAction::ToggleVisible);
                }
            }
            TrayNotification::LeftClick => {}
        }
        return LRESULT(0);
    }

    // 4. Dynamic registered messages (`ABN_POSCHANGED` and `TaskbarCreated`).
    let dynamic_kind = state_cell.try_borrow().ok().and_then(|st| {
        if msg == st.appbar.callback_msg() && (wparam.0 as u32) == ABN_POSCHANGED {
            Some(1u8)
        } else if st.taskbar_created_msg != 0 && msg == st.taskbar_created_msg {
            Some(2u8)
        } else {
            None
        }
    });
    match dynamic_kind {
        Some(1) => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.handle_platform_event(PlatformEvent::AppBarPosChanged);
            }
            return LRESULT(0);
        }
        Some(2) => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.on_taskbar_created();
            }
            return LRESULT(0);
        }
        _ => {}
    }

    match msg {
        WM_VIGIL_NEW_FRAME => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.render_current(false);
            }
            LRESULT(0)
        }
        WM_VIGIL_PLATFORM_EVENT => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.drain_platform_events();
            }
            LRESULT(0)
        }
        WM_VIGIL_WAKE => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.on_wake_from_second_instance();
            }
            LRESULT(0)
        }
        WM_PAINT => {
            let mut ps = PAINTSTRUCT::default();
            let _hdc = unsafe { BeginPaint(hwnd, &mut ps) };
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.render_current(true);
            }
            let _ = unsafe { EndPaint(hwnd, &ps) };
            LRESULT(0)
        }
        WM_TIMER => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                match wparam.0 {
                    TIMER_HOUSEKEEPING_ID => st.on_housekeeping_tick(),
                    TIMER_UI_FAST_ID => st.on_fast_ui_tick(),
                    TIMER_MOCK_TICK_ID => st.on_mock_tick(),
                    _ => {}
                }
            }
            LRESULT(0)
        }
        WM_NCCALCSIZE => {
            let is_windowed = state_cell
                .try_borrow()
                .ok()
                .is_some_and(|st| st.shared_cfg.load().window.mode == WindowMode::Window);
            if is_windowed && wparam.0 != 0 {
                if is_window_maximized(hwnd.0 as isize) {
                    // Inset maximized client rect by Win32 frame thickness so content never clips off-screen.
                    let params = unsafe { &mut *(lparam.0 as *mut NCCALCSIZE_PARAMS) };
                    let pad = unsafe { GetSystemMetrics(SM_CXPADDEDBORDER) };
                    let fx = unsafe { GetSystemMetrics(SM_CXSIZEFRAME) } + pad;
                    let fy = unsafe { GetSystemMetrics(SM_CYSIZEFRAME) } + pad;
                    params.rgrc[0].left += fx;
                    params.rgrc[0].right -= fx;
                    params.rgrc[0].top += fy;
                    params.rgrc[0].bottom -= fy;
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCHITTEST => {
            let hit = state_cell.try_borrow().ok().and_then(|st| {
                if st.shared_cfg.load().window.mode != WindowMode::Window {
                    return None;
                }
                let sx = (lparam.0 & 0xFFFF) as i16 as i32;
                let sy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;

                // 1. Check 6px outer resize border when not maximized.
                if !is_window_maximized(st.raw_hwnd) {
                    if let Some(rc) = get_window_rect(st.raw_hwnd) {
                        let border = ((6.0 * st.render_state.dpi_scale).round() as i32).max(5);
                        let left = sx < rc.left() + border;
                        let right = sx >= rc.right() - border;
                        let top = sy < rc.top() + border;
                        let bottom = sy >= rc.bottom() - border;
                        if top && left {
                            return Some(HTTOPLEFT);
                        }
                        if top && right {
                            return Some(HTTOPRIGHT);
                        }
                        if bottom && left {
                            return Some(HTBOTTOMLEFT);
                        }
                        if bottom && right {
                            return Some(HTBOTTOMRIGHT);
                        }
                        if left {
                            return Some(HTLEFT);
                        }
                        if right {
                            return Some(HTRIGHT);
                        }
                        if top {
                            return Some(HTTOP);
                        }
                        if bottom {
                            return Some(HTBOTTOM);
                        }
                    }
                }

                // 2. Check custom Pi titlebar drag region (excluding interactive header buttons).
                let mut pt = POINT { x: sx, y: sy };
                // SAFETY: Valid HWND and POINT pointer.
                if unsafe { ScreenToClient(hwnd, &mut pt) }.as_bool() {
                    let scale = st.render_state.dpi_scale.max(0.5);
                    let lx = pt.x as f32 / scale;
                    let ly = pt.y as f32 / scale;
                    if let Some(dl) = st.renderer.current_dashboard_layout() {
                        if dl.is_in_drag_caption(lx, ly) {
                            return Some(HTCAPTION);
                        }
                    }
                }
                Some(HTCLIENT)
            });
            match hit {
                Some(code) => LRESULT(code as isize),
                None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            }
        }
        WM_GETMINMAXINFO => {
            let min_dims = state_cell.try_borrow().ok().and_then(|st| {
                if st.shared_cfg.load().window.mode != WindowMode::Window {
                    return None;
                }
                let scale = st.render_state.dpi_scale.max(0.5);
                Some((
                    ((WINDOW_WIDTH_MIN as f32) * scale).round() as i32,
                    ((WINDOW_HEIGHT_MIN as f32) * scale).round() as i32,
                ))
            });
            if let Some((min_w, min_h)) = min_dims {
                if lparam.0 != 0 {
                    let mmi = unsafe { &mut *(lparam.0 as *mut MINMAXINFO) };
                    mmi.ptMinTrackSize.x = min_w;
                    mmi.ptMinTrackSize.y = min_h;
                    return LRESULT(0);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_NCMOUSEMOVE => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                if st.render_state.hovered_control.is_some() {
                    st.render_state.hovered_control = None;
                    st.render_current(false);
                }
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_EXITSIZEMOVE => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.capture_windowed_bounds_to_cfg(false);
            }
            LRESULT(0)
        }
        WM_SETTINGCHANGE => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                let theme_name = st.shared_cfg.load().theme.name.clone();
                if normalize_theme_name(&theme_name) == "pi-auto" {
                    st.render_current(true);
                }
            }
            LRESULT(0)
        }
        WM_SIZE => {
            let w = (lparam.0 & 0xFFFF) as u32;
            let h = ((lparam.0 >> 16) & 0xFFFF) as u32;
            let is_minimized = (wparam.0 as u32) == SIZE_MINIMIZED;
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                let cfg = st.shared_cfg.load_full();
                if cfg.window.mode == WindowMode::Window {
                    if is_minimized {
                        if cfg.sampling.pause_when_hidden {
                            if let Some(ref sampler) = st.sampler {
                                sampler.set_paused(true);
                            }
                        }
                        return LRESULT(0);
                    } else if !st.currently_hidden {
                        if let Some(ref sampler) = st.sampler {
                            sampler.set_paused(false);
                        }
                    }
                    st.render_state.window_maximized = is_window_maximized(st.raw_hwnd);
                }
                if w > 0 && h > 0 {
                    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
                    st.render_state.dpi_scale = (dpi as f32 / 96.0).max(0.5);
                    if let Err(err) = st.renderer.resize(w, h, dpi) {
                        log::warn!("WM_SIZE renderer resize failed: {err}");
                    } else if !st.currently_hidden {
                        st.render_current(true);
                    }
                }
            }
            LRESULT(0)
        }
        WM_DPICHANGED => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                if st.shared_cfg.load().window.mode == WindowMode::Window && lparam.0 != 0 {
                    let suggested = unsafe { &*(lparam.0 as *const RECT) };
                    let rc = RectI::from_ltrb(
                        suggested.left,
                        suggested.top,
                        suggested.right,
                        suggested.bottom,
                    );
                    set_window_rect(st.raw_hwnd, rc);
                    let dpi = ((wparam.0 & 0xFFFF) as u32).max(96);
                    st.render_state.dpi_scale = (dpi as f32 / 96.0).max(0.5);
                    let _ =
                        st.renderer
                            .resize(rc.width.max(1) as u32, rc.height.max(1) as u32, dpi);
                    st.render_current(true);
                } else {
                    st.sync_geometry(true);
                }
            }
            LRESULT(0)
        }
        WM_MOUSEMOVE => {
            let px = (lparam.0 & 0xFFFF) as i16 as f32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.on_mouse_move(px, py);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.on_mouse_leave();
            }
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                if st.ambient.is_interact_active() {
                    st.ambient.touch_interact(qpc_now_secs());
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONUP => {
            let px = (lparam.0 & 0xFFFF) as i16 as f32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            let open_menu_ctx = state_cell
                .try_borrow_mut()
                .ok()
                .and_then(|mut st| st.on_left_click_up(px, py));
            if let Some((owner_hwnd, menu_state, sx, sy)) = open_menu_ctx {
                if let Some(action) =
                    crate::ui::popup::handle_strip_right_click(owner_hwnd, sx, sy, &menu_state)
                {
                    if let Ok(mut st) = state_cell.try_borrow_mut() {
                        st.handle_tray_action(action);
                    }
                }
            }
            LRESULT(0)
        }
        WM_LBUTTONDBLCLK => {
            let px = (lparam.0 & 0xFFFF) as i16 as f32;
            let py = ((lparam.0 >> 16) & 0xFFFF) as i16 as f32;
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.on_left_double_click(px, py);
            }
            LRESULT(0)
        }
        WM_RBUTTONUP => {
            let cx = (lparam.0 & 0xFFFF) as i16 as i32;
            let cy = ((lparam.0 >> 16) & 0xFFFF) as i16 as i32;
            // Release borrow before opening native TrackPopupMenu so UI updates stay live.
            let menu_ctx = state_cell.try_borrow_mut().ok().map(|mut st| {
                if st.ambient.is_interact_active() {
                    st.ambient.touch_interact(qpc_now_secs());
                }
                if let Some(popup) = st.popup.as_mut() {
                    popup.hide_immediately();
                }
                (st.raw_hwnd, st.menu_state())
            });
            if let Some((owner_hwnd, menu_state)) = menu_ctx {
                if let Some((sx, sy)) = client_to_screen_point(owner_hwnd, cx, cy) {
                    if let Some(action) =
                        crate::ui::popup::handle_strip_right_click(owner_hwnd, sx, sy, &menu_state)
                    {
                        if let Ok(mut st) = state_cell.try_borrow_mut() {
                            st.handle_tray_action(action);
                        }
                    }
                }
            }
            LRESULT(0)
        }
        WM_KEYDOWN => {
            if (wparam.0 as u16) == VK_ESCAPE.0 {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    let cfg = st.shared_cfg.load_full();
                    if st.ambient.is_interact_active() {
                        st.ambient.exit_interact();
                        st.on_interact_exited(&cfg);
                        st.render_current(true);
                    }
                }
                return LRESULT(0);
            }
            unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
        }
        WM_ENDSESSION => {
            if wparam.0 != 0 {
                if let Ok(mut st) = state_cell.try_borrow_mut() {
                    st.shutdown_subsystems();
                }
            }
            LRESULT(0)
        }
        WM_CLOSE => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.request_quit();
            } else {
                let _ = unsafe { DestroyWindow(hwnd) };
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            if let Ok(mut st) = state_cell.try_borrow_mut() {
                st.shutdown_subsystems();
            }
            let _ = unsafe { InvalidateRect(None, None, false) };
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_monitor(dpi: u32, height: i32) -> MonitorRect {
        MonitorRect {
            hmonitor: 2,
            device_name: r"\\.\DISPLAY2".to_string(),
            x: -1440,
            y: -572,
            width: 1440,
            height,
            work_x: -1440,
            work_y: -572,
            work_width: 1440,
            work_height: height - 48,
            dpi,
            is_primary: false,
        }
    }

    #[test]
    fn visibility_state_hides_on_any_of_four_conditions() {
        let mut vis = VisibilityState::default();
        assert!(!vis.should_hide());
        assert!(!vis.should_release_appbar());

        vis.manual_hidden = true;
        assert!(vis.should_hide());
        assert!(vis.should_release_appbar());

        vis = VisibilityState {
            target_fullscreen: true,
            ..Default::default()
        };
        assert!(vis.should_hide());
        assert!(vis.should_release_appbar());

        vis = VisibilityState {
            session_locked: true,
            ..Default::default()
        };
        assert!(vis.should_hide());
        assert!(!vis.should_release_appbar());

        vis = VisibilityState {
            display_off: true,
            ..Default::default()
        };
        assert!(vis.should_hide());
        assert!(!vis.should_release_appbar());
    }

    #[test]
    fn visibility_transition_appbar_fullscreen_and_manual_hide_release_and_restore() {
        // 1. Entering fullscreen while visible in AppBar mode:
        //    hide window + hide popup + unregister AppBar + pause sampler.
        let fs_vis = VisibilityState {
            target_fullscreen: true,
            ..Default::default()
        };
        let p1 = plan_visibility_transition(false, fs_vis, WindowMode::AppBar, true, true);
        assert!(p1.next_hidden);
        assert!(p1.hide_window);
        assert!(p1.hide_popup);
        assert!(p1.unregister_appbar);
        assert!(!p1.register_appbar);
        assert_eq!(p1.set_sampler_paused, Some(true));
        assert!(!p1.notify_power_resume);

        // 2. Exiting fullscreen: re-register AppBar + notify power resume + unpause + show.
        let clear_vis = VisibilityState::default();
        let p2 = plan_visibility_transition(true, clear_vis, WindowMode::AppBar, false, true);
        assert!(!p2.next_hidden);
        assert!(p2.show_window);
        assert!(p2.register_appbar);
        assert!(!p2.unregister_appbar);
        assert_eq!(p2.set_sampler_paused, Some(false));
        assert!(p2.notify_power_resume);
    }

    #[test]
    fn visibility_transition_session_lock_keeps_appbar_unless_manual_hidden() {
        // Locking session pauses sampler & hides window, without tearing down AppBar.
        let locked = VisibilityState {
            session_locked: true,
            ..Default::default()
        };
        let p_lock = plan_visibility_transition(false, locked, WindowMode::AppBar, true, true);
        assert!(p_lock.next_hidden);
        assert!(p_lock.hide_window);
        assert!(!p_lock.unregister_appbar);
        assert_eq!(p_lock.set_sampler_paused, Some(true));

        // If user also triggers manual hide while locked, AppBar is released.
        let locked_and_manual = VisibilityState {
            session_locked: true,
            manual_hidden: true,
            ..Default::default()
        };
        let p_both =
            plan_visibility_transition(true, locked_and_manual, WindowMode::AppBar, true, true);
        assert!(p_both.next_hidden);
        assert!(p_both.unregister_appbar);

        // Unlocking while still manual_hidden keeps strip hidden.
        let still_manual = VisibilityState {
            manual_hidden: true,
            ..Default::default()
        };
        let p_still =
            plan_visibility_transition(true, still_manual, WindowMode::AppBar, false, true);
        assert!(p_still.next_hidden);
        assert!(!p_still.show_window);
        assert!(!p_still.register_appbar);
    }

    #[test]
    fn visibility_transition_respects_pause_when_hidden_false_and_overlay_mode() {
        let manual = VisibilityState {
            manual_hidden: true,
            ..Default::default()
        };
        let p = plan_visibility_transition(false, manual, WindowMode::Overlay, false, false);
        assert!(p.next_hidden);
        assert!(p.hide_window);
        assert!(p.exit_interact);
        assert!(!p.unregister_appbar);
        assert_eq!(p.set_sampler_paused, Some(false));
    }

    #[test]
    fn physical_strip_height_scales_with_dpi_and_clamps_safely() {
        let mon_100 = sample_monitor(96, 2560);
        assert_eq!(compute_physical_strip_height(200, &mon_100), 200);

        let mon_125 = sample_monitor(120, 2560);
        assert_eq!(compute_physical_strip_height(200, &mon_125), 250);

        let mon_150 = sample_monitor(144, 2560);
        assert_eq!(compute_physical_strip_height(200, &mon_150), 300);

        // Tiny display clamp: never exceeds half the monitor height.
        let tiny = sample_monitor(192, 480);
        assert_eq!(compute_physical_strip_height(200, &tiny), 240);
    }

    #[test]
    fn fast_ui_timer_only_runs_when_visible_and_active() {
        assert!(!should_run_fast_ui_timer(false, false, false, false));
        assert!(should_run_fast_ui_timer(false, true, false, false));
        assert!(should_run_fast_ui_timer(false, false, true, false));
        assert!(should_run_fast_ui_timer(false, false, false, true));
        assert!(!should_run_fast_ui_timer(true, true, true, true));
    }
}
