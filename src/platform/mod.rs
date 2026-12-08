use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{Config, LayoutPreset, WindowMode};

pub mod appbar;
pub mod autostart;
pub mod fullscreen;
pub mod hotkey;
pub mod instance;
pub mod monitor;
pub mod power;
pub mod tray;
pub mod window;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RectI {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl RectI {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub const fn from_ltrb(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        }
    }

    pub const fn left(self) -> i32 {
        self.x
    }

    pub const fn top(self) -> i32 {
        self.y
    }

    pub const fn right(self) -> i32 {
        self.x + self.width
    }

    pub const fn bottom(self) -> i32 {
        self.y + self.height
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MonitorRect {
    pub hmonitor: isize,
    pub device_name: String,
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
    pub work_x: i32,
    pub work_y: i32,
    pub work_width: i32,
    pub work_height: i32,
    pub dpi: u32,
    pub is_primary: bool,
}

impl MonitorRect {
    pub const fn rect(&self) -> RectI {
        RectI::new(self.x, self.y, self.width, self.height)
    }

    pub const fn work_rect(&self) -> RectI {
        RectI::new(self.work_x, self.work_y, self.work_width, self.work_height)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuState {
    pub visible: bool,
    pub window_mode: WindowMode,
    pub preset: LayoutPreset,
    pub theme_name: String,
    pub always_on_top: bool,
    pub autostart_enabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TrayAction {
    ToggleVisible,
    ToggleAlwaysOnTop,
    ToggleWindowMode,
    SetWindowMode(WindowMode),
    SetPreset(LayoutPreset),
    SetTheme(String),
    ToggleAutostart,
    OpenConfig,
    ReloadConfig,
    About,
    Quit,
}

#[derive(Clone, Debug)]
pub enum PlatformEvent {
    HotkeyToggleInteract,
    HotkeyToggleVisible,
    HotkeyQuit,
    Tray(TrayAction),
    ConfigReloaded(Box<Config>),
    ConfigError(String),
    SessionLocked(bool),
    DisplayPowerOff(bool),
    PowerResumed,
    DisplayChanged,
    AppBarPosChanged,
}

#[derive(Debug, Error)]
pub enum WinError {
    #[error("Win32 API `{api}` failed (code {code:#010x}): {message}")]
    Api {
        api: &'static str,
        code: u32,
        message: String,
    },
    #[error("Monitor not found: {0}")]
    MonitorNotFound(String),
    #[error("{0}")]
    Other(String),
}
