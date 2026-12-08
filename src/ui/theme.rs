use std::ffi::c_void;
use std::mem::size_of;

use windows::core::w;
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ, REG_DWORD,
    REG_VALUE_TYPE,
};

use crate::config::ThemeConfig;

/// Ordered list of built-in theme preset IDs and their human-readable labels.
pub const THEME_PRESETS: [(&str, &str); 6] = [
    ("pi-light", "Pi 浅色"),
    ("pi-dark", "Pi 深色"),
    ("pi-auto", "Pi 跟随系统"),
    ("steel", "工业深灰"),
    ("mono-amber", "琥珀仪表"),
    ("high-contrast", "高对比度"),
];

/// Returns the next theme preset name in the UI cycle order.
pub fn next_theme_name(current: &str) -> &'static str {
    let norm = normalize_theme_name(current);
    let idx = THEME_PRESETS
        .iter()
        .position(|&(id, _)| id == norm)
        .unwrap_or(0);
    THEME_PRESETS[(idx + 1) % THEME_PRESETS.len()].0
}

/// Normalizes aliases (`pi_light`, `light`, `dark`, etc.) to canonical preset IDs.
pub fn normalize_theme_name(raw: &str) -> &'static str {
    match raw.trim().to_ascii_lowercase().as_str() {
        "pi-light" | "pi_light" | "light" | "pi" => "pi-light",
        "pi-dark" | "pi_dark" | "dark" => "pi-dark",
        "pi-auto" | "pi_auto" | "auto" | "system" => "pi-auto",
        "mono-amber" | "mono_amber" => "mono-amber",
        "high-contrast" | "high_contrast" => "high-contrast",
        "steel" => "steel",
        _ => "pi-light",
    }
}

/// Returns a concise display badge label for the active theme preset.
pub fn theme_display_label(raw: &str) -> &'static str {
    let norm = normalize_theme_name(raw);
    THEME_PRESETS
        .iter()
        .find(|&&(id, _)| id == norm)
        .map(|&(_, label)| label)
        .unwrap_or("Pi 浅色")
}

/// Queries Windows Personalize registry to detect whether system apps use Light mode (`true`)
/// or Dark mode (`false`). Defaults to `true` (Light) if the key is unavailable.
pub fn is_windows_light_theme() -> bool {
    let mut hkey = HKEY::default();
    // SAFETY: Standard Win32 registry read on HKCU Personalize key.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            Some(0),
            KEY_READ,
            &mut hkey,
        )
    };
    if opened.is_err() {
        return true;
    }

    let mut value: u32 = 1;
    let mut size = size_of::<u32>() as u32;
    let mut val_type = REG_VALUE_TYPE(0);
    // SAFETY: Valid HKEY and properly sized DWORD output buffer.
    let res = unsafe {
        RegQueryValueExW(
            hkey,
            w!("AppsUseLightTheme"),
            None,
            Some(&mut val_type),
            Some((&mut value as *mut u32) as *mut u8),
            Some(&mut size),
        )
    };
    // SAFETY: Closing key handle opened above.
    unsafe {
        let _ = RegCloseKey(hkey);
    }

    if res.is_ok() && val_type == REG_DWORD && size == size_of::<u32>() as u32 {
        value != 0
    } else {
        true
    }
}

/// Helper to keep `c_void` import warning-free if needed later.
#[allow(dead_code)]
fn _unused(_: *const c_void) {}

