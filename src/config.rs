use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError, Sender, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use serde::{Deserialize, Serialize};
use simplelog::{ConfigBuilder, LevelFilter, WriteLogger};
use thiserror::Error;
use windows::Win32::System::SystemInformation::GetLocalTime;

use crate::platform::PlatformEvent;

/// Configuration / logging subsystem errors.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("I/O error on `{path}`: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("File watcher error: {0}")]
    Notify(#[from] notify::Error),
    #[error("Invalid configuration path: {0}")]
    InvalidPath(String),
    #[error("Logging initialization failed: {0}")]
    Log(String),
}

const WATCH_DEBOUNCE: Duration = Duration::from_millis(300);
const LOG_RETENTION_COUNT: usize = 3;
const LOG_CHANNEL_CAPACITY: usize = 512;

/// Clamp bounds for configuration sanitization.
pub const FAST_HZ_MIN: f32 = 0.2;
pub const FAST_HZ_MAX: f32 = 2.0;
pub const SLOW_HZ_MIN: f32 = 0.1;
pub const SLOW_HZ_MAX: f32 = 2.0;
pub const HEIGHT_PX_MIN: u32 = 120;
pub const HEIGHT_PX_MAX: u32 = 320;
pub const WINDOW_WIDTH_MIN: u32 = 460;
pub const WINDOW_WIDTH_MAX: u32 = 3840;
pub const WINDOW_HEIGHT_MIN: u32 = 220;
pub const WINDOW_HEIGHT_MAX: u32 = 2160;
pub const PROC_COUNT_MIN: usize = 1;
pub const PROC_COUNT_MAX: usize = 15;

/// Default configuration file template with Chinese comments.
const DEFAULT_CONFIG_TOML: &str = r##"# VIGIL 配置文件 · 默认路径：%APPDATA%\Vigil\config.toml
# 修改保存后约 300 ms 自动热重载；若格式有误将保留旧配置并通过托盘气泡提示。

[window]
mode                  = "window"     # window（默认可缩放窗口） | appbar（顶部工作区吸附） | overlay（置顶穿透）
width_px              = 1120         # 窗口模式默认宽度（逻辑像素，范围 460..=3840）
window_height_px      = 700          # 窗口模式默认高度（逻辑像素，范围 220..=2160）
always_on_top         = false        # 窗口模式是否置顶
display               = ""           # 目标显示器设备名（如 DISPLAY2），留空=主屏
anchor                = "top"        # 仅 appbar/overlay 生效：top | bottom
height_px             = 200          # 仅 appbar/overlay 生效：状态条高度（像素，范围 120..=320）
click_through         = true         # 仅 overlay 模式生效：默认开启点击穿透
interact_timeout_secs = 10           # overlay 可交互态闲置自动恢复穿透秒数（0=不自动）
hide_on_fullscreen    = true         # 仅 appbar/overlay 生效：目标显示器全屏时自动隐藏
topmost_recheck_secs  = 10           # 仅 overlay 模式生效：低频置顶自愈周期（秒）

[hotkeys]
toggle_interact = "Ctrl+Alt+D"       # overlay 模式切换点击穿透 / 可交互
toggle_visible  = "Ctrl+Alt+H"       # 显示 / 隐藏窗口
quit            = "Ctrl+Alt+Q"       # 优雅退出程序

[sampling]
fast_hz           = 1.0              # 快通道采样频率（Hz，安全范围 0.2..=2.0）
slow_hz           = 0.5              # 慢通道采样频率（进程/温度，Hz）
pause_when_hidden = true             # 隐藏 / 锁屏 / 息屏时挂起采样线程

[layout]
preset = "full"                      # full（方案 A） | minimal（方案 B） | stream（方案 C）
blocks = ["clock", "cpu", "mem", "gpu", "net", "disk", "proc"] # 接通温度桥时自动插入 "temp"

[theme]
name       = "pi-light"              # pi-light | pi-dark | pi-auto | steel | mono-amber | high-contrast
accent     = ""                      # 留空使用主题默认强调色；也可填写自定义 HEX（如 "#4B607C"）
night_mode = false                   # 22:00-07:00 自动启用夜间低亮度模式
oled_shift = false                   # 每 10 分钟 ±2 px 像素防烧屏位移（仅吸附模式）

