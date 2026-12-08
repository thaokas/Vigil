use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::Config;
use crate::metrics::FrameData;

pub mod dashboard;
pub mod format;
pub mod layout;
pub mod night;
pub mod popup;
pub mod presets;
pub mod renderer;
pub mod theme;
pub mod widgets;

/// Rendering backend identifier locked by Gate 1 (`T05`, `docs/SPIKE_DECISION.md`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RenderBackend {
    /// Native Win32 `windows-rs` + DXGI / Direct3D 11 / Direct2D / DirectWrite
    /// (explicitly bound to minimum-power iGPU with WARP fallback; ClearType enabled).
    Direct2D,
}

impl RenderBackend {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Direct2D => "direct2d",
        }
    }
}

/// Single locked rendering backend for the entire application.
pub const LOCKED_RENDER_BACKEND: RenderBackend = RenderBackend::Direct2D;

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("invalid window handle (HWND = {0:#x})")]
    InvalidHwnd(isize),
    #[error("invalid render surface dimensions: {width}x{height} @ {dpi} DPI")]
    InvalidSurface { width: u32, height: u32, dpi: u32 },
    #[error("renderer has not been initialized")]
    NotInitialized,
    #[error("Direct2D/DXGI device lost (HRESULT {hresult:#010x})")]
    DeviceLost { hresult: u32 },
    #[error("Win32/Direct2D API `{api}` failed (HRESULT {hresult:#010x}): {message}")]
    Backend {
        api: &'static str,
        hresult: u32,
        message: String,
    },
    #[error("{0}")]
    Other(String),
}

impl From<windows::core::Error> for RenderError {
    fn from(err: windows::core::Error) -> Self {
        Self::Backend {
            api: "windows",
            hresult: err.code().0 as u32,
            message: err.message(),
        }
    }
}

/// Native HWND-bound 2D rendering contract locked to `windows-rs` + Direct2D/DirectWrite.
///
/// Downstream implementations (`src/ui/renderer.rs`) must:
/// - Explicitly select a minimum-power DXGI adapter (`DXGI_GPU_PREFERENCE_MINIMUM_POWER`)
///   or fall back to WARP so the discrete GPU (e.g. RTX 4080) is never woken.
/// - Render onto an opaque surface (`DXGI_ALPHA_MODE_IGNORE`) with ClearType text
///   (`D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE`) and physical-pixel-aligned 1 px lines.
/// - Strictly redraw on demand (1 Hz hard-cut on `frame.snap.seq` or `RenderState` changes,
///   with zero tween animations).
pub trait Renderer {
    /// Returns the locked rendering backend identifier.
    fn backend(&self) -> RenderBackend {
        LOCKED_RENDER_BACKEND
    }

    /// Initializes DXGI/D3D11/Direct2D/DirectWrite resources bound to native `hwnd` at `dpi`.
    fn init(&mut self, hwnd: isize, dpi: u32) -> Result<(), RenderError>;

    /// Resizes the swap chain and updates DPI-dependent layout and typography metrics.
    fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<(), RenderError>;

