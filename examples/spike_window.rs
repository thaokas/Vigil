use std::cell::RefCell;
use std::mem::size_of;
use std::time::{Duration, Instant};

use windows::core::w;
use windows::Win32::Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HBRUSH, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE};
use windows::Win32::UI::Shell::ABN_POSCHANGED;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
    GetWindowLongPtrW, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassExW, SetTimer,
    SetWindowLongPtrW, TranslateMessage, UnregisterClassW, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
    IDC_ARROW, MA_NOACTIVATE, MSG, WM_CLOSE, WM_DESTROY, WM_DISPLAYCHANGE, WM_ERASEBKGND,
    WM_KEYDOWN, WM_MOUSEACTIVATE, WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP,
};

use vigil::config::{Anchor, WindowMode};
use vigil::platform::appbar::{install_appbar_panic_hook, AppBarGuard};
use vigil::platform::monitor::{enumerate_monitors, find_target_monitor};
use vigil::platform::window::{
    apply_strip_base_styles, compute_strip_rect, enable_per_monitor_dpi_v2, ensure_topmost,
    is_click_through, set_click_through, set_window_rect, show_window_no_activate,
};

/// `#07080A` in Win32 `COLORREF` (`0x00BBGGRR`).
const BG_BASE_COLORREF: COLORREF = COLORREF(0x00_0A_08_07);
const TIMER_POLL_ID: usize = 1;
const TIMER_POLL_MS: u32 = 50;
const PANIC_DELAY_SECS: u64 = 5;

struct Args {
    mode: WindowMode,
    display: String,
    anchor: Anchor,
    height_px: i32,
    test_panic: bool,
    timeout_secs: Option<u64>,
}

struct WindowState {
    mode: WindowMode,
    display: String,
    anchor: Anchor,
    height_px: i32,
    bg_brush: HBRUSH,
    appbar: RefCell<Option<AppBarGuard>>,
    appbar_callback_msg: u32,
}

fn parse_args() -> Result<Args, String> {
    let mut pargs = pico_args::Arguments::from_env();

    if pargs.contains(["-h", "--help"]) {
        print_usage();
        std::process::exit(0);
    }

    let mode_str: String = pargs
        .opt_value_from_str("--mode")
        .map_err(|e| format!("invalid --mode: {e}"))?
        .unwrap_or_else(|| "appbar".to_string());
    let mode = match mode_str.to_ascii_lowercase().as_str() {
        "appbar" => WindowMode::AppBar,
        "overlay" => WindowMode::Overlay,
        other => {
            return Err(format!(
                "unsupported --mode '{other}' (expected 'appbar' or 'overlay')"
            ));
        }
    };

    let display: String = pargs
        .opt_value_from_str("--display")
        .map_err(|e| format!("invalid --display: {e}"))?
        .unwrap_or_else(|| "DISPLAY2".to_string());

    let anchor_str: String = pargs
        .opt_value_from_str("--anchor")
        .map_err(|e| format!("invalid --anchor: {e}"))?
        .unwrap_or_else(|| "top".to_string());
    let anchor = match anchor_str.to_ascii_lowercase().as_str() {
        "top" => Anchor::Top,
        "bottom" => Anchor::Bottom,
        other => {
            return Err(format!(
                "unsupported --anchor '{other}' (expected 'top' or 'bottom')"
            ));
        }
    };

    let height_px: i32 = pargs
        .opt_value_from_str("--height")
        .map_err(|e| format!("invalid --height: {e}"))?
        .unwrap_or(200);
    if height_px <= 0 {
        return Err(format!("--height must be > 0 (got {height_px})"));
    }

    let test_panic = pargs.contains("--test-panic");
    let timeout_secs: Option<u64> = pargs
        .opt_value_from_str("--timeout")
        .map_err(|e| format!("invalid --timeout: {e}"))?;

    let remaining = pargs.finish();
    if !remaining.is_empty() {
        return Err(format!("unexpected arguments: {remaining:?}"));
    }

    Ok(Args {
        mode,
        display,
        anchor,
        height_px,
        test_panic,
        timeout_secs,
    })
}