/// 8-bit sRGBA color value with zero graphics-backend dependencies.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    /// Creates an opaque color (`alpha = 255`).
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self(r, g, b, 255)
    }

    /// Creates a color with explicit RGBA channels.
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self(r, g, b, a)
    }

    /// Parses `#RRGGBB`, `RRGGBB`, `#RRGGBBAA`, or `RRGGBBAA` (case-insensitive).
    pub fn from_hex(hex: &str) -> Option<Self> {
        let trimmed = hex.trim();
        let raw = trimmed.strip_prefix('#').unwrap_or(trimmed);
        match raw.len() {
            6 => {
                let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
                let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
                let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
                Some(Self(r, g, b, 255))
            }
            8 => {
                let r = u8::from_str_radix(&raw[0..2], 16).ok()?;
                let g = u8::from_str_radix(&raw[2..4], 16).ok()?;
                let b = u8::from_str_radix(&raw[4..6], 16).ok()?;
                let a = u8::from_str_radix(&raw[6..8], 16).ok()?;
                Some(Self(r, g, b, a))
            }
            _ => None,
        }
    }

    /// Returns a copy with its alpha channel replaced.
    pub const fn with_alpha(self, a: u8) -> Self {
        Self(self.0, self.1, self.2, a)
    }

    /// Scales RGB channel brightness by `factor`, clamping to `0..=255` and preserving alpha.
    pub fn scale_brightness(self, factor: f32) -> Self {
        let f = if factor.is_finite() {
            factor.max(0.0)
        } else {
            0.0
        };
        let scale = |c: u8| -> u8 { ((c as f32) * f).round().clamp(0.0, 255.0) as u8 };
        Self(scale(self.0), scale(self.1), scale(self.2), self.3)
    }

    /// Converts to normalized `[r, g, b, a]` floats in `0.0..=1.0`.
    pub fn to_f32_array(self) -> [f32; 4] {
        [
            self.0 as f32 / 255.0,
            self.1 as f32 / 255.0,
            self.2 as f32 / 255.0,
            self.3 as f32 / 255.0,
        ]
    }

    /// Computes WCAG 2.1 relative luminance for the RGB channels.
    pub fn relative_luminance(self) -> f64 {
        fn linearize(channel: u8) -> f64 {
            let s = channel as f64 / 255.0;
            if s <= 0.03928 {
                s / 12.92
            } else {
                ((s + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * linearize(self.0) + 0.7152 * linearize(self.1) + 0.0722 * linearize(self.2)
    }

    /// Computes WCAG 2.1 contrast ratio against `background` (`1.0..=21.0`).
    pub fn contrast_ratio(self, background: Self) -> f64 {
        let l1 = self.relative_luminance();
        let l2 = background.relative_luminance();
        let (lighter, darker) = if l1 >= l2 { (l1, l2) } else { (l2, l1) };
        (lighter + 0.05) / (darker + 0.05)
    }
}

/// Complete color palette tokens supporting Pi Light/Dark and classic industrial palettes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThemeTokens {
    pub is_light: bool,
    pub bg_deep: Rgba,
    pub bg_base: Rgba,
    pub bg_raise: Rgba,
    pub bg_panel_soft: Rgba,
    pub line_hair: Rgba,
    pub line_strong: Rgba,
    pub line_corner: Rgba,
    pub line_top: Rgba,
    pub track: Rgba,
    pub text_primary: Rgba,
    pub text_secondary: Rgba,
    pub text_label: Rgba,
    pub accent: Rgba,
    pub accent_alt: Rgba,
    pub warn: Rgba,
    pub danger: Rgba,
    pub magenta: Rgba,
    pub ok: Rgba,
    pub grid_faint: Rgba,
    pub grid_cross: Rgba,
}

const DEFAULT_STEEL_ACCENT_HEX: &str = "#22D3EE";
const NIGHT_ACCENT_BRIGHTNESS: f32 = 0.85;

impl ThemeTokens {
    /// `"pi-light"` — warm Moonstone paper editorial palette modeled on `https://pi.dev/`.
    pub const fn pi_light() -> Self {
        Self {
            is_light: true,
            bg_deep: Rgba::rgb(0xE1, 0xD9, 0xD2), // Parchment-tinted header
            bg_base: Rgba::rgb(0xEB, 0xE7, 0xE4), // #EBE7E4 Moonstone canvas
            bg_raise: Rgba::rgb(0xF4, 0xF2, 0xF0), // #F4F2F0 Warm White panel
            bg_panel_soft: Rgba::rgb(0xEE, 0xF1, 0xF3), // #EEF1F3 Cool White soft
            line_hair: Rgba::rgb(0xC7, 0xC0, 0xB9), // Crisp 1px drafting rule
            line_strong: Rgba::rgb(0x9E, 0x97, 0x90), // Stronger card/button edge
            line_corner: Rgba::rgb(0x8B, 0x84, 0x7D), // Warm-30 corner tick
            line_top: Rgba::rgb(0x4B, 0x60, 0x7C), // Tidal Blue top accent rule
            track: Rgba::rgb(0xDF, 0xD9, 0xD3),   // Recessed warm track
            text_primary: Rgba::rgb(0x25, 0x2F, 0x3D), // #252F3D Evening Blue ink
            text_secondary: Rgba::rgb(0x47, 0x52, 0x61), // Slate secondary copy
            text_label: Rgba::rgb(0x5C, 0x57, 0x52), // #5C5752 Driftwood label (>= 5.8:1)
            accent: Rgba::rgb(0x4B, 0x60, 0x7C),  // #4B607C Tidal Blue
            accent_alt: Rgba::rgb(0xB8, 0x6B, 0x52), // #B86B52 Terracotta Light
            warn: Rgba::rgb(0xBA, 0x76, 0x1E),    // Deep Sunkissed Ochre
            danger: Rgba::rgb(0xC2, 0x49, 0x34),  // Terracotta Rust Alert
            magenta: Rgba::rgb(0xA4, 0x57, 0x76), // Muted Plum
            ok: Rgba::rgb(0x37, 0x82, 0x54),      // Botanical Sage-Green
            grid_faint: Rgba::rgb(0xE0, 0xDA, 0xD5), // Subtle 20px drafting grid
            grid_cross: Rgba::rgb(0xC8, 0xC0, 0xB8), // 80px crosshair tick
        }
    }

    /// `"pi-dark"` — deep Evening Slate editorial palette modeled on `https://pi.dev/`.
    pub const fn pi_dark() -> Self {
        Self {
            is_light: false,
            bg_deep: Rgba::rgb(0x0D, 0x11, 0x16), // #0D1116 Deep Slate
            bg_base: Rgba::rgb(0x16, 0x1D, 0x27), // #161D27 Canvas Slate
            bg_raise: Rgba::rgb(0x21, 0x27, 0x30), // #212730 Panel Slate
            bg_panel_soft: Rgba::rgb(0x25, 0x2F, 0x3D), // #252F3D Evening Blue soft
            line_hair: Rgba::rgb(0x32, 0x3A, 0x45), // Subtle panel hairline
            line_strong: Rgba::rgb(0x52, 0x5C, 0x68), // Hover / active border
            line_corner: Rgba::rgb(0x75, 0x7D, 0x89), // Strong line token
            line_top: Rgba::rgb(0x6A, 0x9F, 0xCC), // Accent Blue top rule
            track: Rgba::rgb(0x19, 0x21, 0x2C),   // Recessed dark track
            text_primary: Rgba::rgb(0xEB, 0xE7, 0xE4), // #EBE7E4 Moonstone ink
            text_secondary: Rgba::rgb(0xB8, 0xBF, 0xC7), // Secondary slate copy
            text_label: Rgba::rgb(0x9F, 0xA4, 0xAB), // #9FA4AB Muted label
            accent: Rgba::rgb(0x6A, 0x9F, 0xCC),  // #6A9FCC Accent Blue
            accent_alt: Rgba::rgb(0xE1, 0xB0, 0x6E), // #E1B06E Sunkissed Gold
            warn: Rgba::rgb(0xE8, 0x99, 0x3A),    // #E8993A Warning stop
            danger: Rgba::rgb(0xE8, 0x70, 0x4F),  // #E8704F Error stop
            magenta: Rgba::rgb(0xF0, 0x90, 0x82), // #F09082 Pi Logo Coral
            ok: Rgba::rgb(0x5D, 0xB8, 0x7A),      // #5DB87A Success stop
            grid_faint: Rgba::rgb(0x1D, 0x25, 0x31), // Subtle 20px drafting grid
            grid_cross: Rgba::rgb(0x2C, 0x38, 0x49), // 80px crosshair tick
        }
    }

    /// Classic `"steel"` industrial dark palette (`PRODUCT_PLAN.md` §6.3).
    pub const fn steel() -> Self {
        Self {
            is_light: false,
            bg_deep: Rgba::rgb(0x05, 0x06, 0x08),
            bg_base: Rgba::rgb(0x07, 0x08, 0x0A),  // #07080A
            bg_raise: Rgba::rgb(0x0C, 0x0E, 0x11), // #0C0E11
            bg_panel_soft: Rgba::rgb(0x12, 0x15, 0x1A), // #12151A
            line_hair: Rgba::rgb(0x17, 0x19, 0x1C), // #17191C
            line_strong: Rgba::rgb(0x2A, 0x30, 0x36), // #2A3036
            line_corner: Rgba::rgb(0x2A, 0x30, 0x36), // #2A3036
            line_top: Rgba::rgb(0x1D, 0x22, 0x26), // #1D2226
            track: Rgba::rgb(0x14, 0x16, 0x1A),    // #14161A
            text_primary: Rgba::rgb(0xE8, 0xEC, 0xEF), // #E8ECEF
            text_secondary: Rgba::rgb(0x9A, 0xA3, 0xAA), // #9AA3AA
            text_label: Rgba::rgb(0x7A, 0x82, 0x88), // #7A8288
            accent: Rgba::rgb(0x22, 0xD3, 0xEE),   // #22D3EE
            accent_alt: Rgba::rgb(0xF4, 0x72, 0xB6), // #F472B6
            warn: Rgba::rgb(0xF5, 0xA5, 0x24),     // #F5A524
            danger: Rgba::rgb(0xFF, 0x5A, 0x3C),   // #FF5A3C
            magenta: Rgba::rgb(0xF4, 0x72, 0xB6),  // #F472B6
            ok: Rgba::rgb(0x3D, 0xDC, 0x97),       // #3DDC97
            grid_faint: Rgba::new(0xFF, 0xFF, 0xFF, 0x08),
            grid_cross: Rgba::new(0xFF, 0xFF, 0xFF, 0x14),
        }
    }

    /// `"mono-amber"` monochrome amber instrument palette.
    pub const fn mono_amber() -> Self {
        Self {
            is_light: false,
            bg_deep: Rgba::rgb(0x06, 0x05, 0x03),
            bg_base: Rgba::rgb(0x08, 0x07, 0x05),  // #080705
            bg_raise: Rgba::rgb(0x0F, 0x0D, 0x09), // #0F0D09
            bg_panel_soft: Rgba::rgb(0x16, 0x13, 0x0D),
            line_hair: Rgba::rgb(0x1D, 0x19, 0x13), // #1D1913
            line_strong: Rgba::rgb(0x35, 0x2D, 0x20),
            line_corner: Rgba::rgb(0x35, 0x2D, 0x20), // #352D20
            line_top: Rgba::rgb(0x24, 0x1E, 0x16),    // #241E16
            track: Rgba::rgb(0x17, 0x14, 0x0F),       // #17140F
            text_primary: Rgba::rgb(0xF3, 0xE7, 0xD3), // #F3E7D3
            text_secondary: Rgba::rgb(0xB8, 0xA3, 0x82), // #B8A382
            text_label: Rgba::rgb(0x95, 0x81, 0x63),  // #958163 (>= 5.3:1)
            accent: Rgba::rgb(0xF5, 0xA5, 0x24),      // #F5A524
            accent_alt: Rgba::rgb(0xE8, 0x8D, 0x67),  // #E88D67
            warn: Rgba::rgb(0xFB, 0xBF, 0x24),        // #FBBF24
            danger: Rgba::rgb(0xFF, 0x5A, 0x3C),      // #FF5A3C
            magenta: Rgba::rgb(0xE8, 0x8D, 0x67),     // #E88D67
            ok: Rgba::rgb(0xD9, 0xA7, 0x4A),          // #D9A74A
            grid_faint: Rgba::new(0xFF, 0xF4, 0xE0, 0x08),
            grid_cross: Rgba::new(0xFF, 0xF4, 0xE0, 0x14),
        }
    }

    /// `"high-contrast"` accessibility palette with elevated legibility.
    pub const fn high_contrast() -> Self {
        Self {
            is_light: false,
            bg_deep: Rgba::rgb(0x00, 0x00, 0x00),
            bg_base: Rgba::rgb(0x00, 0x00, 0x00),  // #000000
            bg_raise: Rgba::rgb(0x0A, 0x0B, 0x0D), // #0A0B0D
            bg_panel_soft: Rgba::rgb(0x13, 0x16, 0x1B),
            line_hair: Rgba::rgb(0x2C, 0x31, 0x38), // #2C3138
            line_strong: Rgba::rgb(0x4C, 0x56, 0x62),
            line_corner: Rgba::rgb(0x4C, 0x56, 0x62), // #4C5662
            line_top: Rgba::rgb(0x36, 0x3D, 0x46),    // #363D46
            track: Rgba::rgb(0x1B, 0x1F, 0x24),       // #1B1F24
            text_primary: Rgba::rgb(0xF8, 0xFA, 0xFC), // #F8FAFC
            text_secondary: Rgba::rgb(0xC6, 0xCF, 0xD6), // #C6CFD6
            text_label: Rgba::rgb(0x9C, 0xA6, 0xB0),  // #9CA6B0
            accent: Rgba::rgb(0x38, 0xE8, 0xFF),      // #38E8FF
            accent_alt: Rgba::rgb(0xFF, 0x85, 0xC8),
            warn: Rgba::rgb(0xFF, 0xB8, 0x33),    // #FFB833
            danger: Rgba::rgb(0xFF, 0x6B, 0x4A),  // #FF6B4A
            magenta: Rgba::rgb(0xFF, 0x85, 0xC8), // #FF85C8
            ok: Rgba::rgb(0x4E, 0xEA, 0xA7),      // #4EEAA7
            grid_faint: Rgba::new(0xFF, 0xFF, 0xFF, 0x0C),
            grid_cross: Rgba::new(0xFF, 0xFF, 0xFF, 0x1A),
        }
    }
}

impl Default for ThemeTokens {
    fn default() -> Self {
        Self::pi_light()
    }
}

/// Resolves theme tokens from configuration preset (`"pi-light"`, `"pi-dark"`, `"pi-auto"`,
/// `"steel"`, `"mono-amber"`, `"high-contrast"`), optional `cfg.accent` hex override, and
/// night-mode dimming.
pub fn resolve_theme(cfg: &ThemeConfig, night_active: bool) -> ThemeTokens {
    let preset = cfg.name.trim().to_ascii_lowercase();
    let (mut tokens, is_steel, is_pi) = match preset.as_str() {
        "pi-light" | "pi_light" | "light" | "pi" => (ThemeTokens::pi_light(), false, true),
        "pi-dark" | "pi_dark" | "dark" => (ThemeTokens::pi_dark(), false, true),
        "pi-auto" | "pi_auto" | "auto" | "system" => {
            if is_windows_light_theme() {
                (ThemeTokens::pi_light(), false, true)
            } else {
                (ThemeTokens::pi_dark(), false, true)
            }
        }
        "mono-amber" | "mono_amber" => (ThemeTokens::mono_amber(), false, false),
        "high-contrast" | "high_contrast" => (ThemeTokens::high_contrast(), false, false),
        "steel" => (ThemeTokens::steel(), true, false),
        _ => (ThemeTokens::pi_light(), false, true),
    };

    let accent_trimmed = cfg.accent.trim();
    if !accent_trimmed.is_empty() {
        // Preserve non-steel preset default accents when cfg.accent is left at steel's legacy default.
        let should_override =
            is_steel || !accent_trimmed.eq_ignore_ascii_case(DEFAULT_STEEL_ACCENT_HEX);
        if should_override {
            if let Some(custom_accent) = Rgba::from_hex(accent_trimmed) {
                tokens.accent = custom_accent;
                if is_pi {
                    tokens.line_top = custom_accent;
                }
            }
        }
    }

    if night_active {
        if tokens.is_light {
            // In night mode, transition Pi Light smoothly to low-glare Pi Dark.
            tokens = ThemeTokens::pi_dark();
        }
        tokens.bg_deep = Rgba::rgb(0x05, 0x06, 0x08);
        tokens.bg_base = Rgba::rgb(0x05, 0x06, 0x08); // #050608
        tokens.bg_raise = Rgba::rgb(0x09, 0x0B, 0x0E); // #090B0E
        tokens.bg_panel_soft = Rgba::rgb(0x0D, 0x10, 0x14);
        tokens.line_hair = Rgba::rgb(0x13, 0x15, 0x18); // #131518
        tokens.line_strong = Rgba::rgb(0x22, 0x27, 0x2C);
        tokens.line_corner = Rgba::rgb(0x22, 0x27, 0x2C); // #22272C
        tokens.line_top = Rgba::rgb(0x18, 0x1C, 0x20); // #181C20
        tokens.track = Rgba::rgb(0x10, 0x12, 0x16); // #101216
        tokens.text_primary = Rgba::rgb(0xD5, 0xDB, 0xDF); // #D5DBDF
        tokens.text_secondary = Rgba::rgb(0x8E, 0x97, 0x9E); // #8E979E
        tokens.text_label = if is_steel {
            Rgba::rgb(0x74, 0x7C, 0x82) // #747C82 (~4.77:1 vs #050608, >= AA)
        } else {
            let dimmed = tokens.text_label.scale_brightness(0.92);
            if dimmed.contrast_ratio(tokens.bg_base) >= 4.5 {
                dimmed
            } else {
                Rgba::rgb(0x74, 0x7C, 0x82)
            }
        };
        tokens.accent = tokens.accent.scale_brightness(NIGHT_ACCENT_BRIGHTNESS);
        tokens.accent_alt = tokens.accent_alt.scale_brightness(NIGHT_ACCENT_BRIGHTNESS);
        tokens.warn = tokens.warn.scale_brightness(NIGHT_ACCENT_BRIGHTNESS);
        tokens.danger = tokens.danger.scale_brightness(NIGHT_ACCENT_BRIGHTNESS);
        tokens.magenta = tokens.magenta.scale_brightness(NIGHT_ACCENT_BRIGHTNESS);
        tokens.ok = tokens.ok.scale_brightness(NIGHT_ACCENT_BRIGHTNESS);
    }

    tokens
}