    /// Renders a single frame from the latest metrics snapshot, configuration, and UI state.
    fn render(
        &mut self,
        frame: &FrameData,
        config: &Config,
        state: &RenderState,
    ) -> Result<(), RenderError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockKind {
    Clock,
    Cpu,
    Mem,
    Gpu,
    Net,
    Disk,
    Temp,
    Proc,
}

impl BlockKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "clock" => Some(Self::Clock),
            "cpu" => Some(Self::Cpu),
            "mem" => Some(Self::Mem),
            "gpu" => Some(Self::Gpu),
            "net" => Some(Self::Net),
            "disk" => Some(Self::Disk),
            "temp" => Some(Self::Temp),
            "proc" => Some(Self::Proc),
            _ => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clock => "clock",
            Self::Cpu => "cpu",
            Self::Mem => "mem",
            Self::Gpu => "gpu",
            Self::Net => "net",
            Self::Disk => "disk",
            Self::Temp => "temp",
            Self::Proc => "proc",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn right(self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(self) -> f32 {
        self.y + self.h
    }

    pub fn contains(self, px: f32, py: f32) -> bool {
        px >= self.x && px < self.right() && py >= self.y && py < self.bottom()
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AlertLevel {
    #[default]
    Normal,
    Warn,
    Danger,
    Stale,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum YAxisScale {
    FixedPct,
    FixedTemp,
    DynamicRate { min_floor: f32 },
}

/// Interactive UI buttons in the custom Pi-style windowed dashboard.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UiControl {
    ThemeCycle,
    TogglePin,
    OpenMenu,
    WinMinimize,
    WinMaximize,
    WinClose,
    SortProcMem,
    SortProcCpu,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RenderState {
    pub hovered: Option<BlockKind>,
    pub hovered_control: Option<UiControl>,
    pub window_maximized: bool,
    pub interact_active: bool,
    pub night_active: bool,
    pub oled_offset: (i32, i32),
    pub danger_pulse_alpha: Option<f32>,
    pub stale: bool,
    pub dpi_scale: f32,
}

impl Default for RenderState {
    fn default() -> Self {
        Self {
            hovered: None,
            hovered_control: None,
            window_maximized: false,
            interact_active: false,
            night_active: false,
            oled_offset: (0, 0),
            danger_pulse_alpha: None,
            stale: false,
            dpi_scale: 1.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::metrics::mock_frame;

    struct DummyD2DRenderer {
        hwnd: Option<isize>,
        size: (u32, u32),
        dpi: u32,
        last_seq: Option<u64>,
    }

    impl Default for DummyD2DRenderer {
        fn default() -> Self {
            Self {
                hwnd: None,
                size: (0, 0),
                dpi: 96,
                last_seq: None,
            }
        }
    }

    impl Renderer for DummyD2DRenderer {
        fn init(&mut self, hwnd: isize, dpi: u32) -> Result<(), RenderError> {
            if hwnd == 0 {
                return Err(RenderError::InvalidHwnd(hwnd));
            }
            if dpi == 0 {
                return Err(RenderError::InvalidSurface {
                    width: self.size.0,
                    height: self.size.1,
                    dpi,
                });
            }
            self.hwnd = Some(hwnd);
            self.dpi = dpi;
            Ok(())
        }

        fn resize(&mut self, width: u32, height: u32, dpi: u32) -> Result<(), RenderError> {
            if self.hwnd.is_none() {
                return Err(RenderError::NotInitialized);
            }
            if width == 0 || height == 0 || dpi == 0 {
                return Err(RenderError::InvalidSurface { width, height, dpi });
            }
            self.size = (width, height);
            self.dpi = dpi;
            Ok(())
        }

        fn render(
            &mut self,
            frame: &FrameData,
            _config: &Config,
            _state: &RenderState,
        ) -> Result<(), RenderError> {
            if self.hwnd.is_none() {
                return Err(RenderError::NotInitialized);
            }
            self.last_seq = Some(frame.snap.seq);
            Ok(())
        }
    }

    #[test]
    fn render_backend_is_locked_to_direct2d() {
        assert_eq!(LOCKED_RENDER_BACKEND, RenderBackend::Direct2D);
        assert_eq!(LOCKED_RENDER_BACKEND.as_str(), "direct2d");
    }

    #[test]
    fn native_hwnd_renderer_trait_contract() {
        let mut renderer = DummyD2DRenderer::default();
        assert_eq!(renderer.backend(), RenderBackend::Direct2D);

        let frame = mock_frame();
        let config = Config::default();
        let state = RenderState::default();

        assert!(matches!(
            renderer.render(&frame, &config, &state),
            Err(RenderError::NotInitialized)
        ));
        assert!(matches!(
            renderer.init(0, 96),
            Err(RenderError::InvalidHwnd(0))
        ));

        renderer.init(0x1234, 96).expect("init with valid HWND");
        renderer
            .resize(1440, 200, 96)
            .expect("resize to 1440x200 @ 96 DPI");
        renderer
            .render(&frame, &config, &state)
            .expect("render mock frame");
        assert_eq!(renderer.last_seq, Some(frame.snap.seq));
    }

    #[test]
    fn direct2d_directwrite_dxgi_d3d11_com_features_available() {
        use windows::Win32::Graphics::Direct2D::Common::D2D1_ALPHA_MODE_IGNORE;
        use windows::Win32::Graphics::Direct2D::D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE;
        use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP;
        use windows::Win32::Graphics::Direct3D11::D3D11_CREATE_DEVICE_BGRA_SUPPORT;
        use windows::Win32::Graphics::DirectWrite::DWRITE_FACTORY_TYPE_SHARED;
        use windows::Win32::Graphics::Dxgi::Common::DXGI_ALPHA_MODE_IGNORE;
        use windows::Win32::Graphics::Dxgi::DXGI_GPU_PREFERENCE_MINIMUM_POWER;
        use windows::Win32::System::Com::COINIT_APARTMENTTHREADED;

        assert_ne!(D2D1_TEXT_ANTIALIAS_MODE_CLEARTYPE.0, 0);
        assert_ne!(D2D1_ALPHA_MODE_IGNORE.0, 0);
        assert_eq!(DWRITE_FACTORY_TYPE_SHARED.0, 0);
        assert_ne!(DXGI_GPU_PREFERENCE_MINIMUM_POWER.0, 0);
        assert_ne!(DXGI_ALPHA_MODE_IGNORE.0, 0);
        assert_ne!(D3D11_CREATE_DEVICE_BGRA_SUPPORT.0, 0);
        assert_ne!(D3D_DRIVER_TYPE_WARP.0, 0);
        assert_ne!(COINIT_APARTMENTTHREADED.0, 0);
    }
}