fn print_usage() {
    println!(
        "VIGIL Spike S1 - AppBar & Overlay Window Verification\n\
         \n\
         USAGE:\n\
           cargo run --example spike_window -- [OPTIONS]\n\
         \n\
         OPTIONS:\n\
           --mode <appbar|overlay>   Window mode (default: appbar)\n\
           --display <name>          Target display name, e.g. DISPLAY2 or \\\\.\\DISPLAY2 (default: DISPLAY2)\n\
           --anchor <top|bottom>     Edge anchor (default: top)\n\
           --height <px>             Strip height in physical pixels (default: 200)\n\
           --test-panic              Trigger an intentional panic after 5s to verify AppBar recovery\n\
           --timeout <secs>          Optional auto-exit after N seconds\n\
           -h, --help                Show this help\n\
         \n\
         Press Esc to exit."
    );
}

fn init_logger() {
    let _ =
        simplelog::SimpleLogger::init(simplelog::LevelFilter::Info, simplelog::Config::default());
}

fn log_monitors(tag: &str) {
    let monitors = enumerate_monitors();
    log::info!("=== Monitors ({tag}) ===");
    for m in &monitors {
        log::info!(
            "  {} [primary={}] bounds=({}, {}) {}x{}, work=({}, {}) {}x{}, dpi={}",
            m.device_name,
            m.is_primary,
            m.x,
            m.y,
            m.width,
            m.height,
            m.work_x,
            m.work_y,
            m.work_width,
            m.work_height,
            m.dpi
        );
    }
}