[alerts]
cpu_warn    = 70.0
cpu_danger  = 90.0
mem_warn    = 80.0
mem_danger  = 92.0
gpu_warn    = 85.0
gpu_danger  = 97.0
temp_warn   = 80.0
temp_danger = 92.0

[gpu]
nvml_policy = "on_active"            # on_active（默认不唤醒休眠独显） | always | off

[net]
interface      = "auto"              # auto（GetBestInterfaceEx） | 指定适配器名（兼容代理 TUN）
bandwidth_mbps = 0                   # 0=按物理链路速率；可填自家宽带上限（Mbps）如 300

[temp]
bridge = "none"                      # none | lhm_wmi | hwinfo_shm
url    = ""                          # LHM Web 端点（可选）

[proc]
count             = 8                # 进程榜显示条数（安全范围 1..=15）
sort_by           = "private_ws"     # private_ws（私有内存） | cpu（CPU占用） | private_commit（私有提交）
aggregate_by_name = true             # true=按进程名聚合，false=单 PID
strip_exe_suffix  = true             # 隐藏 .exe 后缀以节省空间

[ui]
font_cjk_fallbacks = ["Microsoft YaHei UI", "Noto Sans SC"]
show_grid          = true            # 是否显示 Pi 风格 20 px 制图网格底纹
"##;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub window: WindowConfig,
    pub hotkeys: HotkeysConfig,
    pub sampling: SamplingConfig,
    pub layout: LayoutConfig,
    pub theme: ThemeConfig,
    pub alerts: AlertsConfig,
    pub gpu: GpuConfig,
    pub net: NetConfig,
    pub temp: TempConfig,
    pub proc: ProcConfig,
    pub ui: UiConfig,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowMode {
    #[default]
    #[serde(rename = "window")]
    Window,
    #[serde(rename = "appbar")]
    AppBar,
    #[serde(rename = "overlay")]
    Overlay,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Anchor {
    #[default]
    Top,
    Bottom,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowConfig {
    pub mode: WindowMode,
    pub width_px: u32,
    pub window_height_px: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_x: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub window_y: Option<i32>,
    pub always_on_top: bool,
    pub display: String,
    pub anchor: Anchor,
    pub height_px: u32,
    pub click_through: bool,
    pub interact_timeout_secs: u64,
    pub hide_on_fullscreen: bool,
    pub topmost_recheck_secs: u64,
}

impl Default for WindowConfig {
    fn default() -> Self {
        Self {
            mode: WindowMode::Window,
            width_px: 1120,
            window_height_px: 700,
            window_x: None,
            window_y: None,
            always_on_top: false,
            display: String::new(),
            anchor: Anchor::Top,
            height_px: 200,
            click_through: true,
            interact_timeout_secs: 10,
            hide_on_fullscreen: true,
            topmost_recheck_secs: 10,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct HotkeysConfig {
    pub toggle_interact: String,
    pub toggle_visible: String,
    pub quit: String,
}

impl Default for HotkeysConfig {
    fn default() -> Self {
        Self {
            toggle_interact: "Ctrl+Alt+D".to_string(),
            toggle_visible: "Ctrl+Alt+H".to_string(),
            quit: "Ctrl+Alt+Q".to_string(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SamplingConfig {
    pub fast_hz: f32,
    pub slow_hz: f32,
    pub pause_when_hidden: bool,
}

impl Default for SamplingConfig {
    fn default() -> Self {
        Self {
            fast_hz: 1.0,
            slow_hz: 0.5,
            pause_when_hidden: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LayoutPreset {
    #[default]
    Full,
    Minimal,
    Stream,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutConfig {
    pub preset: LayoutPreset,
    pub blocks: Vec<String>,
}

impl Default for LayoutConfig {
    fn default() -> Self {
        Self {
            preset: LayoutPreset::Full,
            blocks: vec![
                "clock".to_string(),
                "cpu".to_string(),
                "mem".to_string(),
                "gpu".to_string(),
                "net".to_string(),
                "disk".to_string(),
                "proc".to_string(),
            ],
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ThemeConfig {
    pub name: String,
    pub accent: String,
    pub night_mode: bool,
    pub oled_shift: bool,
}

impl Default for ThemeConfig {
    fn default() -> Self {
        Self {
            name: "pi-light".to_string(),
            accent: String::new(),
            night_mode: false,
            oled_shift: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertsConfig {
    pub cpu_warn: f32,
    pub cpu_danger: f32,
    pub mem_warn: f32,
    pub mem_danger: f32,
    pub gpu_warn: f32,
    pub gpu_danger: f32,
    pub temp_warn: f32,
    pub temp_danger: f32,
}

impl Default for AlertsConfig {
    fn default() -> Self {
        Self {
            cpu_warn: 70.0,
            cpu_danger: 90.0,
            mem_warn: 80.0,
            mem_danger: 92.0,
            gpu_warn: 85.0,
            gpu_danger: 97.0,
            temp_warn: 80.0,
            temp_danger: 92.0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NvmlPolicy {
    #[default]
    OnActive,
    Always,
    Off,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct GpuConfig {
    pub nvml_policy: NvmlPolicy,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetConfig {
    pub interface: String,
    pub bandwidth_mbps: u64,
}

impl Default for NetConfig {
    fn default() -> Self {
        Self {
            interface: "auto".to_string(),
            bandwidth_mbps: 0,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TempBridge {
    #[default]
    None,
    LhmWmi,
    HwinfoShm,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct TempConfig {
    pub bridge: TempBridge,
    pub url: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProcSortBy {
    #[default]
    PrivateWs,
    Cpu,
    PrivateCommit,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProcConfig {
    pub count: usize,
    pub sort_by: ProcSortBy,
    pub aggregate_by_name: bool,
    pub strip_exe_suffix: bool,
}

impl Default for ProcConfig {
    fn default() -> Self {
        Self {
            count: 8,
            sort_by: ProcSortBy::PrivateWs,
            aggregate_by_name: true,
            strip_exe_suffix: true,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub font_cjk_fallbacks: Vec<String>,
    pub show_grid: bool,
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            font_cjk_fallbacks: vec!["Microsoft YaHei UI".to_string(), "Noto Sans SC".to_string()],
            show_grid: true,
        }
    }
}

impl Config {
    /// Clamps out-of-range or non-finite numeric fields to safe operating bounds.
    pub fn sanitize(&mut self) {
        let defaults = Config::default();

        self.window.height_px = self.window.height_px.clamp(HEIGHT_PX_MIN, HEIGHT_PX_MAX);
        self.window.width_px = self
            .window
            .width_px
            .clamp(WINDOW_WIDTH_MIN, WINDOW_WIDTH_MAX);
        self.window.window_height_px = self
            .window
            .window_height_px
            .clamp(WINDOW_HEIGHT_MIN, WINDOW_HEIGHT_MAX);
        self.sampling.fast_hz = sanitize_f32(
            self.sampling.fast_hz,
            defaults.sampling.fast_hz,
            FAST_HZ_MIN,
            FAST_HZ_MAX,
        );
        self.sampling.slow_hz = sanitize_f32(
            self.sampling.slow_hz,
            defaults.sampling.slow_hz,
            SLOW_HZ_MIN,
            SLOW_HZ_MAX,
        );
        self.proc.count = self.proc.count.clamp(PROC_COUNT_MIN, PROC_COUNT_MAX);

        self.alerts.cpu_warn =
            sanitize_f32(self.alerts.cpu_warn, defaults.alerts.cpu_warn, 0.0, 100.0);
        self.alerts.cpu_danger = sanitize_f32(
            self.alerts.cpu_danger,
            defaults.alerts.cpu_danger,
            0.0,
            100.0,
        )
        .max(self.alerts.cpu_warn);

        self.alerts.mem_warn =
            sanitize_f32(self.alerts.mem_warn, defaults.alerts.mem_warn, 0.0, 100.0);
        self.alerts.mem_danger = sanitize_f32(
            self.alerts.mem_danger,
            defaults.alerts.mem_danger,
            0.0,
            100.0,
        )
        .max(self.alerts.mem_warn);

        self.alerts.gpu_warn =
            sanitize_f32(self.alerts.gpu_warn, defaults.alerts.gpu_warn, 0.0, 100.0);
        self.alerts.gpu_danger = sanitize_f32(
            self.alerts.gpu_danger,
            defaults.alerts.gpu_danger,
            0.0,
            100.0,
        )
        .max(self.alerts.gpu_warn);

        self.alerts.temp_warn =
            sanitize_f32(self.alerts.temp_warn, defaults.alerts.temp_warn, 0.0, 150.0);
        self.alerts.temp_danger = sanitize_f32(
            self.alerts.temp_danger,
            defaults.alerts.temp_danger,
            0.0,
            150.0,
        )
        .max(self.alerts.temp_warn);
    }

    /// Consuming builder-style variant of [`Self::sanitize`].
    pub fn sanitized(mut self) -> Self {
        self.sanitize();
        self
    }
}

#[inline]
fn sanitize_f32(value: f32, fallback: f32, min: f32, max: f32) -> f32 {
    if value.is_finite() {
        value.clamp(min, max)
    } else {
        fallback.clamp(min, max)
    }
}

/// Returns the default configuration file path: `%APPDATA%\Vigil\config.toml`.
pub fn default_config_path() -> PathBuf {
    if let Some(appdata) = std::env::var_os("APPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(appdata).join("Vigil").join("config.toml");
    }
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(profile)
            .join("AppData")
            .join("Roaming")
            .join("Vigil")
            .join("config.toml");
    }
    PathBuf::from("Vigil").join("config.toml")
}

/// Returns the default log directory: `%LOCALAPPDATA%\Vigil\logs`.
pub fn default_log_dir() -> PathBuf {
    if let Some(local) = std::env::var_os("LOCALAPPDATA").filter(|v| !v.is_empty()) {
        return PathBuf::from(local).join("Vigil").join("logs");
    }
    if let Some(profile) = std::env::var_os("USERPROFILE").filter(|v| !v.is_empty()) {
        return PathBuf::from(profile)
            .join("AppData")
            .join("Local")
            .join("Vigil")
            .join("logs");
    }
    PathBuf::from("Vigil").join("logs")
}

/// Returns the annotated default `config.toml` template aligned with PRODUCT_PLAN.md §8.7.
pub fn default_config_toml() -> &'static str {
    DEFAULT_CONFIG_TOML
}

/// Persists `cfg` as formatted TOML to `path` (creating parent directories if needed).
pub fn save_config(path: &Path, cfg: &Config) -> Result<(), ConfigError> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
            path: parent.to_path_buf(),
            source,
        })?;
    }
    let body = toml::to_string_pretty(cfg)
        .map_err(|err| ConfigError::InvalidPath(format!("配置序列化失败: {err}")))?;
    let content = format!(
        "# VIGIL 配置文件 · 修改保存后约 300 ms 自动热重载\n\
         # 主题可选: pi-light | pi-dark | pi-auto | steel | mono-amber | high-contrast\n\
         # 模式可选: window | appbar | overlay\n\n{body}"
    );
    fs::write(path, content).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })
}

/// Loads configuration from `path`, creating parent directories and writing the default template
/// on first run.
///
/// - Never panics on malformed TOML or invalid UTF-8: returns `(Config::default(), Some(err_msg))`.
/// - Clamps out-of-range numeric values to safe bounds (`fast_hz`, `height_px`, `proc.count`, etc.).
pub fn load_or_create(path: &Path) -> Result<(Config, Option<String>), ConfigError> {
    if !path.exists() {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent).map_err(|source| ConfigError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
        }
        fs::write(path, default_config_toml()).map_err(|source| ConfigError::Io {
            path: path.to_path_buf(),
            source,
        })?;
        return Ok((Config::default().sanitized(), None));
    }

    let bytes = fs::read(path).map_err(|source| ConfigError::Io {
        path: path.to_path_buf(),
        source,
    })?;

    match parse_config_bytes(&bytes) {
        Ok(cfg) => Ok((cfg, None)),
        Err(err_msg) => Ok((Config::default().sanitized(), Some(err_msg))),
    }
}

fn parse_config_bytes(bytes: &[u8]) -> Result<Config, String> {
    let raw = std::str::from_utf8(bytes)
        .map_err(|err| format!("配置文件不是有效的 UTF-8 编码: {err}"))?;
    let content = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    let mut cfg: Config =
        toml::from_str(content).map_err(|err| format!("配置文件解析失败: {err}"))?;
    cfg.sanitize();
    Ok(cfg)
}

/// Active configuration file watcher with 300 ms debouncing.
///
/// Watches the target file's parent directory so atomic editor saves (`write-temp + rename`)
/// are reliably detected. Dropping `ConfigWatcher` stops the watcher and joins its worker thread.
pub struct ConfigWatcher {
    watcher: Option<RecommendedWatcher>,
    worker: Option<JoinHandle<()>>,
}

impl ConfigWatcher {
    /// Starts watching `path` and forwards debounced reload/error events to `tx`.
    pub fn start(path: PathBuf, tx: Sender<PlatformEvent>) -> Result<Self, ConfigError> {
        start_watcher(path, tx)
    }
}

impl Drop for ConfigWatcher {
    fn drop(&mut self) {
        // Drop the notify watcher first so its channel sender closes and wakes the worker thread.
        self.watcher.take();
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

/// Starts watching `path`'s parent directory with 300 ms debouncing.
///
/// - On valid reload: emits `PlatformEvent::ConfigReloaded(Box<Config>)`.
/// - On parse/read error: emits `PlatformEvent::ConfigError(msg)` without replacing caller's
///   active configuration.
pub fn start_watcher(
    path: PathBuf,
    tx: Sender<PlatformEvent>,
) -> Result<ConfigWatcher, ConfigError> {
    let abs_path = if path.is_absolute() {
        path
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(&path))
            .unwrap_or(path)
    };

    let target_name = abs_path
        .file_name()
        .ok_or_else(|| {
            ConfigError::InvalidPath(format!(
                "config path `{}` has no file name",
                abs_path.display()
            ))
        })?
        .to_os_string();

    let watch_dir = abs_path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| {
            ConfigError::InvalidPath(format!(
                "config path `{}` has no parent directory",
                abs_path.display()
            ))
        })?
        .to_path_buf();

    if !watch_dir.exists() {
        fs::create_dir_all(&watch_dir).map_err(|source| ConfigError::Io {
            path: watch_dir.clone(),
            source,
        })?;
    }

    let (raw_tx, raw_rx) = mpsc::channel::<notify::Result<Event>>();
    let mut watcher = RecommendedWatcher::new(raw_tx, notify::Config::default())?;
    watcher.watch(&watch_dir, RecursiveMode::NonRecursive)?;

    let worker = thread::Builder::new()
        .name("vigil-config-watcher".to_string())
        .spawn(move || {
            watcher_debounce_loop(abs_path, target_name, raw_rx, tx);
        })
        .map_err(|source| ConfigError::Io {
            path: watch_dir,
            source,
        })?;

    Ok(ConfigWatcher {
        watcher: Some(watcher),
        worker: Some(worker),
    })
}

fn watcher_debounce_loop(
    config_path: PathBuf,
    target_name: std::ffi::OsString,
    raw_rx: mpsc::Receiver<notify::Result<Event>>,
    tx: Sender<PlatformEvent>,
) {
    let mut pending_deadline: Option<Instant> = None;

    loop {
        match pending_deadline {
            None => match raw_rx.recv() {
                Ok(Ok(event)) => {
                    if is_relevant_config_event(&event, &target_name) {
                        pending_deadline = Some(Instant::now() + WATCH_DEBOUNCE);
                    }
                }
                Ok(Err(err)) => {
                    log::warn!("Config watcher backend error: {err}");
                }
                Err(_) => break,
            },
            Some(deadline) => {
                let wait = deadline.saturating_duration_since(Instant::now());
                match raw_rx.recv_timeout(wait) {
                    Ok(Ok(event)) => {
                        if is_relevant_config_event(&event, &target_name) {
                            pending_deadline = Some(Instant::now() + WATCH_DEBOUNCE);
                        }
                    }
                    Ok(Err(err)) => {
                        log::warn!("Config watcher backend error: {err}");
                    }
                    Err(RecvTimeoutError::Timeout) => {
                        pending_deadline = None;
                        let event = reload_config_event(&config_path);
                        if tx.send(event).is_err() {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        }
    }
}

fn is_relevant_config_event(event: &Event, target_name: &OsStr) -> bool {
    if matches!(event.kind, EventKind::Access(_)) {
        return false;
    }
    event.paths.iter().any(|p| {
        p.file_name()
            .is_some_and(|name| os_str_eq_ignore_case(name, target_name))
    })
}

#[inline]
fn os_str_eq_ignore_case(a: &OsStr, b: &OsStr) -> bool {
    // Windows NTFS file names are case-insensitive.
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

fn reload_config_event(path: &Path) -> PlatformEvent {
    match read_bytes_with_retry(path) {
        Ok(bytes) => match parse_config_bytes(&bytes) {
            Ok(cfg) => PlatformEvent::ConfigReloaded(Box::new(cfg)),
            Err(err_msg) => PlatformEvent::ConfigError(err_msg),
        },
        Err(err) => PlatformEvent::ConfigError(format!("读取配置文件失败: {err}")),
    }
}

/// Retries briefly on transient sharing violations / mid-rename races from external editors.
fn read_bytes_with_retry(path: &Path) -> io::Result<Vec<u8>> {
    const MAX_ATTEMPTS: usize = 4;
    let mut last_err = None;
    for attempt in 0..MAX_ATTEMPTS {
        match fs::read(path) {
            Ok(bytes) => return Ok(bytes),
            Err(err) => {
                let transient = matches!(
                    err.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                ) || err.raw_os_error() == Some(32); // ERROR_SHARING_VIOLATION
                last_err = Some(err);
                if !transient || attempt + 1 == MAX_ATTEMPTS {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::other("failed to read config file")))
}

/// Initializes asynchronous rolling daily file logging at
/// `%LOCALAPPDATA%\Vigil\logs\vigil-YYYY-MM-DD.log`.
///
/// - Retains at most 3 daily log files on startup (removes older `vigil-YYYY-MM-DD.log` files).
/// - All disk writes are offloaded to a dedicated background thread via a non-blocking bounded
///   channel so the UI thread never performs synchronous file IO.
pub fn init_logging() -> Result<(), ConfigError> {
    let log_dir = default_log_dir();
    init_logging_in_dir(&log_dir)
}

fn init_logging_in_dir(log_dir: &Path) -> Result<(), ConfigError> {
    fs::create_dir_all(log_dir).map_err(|source| ConfigError::Io {
        path: log_dir.to_path_buf(),
        source,
    })?;

    let log_path = log_dir.join(today_log_file_name());
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&log_path)
        .map_err(|source| ConfigError::Io {
            path: log_path.clone(),
            source,
        })?;

    // Clean up stale daily logs, keeping at most 3 files (including today's).
    let _ = cleanup_old_logs(log_dir, LOG_RETENTION_COUNT);

    let async_writer = AsyncFileWriter::spawn(file).map_err(|source| ConfigError::Io {
        path: log_path,
        source,
    })?;

    let mut builder = ConfigBuilder::new();
    let log_cfg = match builder.set_time_offset_to_local() {
        Ok(b) => b.build(),
        Err(b) => b.build(),
    };

    WriteLogger::init(LevelFilter::Info, log_cfg, async_writer)
        .map_err(|err| ConfigError::Log(err.to_string()))
}

/// Returns today's log filename in `vigil-YYYY-MM-DD.log` format using Windows local time.
pub fn today_log_file_name() -> String {
    // SAFETY: `GetLocalTime` is always safe and returns local wall-clock time.
    let st = unsafe { GetLocalTime() };
    format!("vigil-{:04}-{:02}-{:02}.log", st.wYear, st.wMonth, st.wDay)
}

/// Removes oldest `vigil-YYYY-MM-DD.log` files in `log_dir` so at most `keep` remain.
///
/// Returns the number of deleted files. Non-matching files are never touched.
pub fn cleanup_old_logs(log_dir: &Path, keep: usize) -> Result<usize, ConfigError> {
    let entries = fs::read_dir(log_dir).map_err(|source| ConfigError::Io {
        path: log_dir.to_path_buf(),
        source,
    })?;

    let mut log_files: Vec<(String, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if is_daily_log_filename(&name) {
            log_files.push((name, path));
        }
    }

    if log_files.len() <= keep {
        return Ok(0);
    }

    // ISO-8601 YYYY-MM-DD sorts chronologically in ascending lexicographical order.
    log_files.sort_by(|a, b| a.0.cmp(&b.0));
    let remove_count = log_files.len() - keep;
    let mut removed = 0;
    for (_, path) in log_files.into_iter().take(remove_count) {
        if fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

fn is_daily_log_filename(name: &str) -> bool {
    // Expected exact format: "vigil-YYYY-MM-DD.log" (20 ASCII bytes).
    let b = name.as_bytes();
    if b.len() != 20 {
        return false;
    }
    b.starts_with(b"vigil-")
        && b.ends_with(b".log")
        && b[6..10].iter().all(u8::is_ascii_digit)
        && b[10] == b'-'
        && b[11..13].iter().all(u8::is_ascii_digit)
        && b[13] == b'-'
        && b[14..16].iter().all(u8::is_ascii_digit)
}

enum LogWriteMsg {
    Bytes(Vec<u8>),
    Flush,
}

/// Non-blocking `io::Write` sink backed by a dedicated writer thread so callers (including the UI
/// thread) never perform synchronous disk IO.
struct AsyncFileWriter {
    tx: SyncSender<LogWriteMsg>,
}

impl AsyncFileWriter {
    fn spawn(file: File) -> io::Result<Self> {
        let (tx, rx) = mpsc::sync_channel::<LogWriteMsg>(LOG_CHANNEL_CAPACITY);
        thread::Builder::new()
            .name("vigil-log-writer".to_string())
            .spawn(move || {
                let mut writer = BufWriter::new(file);
                while let Ok(msg) = rx.recv() {
                    match msg {
                        LogWriteMsg::Bytes(bytes) => {
                            let _ = writer.write_all(&bytes);
                        }
                        LogWriteMsg::Flush => {
                            let _ = writer.flush();
                        }
                    }
                    // Drain queued items before flushing to batch disk writes.
                    while let Ok(next) = rx.try_recv() {
                        match next {
                            LogWriteMsg::Bytes(bytes) => {
                                let _ = writer.write_all(&bytes);
                            }
                            LogWriteMsg::Flush => {}
                        }
                    }
                    let _ = writer.flush();
                }
                let _ = writer.flush();
            })?;
        Ok(Self { tx })
    }
}

impl Write for AsyncFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Non-blocking: drop excess messages under extreme log bursts rather than stalling UI.
        let _ = self.tx.try_send(LogWriteMsg::Bytes(buf.to_vec()));
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        let _ = self.tx.try_send(LogWriteMsg::Flush);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_default_roundtrip_toml_and_json() {
        let cfg = Config::default();
        let toml_str = toml::to_string(&cfg).expect("serialize Config to TOML");
        let parsed: Config = toml::from_str(&toml_str).expect("deserialize Config from TOML");
        assert_eq!(cfg, parsed);

        let json_str = serde_json::to_string(&cfg).expect("serialize Config to JSON");
        let parsed_json: Config =
            serde_json::from_str(&json_str).expect("deserialize Config from JSON");
        assert_eq!(cfg, parsed_json);
    }

    #[test]
    fn config_partial_toml_falls_back_to_defaults() {
        let partial = r#"
            [window]
            mode = "overlay"
            height_px = 180

            [gpu]
            nvml_policy = "off"

            [proc]
            sort_by = "private_commit"
        "#;
        let cfg: Config = toml::from_str(partial).expect("parse partial TOML");
        assert_eq!(cfg.window.mode, WindowMode::Overlay);
        assert_eq!(cfg.window.height_px, 180);
        assert_eq!(cfg.window.display, "");
        assert_eq!(cfg.window.anchor, Anchor::Top);
        assert_eq!(cfg.gpu.nvml_policy, NvmlPolicy::Off);
        assert_eq!(cfg.proc.sort_by, ProcSortBy::PrivateCommit);
        assert_eq!(cfg.proc.count, 8);
        assert_eq!(cfg.layout.preset, LayoutPreset::Full);
        assert_eq!(cfg.alerts.cpu_warn, 70.0);
        assert_eq!(cfg.temp.bridge, TempBridge::None);
    }
}