fn main() {
    init_logger();
    enable_per_monitor_dpi_v2();

    let args = match parse_args() {
        Ok(a) => a,
        Err(msg) => {
            eprintln!("Error: {msg}\n");
            print_usage();
            std::process::exit(2);
        }
    };

    log_monitors("before start");

    let monitor = match find_target_monitor(&args.display) {
        Some(m) => m,
        None => {
            log::error!("No display monitors found");
            std::process::exit(1);
        }
    };

    log::info!(
        "Selected target monitor: '{}' at ({}, {}), {}x{}, dpi={}",
        monitor.device_name,
        monitor.x,
        monitor.y,
        monitor.width,
        monitor.height,
        monitor.dpi
    );

    let initial_rect = compute_strip_rect(&monitor, args.height_px, args.anchor);
    let class_name = w!("VigilSpikeS1WindowClass");

    // SAFETY: Standard Win32 class registration & window creation on the main thread.
    let (hinstance, hwnd, bg_brush) = unsafe {
        let hmodule = GetModuleHandleW(None).expect("GetModuleHandleW failed");
        let hinstance = HINSTANCE(hmodule.0);
        let bg_brush = CreateSolidBrush(BG_BASE_COLORREF);
        let cursor = LoadCursorW(None, IDC_ARROW).unwrap_or_default();

        let wc = WNDCLASSEXW {
            cbSize: size_of::<WNDCLASSEXW>() as u32,
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(wndproc),
            cbClsExtra: 0,
            cbWndExtra: 0,
            hInstance: hinstance,
            hIcon: Default::default(),
            hCursor: cursor,
            hbrBackground: bg_brush,
            lpszMenuName: Default::default(),
            lpszClassName: class_name,
            hIconSm: Default::default(),
        };

        let atom = RegisterClassExW(&wc);
        assert!(atom != 0, "RegisterClassExW failed");

        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            class_name,
            w!("VIGIL Spike S1"),
            WS_POPUP,
            initial_rect.x,
            initial_rect.y,
            initial_rect.width,
            initial_rect.height,
            None,
            None,
            Some(hinstance),
            None,
        )
        .expect("CreateWindowExW failed");

        (hinstance, hwnd, bg_brush)
    };

    let raw_hwnd = hwnd.0 as isize;
    apply_strip_base_styles(raw_hwnd);

    let (appbar_guard, callback_msg) = match args.mode {
        WindowMode::AppBar => {
            install_appbar_panic_hook(raw_hwnd);
            let mut guard = AppBarGuard::new(raw_hwnd);
            let cb = guard.callback_msg();
            match guard.register(&monitor, args.height_px, args.anchor) {
                Ok(rect) => {
                    log::info!(
                        "AppBar registered successfully: x={}, y={}, {}x{}",
                        rect.x,
                        rect.y,
                        rect.width,
                        rect.height
                    );
                }
                Err(err) => {
                    log::error!("AppBar registration failed: {err}");
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                        let _ = DeleteObject(bg_brush.into());
                        let _ = UnregisterClassW(class_name, Some(hinstance));
                    }
                    std::process::exit(1);
                }
            }
            (Some(guard), cb)
        }
        WindowMode::Overlay | WindowMode::Window => {
            set_window_rect(raw_hwnd, initial_rect);
            ensure_topmost(raw_hwnd);
            set_click_through(raw_hwnd, true);
            log::info!(
                "Overlay mode active: topmost=true, click_through={}, rect=({}, {}) {}x{}",
                is_click_through(raw_hwnd),
                initial_rect.x,
                initial_rect.y,
                initial_rect.width,
                initial_rect.height
            );
            (None, 0)
        }
    };

    let state = Box::new(WindowState {
        mode: args.mode,
        display: args.display.clone(),
        anchor: args.anchor,
        height_px: args.height_px,
        bg_brush,
        appbar: RefCell::new(appbar_guard),
        appbar_callback_msg: callback_msg,
    });

    let state_ptr = (&*state) as *const WindowState;
    // SAFETY: `state` remains alive on the main stack until after `DestroyWindow` finishes.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, state_ptr as isize);
    }

    show_window_no_activate(raw_hwnd);

    if args.mode == WindowMode::AppBar {
        log_monitors("after AppBar register");
    }

    log::info!(
        "Window running (mode={:?}, display='{}', height={}px). Press Esc to exit.",
        args.mode,
        args.display,
        args.height_px
    );
    if args.test_panic {
        log::warn!(
            "--test-panic enabled: will intentionally panic in {PANIC_DELAY_SECS} seconds to verify AppBar recovery!"
        );
    }

    // SAFETY: Valid HWND and timer ID on the UI thread.
    unsafe {
        SetTimer(Some(hwnd), TIMER_POLL_ID, TIMER_POLL_MS, None);
    }

    let start = Instant::now();
    // Clear any stale Esc pressed bit before entering the loop.
    // SAFETY: `GetAsyncKeyState` has no preconditions.
    let mut esc_was_down = unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 };

    let mut msg = MSG::default();
    loop {
        // SAFETY: Standard Win32 message loop.
        let ret = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if ret.0 <= 0 {
            break;
        }

        // SAFETY: Valid `MSG` retrieved by `GetMessageW`.
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        if msg.message == WM_TIMER && msg.wParam.0 == TIMER_POLL_ID {
            let elapsed = start.elapsed();

            if args.test_panic && elapsed >= Duration::from_secs(PANIC_DELAY_SECS) {
                // Intentionally panic outside `extern "system" fn wndproc` so both the panic
                // hook (`ABM_REMOVE`) and normal unwind diagnostics run cleanly.
                panic!(
                    "Intentional panic after {PANIC_DELAY_SECS}s (--test-panic) to verify AppBar cleanup"
                );
            }

            if let Some(secs) = args.timeout_secs {
                if elapsed >= Duration::from_secs(secs) {
                    log::info!("Auto-exit timeout ({secs}s) reached; exiting cleanly.");
                    // SAFETY: Valid HWND.
                    unsafe {
                        let _ = DestroyWindow(hwnd);
                    }
                    continue;
                }
            }

            // Detect Esc press globally since WS_EX_NOACTIVATE / WS_EX_TRANSPARENT windows
            // intentionally do not hold keyboard focus.
            // SAFETY: `GetAsyncKeyState` has no preconditions.
            let esc_down = unsafe { (GetAsyncKeyState(VK_ESCAPE.0 as i32) as u16 & 0x8000) != 0 };
            if esc_down && !esc_was_down {
                log::info!("Esc pressed; exiting cleanly.");
                // SAFETY: Valid HWND.
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
            }
            esc_was_down = esc_down;
        }
    }

    // Explicit cleanup order: kill timer -> unregister AppBar -> clear userdata -> free resources.
    // SAFETY: Handles were created on this thread and are still valid or safely ignored if already destroyed.
    unsafe {
        let _ = KillTimer(Some(hwnd), TIMER_POLL_ID);
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    }

    if let Some(mut guard) = state.appbar.borrow_mut().take() {
        guard.unregister();
        log::info!("AppBar unregistered cleanly.");
    }

    // SAFETY: Window is destroyed; brush and class can now be released.
    unsafe {
        let _ = DeleteObject(state.bg_brush.into());
        let _ = UnregisterClassW(class_name, Some(hinstance));
    }

    if args.mode == WindowMode::AppBar {
        log_monitors("after AppBar unregister");
    }
}

fn handle_reposition(hwnd: HWND, state: &WindowState) {
    let Some(monitor) = find_target_monitor(&state.display) else {
        log::warn!("Reposition skipped: no monitor found");
        return;
    };

    match state.mode {
        WindowMode::AppBar => {
            let Ok(mut slot) = state.appbar.try_borrow_mut() else {
                // Re-entrant ABN_POSCHANGED while ABM_SETPOS is already in flight; ignore.
                return;
            };
            if let Some(appbar) = slot.as_mut() {
                if let Err(err) = appbar.reposition(&monitor, state.height_px, state.anchor) {
                    log::warn!("AppBar reposition failed: {err}");
                }
            }
        }
        WindowMode::Overlay | WindowMode::Window => {
            let rect = compute_strip_rect(&monitor, state.height_px, state.anchor);
            set_window_rect(hwnd.0 as isize, rect);
            ensure_topmost(hwnd.0 as isize);
        }
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let user_data = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    let state = if user_data != 0 {
        // SAFETY: Pointer was stored in `GWLP_USERDATA` from a live `Box<WindowState>`,
        // accessed only through shared reference `&WindowState` with `RefCell` interior mutability.
        Some(unsafe { &*(user_data as *const WindowState) })
    } else {
        None
    };

    if let Some(st) = state {
        if st.appbar_callback_msg != 0 && msg == st.appbar_callback_msg {
            if wparam.0 as u32 == ABN_POSCHANGED {
                log::info!("Received ABN_POSCHANGED; repositioning AppBar");
                handle_reposition(hwnd, st);
            }
            return LRESULT(0);
        }

        match msg {
            WM_DISPLAYCHANGE => {
                log::info!("Received WM_DISPLAYCHANGE; repositioning window");
                handle_reposition(hwnd, st);
                return LRESULT(0);
            }
            WM_ERASEBKGND => {
                // Prevent default white flash; painting is handled solidly in WM_PAINT.
                return LRESULT(1);
            }
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = unsafe { BeginPaint(hwnd, &mut ps) };
                if !hdc.is_invalid() {
                    unsafe {
                        let _ = FillRect(hdc, &ps.rcPaint, st.bg_brush);
                        let _ = EndPaint(hwnd, &ps);
                    }
                }
                return LRESULT(0);
            }
            _ => {}
        }
    }

    match msg {
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_KEYDOWN if wparam.0 as u16 == VK_ESCAPE.0 => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_CLOSE => {
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
