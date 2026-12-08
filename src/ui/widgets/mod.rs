pub mod bar;
pub mod heatmap;
pub mod metric_cell;
pub mod proc_table;
pub mod sparkline;

use std::collections::HashMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::core::{Interface, HSTRING, PCWSTR};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW,
    D2D1_FIGURE_END_CLOSED, D2D1_FIGURE_END_OPEN, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1DeviceContext, ID2D1Factory1, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_ALIASED,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_NONE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteFactory, IDWriteFactory5, IDWriteFontCollection, IDWriteInMemoryFontFileLoader,
    IDWriteTextFormat, IDWriteTextLayout, IDWriteTextLayout1, IDWriteTypography,
    DWRITE_FONT_FEATURE, DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT, DWRITE_FONT_WEIGHT_MEDIUM,
    DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_LINE_METRICS,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING,
    DWRITE_TEXT_METRICS, DWRITE_TEXT_RANGE, DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};

use crate::ui::theme::{Rgba, ThemeTokens};
use crate::ui::{RectF, RenderError};

/// Relative path to the optional embedded monospace digit subset font (`ADR-007`).
const EMBEDDED_MONO_FONT_REL_PATH: &str = "assets/fonts/JetBrainsMono-Subset.ttf";

/// Logical font family role used by widgets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FontRole {
    Mono,
    Sans,
    Serif,
}

/// Text weight mapped to DirectWrite weights.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextWeight {
    Regular,
    Medium,
    SemiBold,
}

impl TextWeight {
    fn to_dwrite(self) -> DWRITE_FONT_WEIGHT {
        match self {
            Self::Regular => DWRITE_FONT_WEIGHT_NORMAL,
            Self::Medium => DWRITE_FONT_WEIGHT_MEDIUM,
            Self::SemiBold => DWRITE_FONT_WEIGHT_SEMI_BOLD,
        }
    }
}

/// Horizontal text alignment.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextAlign {
    Left,
    Center,
    Right,
}

impl TextAlign {
    fn to_dwrite(self) -> DWRITE_TEXT_ALIGNMENT {
        match self {
            Self::Left => DWRITE_TEXT_ALIGNMENT_LEADING,
            Self::Center => DWRITE_TEXT_ALIGNMENT_CENTER,
            Self::Right => DWRITE_TEXT_ALIGNMENT_TRAILING,
        }
    }
}

/// Complete typographic specification for drawing text via [`D2DCanvas`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TextStyle {
    pub role: FontRole,
    pub size: f32,
    pub weight: TextWeight,
    pub align: TextAlign,
    pub vcenter: bool,
    pub tabular: bool,
    pub ellipsis: bool,
    /// Character tracking in `em` units (e.g. `0.09` = `+0.09em`, `-0.02` = `-0.02em`).
    pub letter_spacing_em: f32,
}

impl TextStyle {
    pub const fn mono(size: f32, weight: TextWeight) -> Self {
        Self {
            role: FontRole::Mono,
            size,
            weight,
            align: TextAlign::Left,
            vcenter: false,
            tabular: true,
            ellipsis: false,
            letter_spacing_em: 0.0,
        }
    }

    pub const fn sans(size: f32, weight: TextWeight) -> Self {
        Self {
            role: FontRole::Sans,
            size,
            weight,
            align: TextAlign::Left,
            vcenter: false,
            tabular: false,
            ellipsis: true,
            letter_spacing_em: 0.0,
        }
    }

    pub const fn serif(size: f32, weight: TextWeight) -> Self {
        Self {
            role: FontRole::Serif,
            size,
            weight,
            align: TextAlign::Left,
            vcenter: false,
            tabular: false,
            ellipsis: true,
            letter_spacing_em: 0.0,
        }
    }

    pub const fn with_align(mut self, align: TextAlign) -> Self {
        self.align = align;
        self
    }

    pub const fn with_vcenter(mut self, vcenter: bool) -> Self {
        self.vcenter = vcenter;
        self
    }

    pub const fn with_tabular(mut self, tabular: bool) -> Self {
        self.tabular = tabular;
        self
    }

    pub const fn with_ellipsis(mut self, ellipsis: bool) -> Self {
        self.ellipsis = ellipsis;
        self
    }

    pub const fn with_letter_spacing(mut self, em: f32) -> Self {
        self.letter_spacing_em = em;
        self
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct FormatKey {
    role: FontRole,
    size_tenths: u32,
    weight: TextWeight,
    align: TextAlign,
    vcenter: bool,
    ellipsis: bool,
}

/// Resolves and caches DirectWrite font families, tabular typography, and text formats.
pub struct FontRegistry {
    dwrite: IDWriteFactory,
    mono_family: String,
    sans_family: String,
    serif_family: String,
    cjk_fallbacks_key: Vec<String>,
    custom_mono_collection: Option<IDWriteFontCollection>,
    in_memory_loader: Option<(IDWriteFactory5, IDWriteInMemoryFontFileLoader)>,
    tabular_typography: IDWriteTypography,
    formats: HashMap<FormatKey, IDWriteTextFormat>,
}

impl FontRegistry {
    pub fn new(dwrite: IDWriteFactory, cjk_fallbacks: &[String]) -> Result<Self, RenderError> {
        let (custom_mono_collection, in_memory_loader, custom_mono_name) =
            try_load_embedded_mono_font(&dwrite);

        let mono_family = if let Some(name) = custom_mono_name {
            name
        } else {
            resolve_first_installed_family(
                &dwrite,
                &[
                    "JetBrains Mono",
                    "Cascadia Mono",
                    "IBM Plex Mono",
                    "Consolas",
                ],
                "Consolas",
            )
        };

        let sans_family = resolve_sans_family(&dwrite, cjk_fallbacks);
        let serif_family = resolve_first_installed_family(
            &dwrite,
            &["Georgia", "Cambria", "Times New Roman"],
            "Georgia",
        );

        // SAFETY: `dwrite` is a valid DirectWrite factory.
        let tabular_typography = unsafe { dwrite.CreateTypography() }?;
        let tnum = DWRITE_FONT_FEATURE {
            nameTag: DWRITE_FONT_FEATURE_TAG_TABULAR_FIGURES,
            parameter: 1,
        };
        // SAFETY: `tabular_typography` is valid.
        unsafe { tabular_typography.AddFontFeature(tnum) }?;

        log::info!(
            "DirectWrite fonts resolved: mono='{}' (custom={}), sans='{}', serif='{}'",
            mono_family,
            custom_mono_collection.is_some(),
            sans_family,
            serif_family
        );

        Ok(Self {
            dwrite,
            mono_family,
            sans_family,
            serif_family,
            cjk_fallbacks_key: cjk_fallbacks.to_vec(),
            custom_mono_collection,
            in_memory_loader,
            tabular_typography,
            formats: HashMap::new(),
        })
    }

    /// Updates CJK/sans fallback chain when configuration changes.
    pub fn update_cjk_fallbacks(&mut self, cjk_fallbacks: &[String]) {
        if self.cjk_fallbacks_key == cjk_fallbacks {
            return;
        }
        let next = resolve_sans_family(&self.dwrite, cjk_fallbacks);
        self.cjk_fallbacks_key = cjk_fallbacks.to_vec();
        if next != self.sans_family {
            self.sans_family = next;
            self.formats.retain(|k, _| k.role != FontRole::Sans);
        }
    }

    pub fn mono_family(&self) -> &str {
        &self.mono_family
    }

    pub fn sans_family(&self) -> &str {
        &self.sans_family
    }

    fn get_or_create_format(&mut self, style: TextStyle) -> Result<IDWriteTextFormat, RenderError> {
        let key = FormatKey {
            role: style.role,
            size_tenths: (style.size.max(1.0) * 10.0).round() as u32,
            weight: style.weight,
            align: style.align,
            vcenter: style.vcenter,
            ellipsis: style.ellipsis,
        };
        if let Some(fmt) = self.formats.get(&key) {
            return Ok(fmt.clone());
        }

        let family_name = match style.role {
            FontRole::Mono => self.mono_family.as_str(),
            FontRole::Sans => self.sans_family.as_str(),
            FontRole::Serif => self.serif_family.as_str(),
        };
        let font_collection: Option<&IDWriteFontCollection> = match style.role {
            FontRole::Mono => self.custom_mono_collection.as_ref(),
            FontRole::Sans | FontRole::Serif => None,
        };

        let family_h = HSTRING::from(family_name);
        let locale_h = HSTRING::from("zh-CN");

        // SAFETY: All strings and handles are valid for the duration of the call.
        let fmt = unsafe {
            self.dwrite.CreateTextFormat(
                &family_h,
                font_collection,
                style.weight.to_dwrite(),
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                style.size.max(1.0),
                &locale_h,
            )
        }?;

        // SAFETY: `fmt` is a valid `IDWriteTextFormat`.
        unsafe {
            fmt.SetTextAlignment(style.align.to_dwrite())?;
            fmt.SetParagraphAlignment(if style.vcenter {
                DWRITE_PARAGRAPH_ALIGNMENT_CENTER
            } else {
                DWRITE_PARAGRAPH_ALIGNMENT_NEAR
            })?;
            fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP)?;
            if style.ellipsis {
                let trimming = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                if let Ok(ellipsis_sign) = self.dwrite.CreateEllipsisTrimmingSign(&fmt) {
                    let _ = fmt.SetTrimming(&trimming, &ellipsis_sign);
                } else {
                    let _ = fmt.SetTrimming(&trimming, None);
                }
            }
        }

        self.formats.insert(key, fmt.clone());
        Ok(fmt)
    }

    fn create_layout(
        &mut self,
        text: &str,
        style: TextStyle,
        max_w: f32,
        max_h: f32,
    ) -> Result<IDWriteTextLayout, RenderError> {
        let fmt = self.get_or_create_format(style)?;
        let utf16: Vec<u16> = text.encode_utf16().collect();
        let safe_w = max_w.max(1.0);
        let safe_h = max_h.max(1.0);

        // SAFETY: `utf16` slice and `fmt` are valid.
        let layout = unsafe { self.dwrite.CreateTextLayout(&utf16, &fmt, safe_w, safe_h) }?;
        let range = DWRITE_TEXT_RANGE {
            startPosition: 0,
            length: utf16.len() as u32,
        };

        if range.length > 0 {
            if style.tabular {
                // SAFETY: `layout` and `tabular_typography` are valid.
                let _ = unsafe { layout.SetTypography(&self.tabular_typography, range) };
            }
            if style.letter_spacing_em.abs() > 1e-4 {
                if let Ok(layout1) = layout.cast::<IDWriteTextLayout1>() {
                    let spacing = style.size * style.letter_spacing_em;
                    // Trailing spacing mirrors CSS `letter-spacing`.
                    // SAFETY: `layout1` is a valid `IDWriteTextLayout1`.
                    let _ = unsafe { layout1.SetCharacterSpacing(0.0, spacing, 0.0, range) };
                }
            }
        }

        Ok(layout)
    }
}

impl Drop for FontRegistry {
    fn drop(&mut self) {
        self.formats.clear();
        self.custom_mono_collection.take();
        if let Some((factory5, loader)) = self.in_memory_loader.take() {
            // SAFETY: Loader was registered with `factory5`.
            let _ = unsafe { factory5.UnregisterFontFileLoader(&loader) };
        }
    }
}

macro_rules! d2d_pt {
    ($x:expr, $y:expr) => {{
        let mut p = D2D1_BEZIER_SEGMENT::default().point1;
        p.x = $x;
        p.y = $y;
        p
    }};
}

/// Converts [`Rgba`] to Direct2D [`D2D1_COLOR_F`].
#[inline]
pub fn rgba_to_d2d(color: Rgba) -> D2D1_COLOR_F {
    let [r, g, b, a] = color.to_f32_array();
    D2D1_COLOR_F { r, g, b, a }
}

/// Blends `fg` toward `bg` by `opacity` (`0.0..=1.0`) to produce an opaque color suitable for
/// crisp ClearType rendering (e.g., `0.40` for `AlertLevel::Stale`).
pub fn blend_over(fg: Rgba, bg: Rgba, opacity: f32) -> Rgba {
    let a = opacity.clamp(0.0, 1.0) * (fg.3 as f32 / 255.0);
    let mix = |f: u8, b: u8| -> u8 {
        ((f as f32) * a + (b as f32) * (1.0 - a))
            .round()
            .clamp(0.0, 255.0) as u8
    };
    Rgba::rgb(mix(fg.0, bg.0), mix(fg.1, bg.1), mix(fg.2, bg.2))
}

/// Scales color alpha channel by `factor` (`0.0..=1.0`).
#[inline]
pub fn scale_alpha(color: Rgba, factor: f32) -> Rgba {
    let a = ((color.3 as f32) * factor.clamp(0.0, 1.0))
        .round()
        .clamp(0.0, 255.0) as u8;
    color.with_alpha(a)
}

/// Snaps a DIP coordinate to the nearest physical pixel edge (`floor/round` to integer device px).
#[inline]
pub fn snap_px(dip: f32, dpi_scale: f32) -> f32 {
    let s = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale
    } else {
        1.0
    };
    (dip * s).round() / s
}

/// Returns the DIP thickness equal to exactly 1 physical pixel at `dpi_scale`.
#[inline]
pub fn one_physical_px(dpi_scale: f32) -> f32 {
    let s = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale
    } else {
        1.0
    };
    1.0 / s
}

/// Reusable Direct2D / DirectWrite drawing surface passed to all HUD widgets.
///
/// Enforces:
/// - Physical-pixel snapping for 1 px hairlines and hard-edged rectangles (`D2D1_ANTIALIAS_MODE_ALIASED`).
/// - ClearType text without text-shadow or blur.
/// - Reused solid-color brush (zero per-primitive COM brush churn).
pub struct D2DCanvas<'a> {
    pub ctx: &'a ID2D1DeviceContext,
    pub d2d_factory: &'a ID2D1Factory1,
    pub brush: &'a ID2D1SolidColorBrush,
    pub fonts: &'a mut FontRegistry,
    pub theme: &'a ThemeTokens,
    pub dpi_scale: f32,
}

impl<'a> D2DCanvas<'a> {
    #[inline]
    pub fn snap(&self, dip: f32) -> f32 {
        snap_px(dip, self.dpi_scale)
    }

    #[inline]
    pub fn one_px(&self) -> f32 {
        one_physical_px(self.dpi_scale)
    }

    #[inline]
    fn set_brush_color(&self, color: Rgba) {
        let c = rgba_to_d2d(color);
        // SAFETY: `self.brush` is a valid `ID2D1SolidColorBrush`.
        unsafe {
            self.brush.SetColor(&c);
        }
    }

    /// Fills a hard-edged rectangle snapped to physical pixel boundaries (zero anti-alias gray fringe).
    pub fn fill_rect(&self, rect: RectF, color: Rgba) {
        if rect.w <= 0.0 || rect.h <= 0.0 || color.3 == 0 {
            return;
        }
        let left = self.snap(rect.x);
        let top = self.snap(rect.y);
        let right = self.snap(rect.right()).max(left + self.one_px());
        let bottom = self.snap(rect.bottom()).max(top + self.one_px());
        let d2d_rect = D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        };
        self.set_brush_color(color);
        // SAFETY: `ctx` and `brush` are valid inside an active BeginDraw/EndDraw pair.
        unsafe {
            self.ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            self.ctx.FillRectangle(&d2d_rect, self.brush);
        }
    }

    /// Draws an exact 1-physical-pixel horizontal hairline from `x0` to `x1` at `y`.
    pub fn draw_hline(&self, x0: f32, x1: f32, y: f32, color: Rgba) {
        if x1 <= x0 || color.3 == 0 {
            return;
        }
        let left = self.snap(x0);
        let right = self.snap(x1);
        let top = self.snap(y);
        let bottom = top + self.one_px();
        let d2d_rect = D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        };
        self.set_brush_color(color);
        // SAFETY: Valid D2D device context and brush.
        unsafe {
            self.ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            self.ctx.FillRectangle(&d2d_rect, self.brush);
        }
    }

    /// Draws an exact 1-physical-pixel vertical hairline from `y0` to `y1` at `x`.
    pub fn draw_vline(&self, x: f32, y0: f32, y1: f32, color: Rgba) {
        if y1 <= y0 || color.3 == 0 {
            return;
        }
        let left = self.snap(x);
        let right = left + self.one_px();
        let top = self.snap(y0);
        let bottom = self.snap(y1);
        let d2d_rect = D2D_RECT_F {
            left,
            top,
            right,
            bottom,
        };
        self.set_brush_color(color);
        // SAFETY: Valid D2D device context and brush.
        unsafe {
            self.ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            self.ctx.FillRectangle(&d2d_rect, self.brush);
        }
    }

    /// Strokes a 1-physical-pixel hard-edged rectangular border inside `rect`.
    pub fn stroke_rect_1px(&self, rect: RectF, color: Rgba) {
        if rect.w <= 0.0 || rect.h <= 0.0 || color.3 == 0 {
            return;
        }
        let px = self.one_px();
        let x0 = self.snap(rect.x);
        let y0 = self.snap(rect.y);
        let x1 = self.snap(rect.right());
        let y1 = self.snap(rect.bottom());
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        self.draw_hline(x0, x1, y0, color);
        self.draw_hline(x0, x1, (y1 - px).max(y0), color);
        self.draw_vline(x0, y0, y1, color);
        self.draw_vline((x1 - px).max(x0), y0, y1, color);
    }

    /// Draws an anti-aliased line segment (used for diagonal hatch overlays or sparklines).
    pub fn draw_line_aa(&self, x0: f32, y0: f32, x1: f32, y1: f32, stroke_w: f32, color: Rgba) {
        if color.3 == 0 || stroke_w <= 0.0 {
            return;
        }
        self.set_brush_color(color);
        // SAFETY: Valid D2D device context and brush.
        unsafe {
            self.ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.ctx
                .DrawLine(d2d_pt!(x0, y0), d2d_pt!(x1, y1), self.brush, stroke_w, None);
        }
    }

    /// Pushes an axis-aligned clip rectangle onto the Direct2D context.
    pub fn push_clip(&self, rect: RectF) {
        let clip = D2D_RECT_F {
            left: self.snap(rect.x),
            top: self.snap(rect.y),
            right: self.snap(rect.right()),
            bottom: self.snap(rect.bottom()),
        };
        // SAFETY: Caller pairs with `pop_clip()`.
        unsafe {
            self.ctx
                .PushAxisAlignedClip(&clip, D2D1_ANTIALIAS_MODE_ALIASED);
        }
    }

    /// Pops the most recently pushed axis-aligned clip rectangle.
    pub fn pop_clip(&self) {
        // SAFETY: Paired with `push_clip()`.
        unsafe {
            self.ctx.PopAxisAlignedClip();
        }
    }

    /// Draws an open polyline with zero area fill (used by sparklines).
    pub fn draw_polyline(&self, points: &[(f32, f32)], stroke_w: f32, color: Rgba) {
        if points.len() < 2 || color.3 == 0 || stroke_w <= 0.0 {
            return;
        }
        // SAFETY: `d2d_factory` is valid.
        let Ok(geometry) = (unsafe { self.d2d_factory.CreatePathGeometry() }) else {
            return;
        };
        // SAFETY: `geometry` is valid and newly created.
        let Ok(sink) = (unsafe { geometry.Open() }) else {
            return;
        };

        let d2d_pts: Vec<_> = points.iter().map(|&(x, y)| d2d_pt!(x, y)).collect();

        // SAFETY: `sink` is open and `d2d_pts` has at least 2 points.
        unsafe {
            sink.BeginFigure(d2d_pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
            sink.AddLines(&d2d_pts[1..]);
            sink.EndFigure(D2D1_FIGURE_END_OPEN);
            if sink.Close().is_err() {
                return;
            }
        }

        self.set_brush_color(color);
        // SAFETY: `ctx`, `geometry`, and `brush` are valid.
        unsafe {
            self.ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.ctx.DrawGeometry(&geometry, self.brush, stroke_w, None);
        }
    }

    /// Fills the closed polygon between `points` and horizontal `baseline_y` (for Pi-style area charts).
    pub fn fill_area_under_polyline(&self, points: &[(f32, f32)], baseline_y: f32, color: Rgba) {
        if points.len() < 2 || color.3 == 0 {
            return;
        }
        // SAFETY: `d2d_factory` is valid.
        let Ok(geometry) = (unsafe { self.d2d_factory.CreatePathGeometry() }) else {
            return;
        };
        // SAFETY: `geometry` is valid and newly created.
        let Ok(sink) = (unsafe { geometry.Open() }) else {
            return;
        };

        let first_x = points[0].0;
        let last_x = points[points.len() - 1].0;
        let mut d2d_pts: Vec<_> = Vec::with_capacity(points.len() + 2);
        for &(x, y) in points {
            d2d_pts.push(d2d_pt!(x, y));
        }
        d2d_pts.push(d2d_pt!(last_x, baseline_y));
        d2d_pts.push(d2d_pt!(first_x, baseline_y));

        // SAFETY: `sink` is open and `d2d_pts` has at least 4 points.
        unsafe {
            sink.BeginFigure(d2d_pts[0], D2D1_FIGURE_BEGIN_FILLED);
            sink.AddLines(&d2d_pts[1..]);
            sink.EndFigure(D2D1_FIGURE_END_CLOSED);
            if sink.Close().is_err() {
                return;
            }
        }

        self.set_brush_color(color);
        // SAFETY: `ctx`, `geometry`, and `brush` are valid.
        unsafe {
            self.ctx.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            self.ctx.FillGeometry(&geometry, self.brush, None);
        }
    }

    /// Draws text using DirectWrite + ClearType (no text-shadow, no blur).
    pub fn draw_text(&mut self, text: &str, rect: RectF, style: TextStyle, color: Rgba) {
        if text.is_empty() || rect.w <= 0.0 || rect.h <= 0.0 || color.3 == 0 {
            return;
        }
        let Ok(layout) = self.fonts.create_layout(text, style, rect.w, rect.h) else {
            return;
        };
        self.set_brush_color(color);
        let origin = d2d_pt!(self.snap(rect.x), self.snap(rect.y));
        let options = if style.ellipsis {
            D2D1_DRAW_TEXT_OPTIONS_CLIP
        } else {
            D2D1_DRAW_TEXT_OPTIONS_NONE
        };
        // SAFETY: Valid D2D context, layout, and brush.
        unsafe {
            self.ctx
                .DrawTextLayout(origin, &layout, self.brush, options);
        }
    }

    /// Measures `(width, height)` of `text` under `style`.
    pub fn measure_text(
        &mut self,
        text: &str,
        style: TextStyle,
        max_w: f32,
        max_h: f32,
    ) -> (f32, f32) {
        if text.is_empty() {
            return (0.0, 0.0);
        }
        let Ok(layout) = self.fonts.create_layout(text, style, max_w, max_h) else {
            return (0.0, 0.0);
        };
        let mut metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `layout` is valid.
        if unsafe { layout.GetMetrics(&mut metrics) }.is_ok() {
            (metrics.widthIncludingTrailingWhitespace, metrics.height)
        } else {
            (0.0, 0.0)
        }
    }

    /// Draws a large tabular numeric value with an optional smaller unit aligned strictly to the
    /// numeric baseline (`design/mockup.html` L2 main value row).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_value_with_unit(
        &mut self,
        value: &str,
        unit: Option<&str>,
        x: f32,
        y: f32,
        max_w: f32,
        value_size: f32,
        unit_size: f32,
        value_color: Rgba,
        unit_color: Rgba,
    ) {
        let val_style = TextStyle::mono(value_size, TextWeight::SemiBold)
            .with_letter_spacing(-0.02)
            .with_ellipsis(false);
        let Ok(val_layout) =
            self.fonts
                .create_layout(value, val_style, max_w.max(1.0), value_size * 1.4)
        else {
            return;
        };

        let val_origin = d2d_pt!(self.snap(x), self.snap(y));
        self.set_brush_color(value_color);
        // SAFETY: Valid D2D context, layout, and brush.
        unsafe {
            self.ctx.DrawTextLayout(
                val_origin,
                &val_layout,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }

        let Some(unit_str) = unit.filter(|u| !u.is_empty()) else {
            return;
        };

        let mut val_metrics = DWRITE_TEXT_METRICS::default();
        // SAFETY: `val_layout` is valid.
        if unsafe { val_layout.GetMetrics(&mut val_metrics) }.is_err() {
            return;
        }
        let val_baseline = layout_first_baseline(&val_layout).unwrap_or(value_size * 0.80);

        let unit_x = x + val_metrics.width + 2.0;
        let rem_w = (x + max_w - unit_x).max(0.0);
        if rem_w < 4.0 {
            return;
        }

        let unit_style = TextStyle::mono(unit_size, TextWeight::Medium).with_ellipsis(false);
        let Ok(unit_layout) =
            self.fonts
                .create_layout(unit_str, unit_style, rem_w, unit_size * 1.6)
        else {
            return;
        };
        let unit_baseline = layout_first_baseline(&unit_layout).unwrap_or(unit_size * 0.80);
        let unit_y = y + (val_baseline - unit_baseline);

        self.set_brush_color(unit_color);
        // SAFETY: Valid D2D context, layout, and brush.
        unsafe {
            self.ctx.DrawTextLayout(
                d2d_pt!(self.snap(unit_x), self.snap(unit_y)),
                &unit_layout,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
    }

    /// Draws `HH:MM` in tabular monospace with the colon rendered in `colon_color` (accent).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_clock_time(
        &mut self,
        hh: &str,
        mm: &str,
        x: f32,
        y: f32,
        max_w: f32,
        size: f32,
        digit_color: Rgba,
        colon_color: Rgba,
    ) {
        let style = TextStyle::mono(size, TextWeight::SemiBold)
            .with_letter_spacing(-0.02)
            .with_ellipsis(false);

        let Ok(hh_layout) = self
            .fonts
            .create_layout(hh, style, max_w.max(1.0), size * 1.4)
        else {
            return;
        };
        let Ok(colon_layout) = self
            .fonts
            .create_layout(":", style, max_w.max(1.0), size * 1.4)
        else {
            return;
        };
        let Ok(mm_layout) = self
            .fonts
            .create_layout(mm, style, max_w.max(1.0), size * 1.4)
        else {
            return;
        };

        let mut hh_m = DWRITE_TEXT_METRICS::default();
        let mut colon_m = DWRITE_TEXT_METRICS::default();
        // SAFETY: Valid layouts.
        if unsafe { hh_layout.GetMetrics(&mut hh_m) }.is_err()
            || unsafe { colon_layout.GetMetrics(&mut colon_m) }.is_err()
        {
            return;
        }

        let py = self.snap(y);
        let x0 = self.snap(x);
        let x1 = self.snap(x + hh_m.widthIncludingTrailingWhitespace);
        let x2 = self.snap(
            x + hh_m.widthIncludingTrailingWhitespace + colon_m.widthIncludingTrailingWhitespace,
        );

        self.set_brush_color(digit_color);
        // SAFETY: Valid D2D context, layouts, and brush.
        unsafe {
            self.ctx.DrawTextLayout(
                d2d_pt!(x0, py),
                &hh_layout,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
        self.set_brush_color(colon_color);
        // SAFETY: Valid D2D context, layouts, and brush.
        unsafe {
            self.ctx.DrawTextLayout(
                d2d_pt!(x1, py),
                &colon_layout,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
        self.set_brush_color(digit_color);
        // SAFETY: Valid D2D context, layouts, and brush.
        unsafe {
            self.ctx.DrawTextLayout(
                d2d_pt!(x2, py),
                &mm_layout,
                self.brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
    }
}

fn layout_first_baseline(layout: &IDWriteTextLayout) -> Option<f32> {
    let mut line = [DWRITE_LINE_METRICS::default(); 1];
    let mut actual_count = 0u32;
    // SAFETY: `layout` is valid and `line` has capacity 1.
    let res = unsafe { layout.GetLineMetrics(Some(&mut line), &mut actual_count) };
    if (res.is_ok() || actual_count >= 1) && line[0].baseline > 0.0 {
        Some(line[0].baseline)
    } else {
        None
    }
}

fn resolve_sans_family(dwrite: &IDWriteFactory, cjk_fallbacks: &[String]) -> String {
    let mut candidates: Vec<&str> = Vec::with_capacity(cjk_fallbacks.len() + 5);
    candidates.push("HarmonyOS Sans SC");
    for fb in cjk_fallbacks {
        let trimmed = fb.trim();
        if !trimmed.is_empty() && !candidates.iter().any(|c| c.eq_ignore_ascii_case(trimmed)) {
            candidates.push(trimmed);
        }
    }
    for builtin in ["Microsoft YaHei UI", "Noto Sans SC", "Segoe UI"] {
        if !candidates.iter().any(|c| c.eq_ignore_ascii_case(builtin)) {
            candidates.push(builtin);
        }
    }
    resolve_first_installed_family(dwrite, &candidates, "Microsoft YaHei UI")
}

fn resolve_first_installed_family(
    dwrite: &IDWriteFactory,
    candidates: &[&str],
    default_fallback: &str,
) -> String {
    let mut collection: Option<IDWriteFontCollection> = None;
    // SAFETY: `dwrite` is a valid `IDWriteFactory`.
    let ok = unsafe { dwrite.GetSystemFontCollection(&mut collection, false) }.is_ok();
    let Some(collection) = collection.filter(|_| ok) else {
        return default_fallback.to_string();
    };

    for &name in candidates {
        let h = HSTRING::from(name);
        let mut idx = 0u32;
        let mut exists = windows::core::BOOL(0);
        // SAFETY: `collection` and `h` are valid.
        if unsafe { collection.FindFamilyName(PCWSTR(h.as_ptr()), &mut idx, &mut exists) }.is_ok()
            && exists.as_bool()
        {
            return name.to_string();
        }
    }

    default_fallback.to_string()
}

fn find_embedded_mono_font_path() -> Option<PathBuf> {
    let rel = Path::new(EMBEDDED_MONO_FONT_REL_PATH);
    if rel.is_file() {
        return Some(rel.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let candidate = dir.join(rel);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn try_load_embedded_mono_font(
    dwrite: &IDWriteFactory,
) -> (
    Option<IDWriteFontCollection>,
    Option<(IDWriteFactory5, IDWriteInMemoryFontFileLoader)>,
    Option<String>,
) {
    let Some(font_path) = find_embedded_mono_font_path() else {
        return (None, None, None);
    };
    let Ok(bytes) = std::fs::read(&font_path) else {
        return (None, None, None);
    };
    if bytes.is_empty() {
        return (None, None, None);
    }

    let Ok(factory5) = dwrite.cast::<IDWriteFactory5>() else {
        return (None, None, None);
    };
    // SAFETY: `factory5` is valid.
    let Ok(loader) = (unsafe { factory5.CreateInMemoryFontFileLoader() }) else {
        return (None, None, None);
    };
    // SAFETY: Registering valid loader with `factory5`.
    if unsafe { factory5.RegisterFontFileLoader(&loader) }.is_err() {
        return (None, None, None);
    }

    // Passing `None` as `ownerobject` instructs DirectWrite to copy the font data internally.
    // SAFETY: `bytes` pointer and length are valid for the duration of the call.
    let font_file = unsafe {
        loader.CreateInMemoryFontFileReference(
            &factory5,
            bytes.as_ptr() as *const c_void,
            bytes.len() as u32,
            None,
        )
    };
    let Ok(font_file) = font_file else {
        let _ = unsafe { factory5.UnregisterFontFileLoader(&loader) };
        return (None, None, None);
    };

    // SAFETY: `factory5` and `font_file` are valid.
    let built = unsafe {
        factory5.CreateFontSetBuilder().and_then(|builder| {
            builder.AddFontFile(&font_file)?;
            let font_set = builder.CreateFontSet()?;
            factory5.CreateFontCollectionFromFontSet(&font_set)
        })
    };

    let Ok(collection1) = built else {
        let _ = unsafe { factory5.UnregisterFontFileLoader(&loader) };
        return (None, None, None);
    };
    let Ok(collection) = collection1.cast::<IDWriteFontCollection>() else {
        let _ = unsafe { factory5.UnregisterFontFileLoader(&loader) };
        return (None, None, None);
    };

    let family_name =
        read_first_family_name(&collection).unwrap_or_else(|| "JetBrains Mono".into());
    log::info!(
        "Loaded embedded mono font '{}' from {}",
        family_name,
        font_path.display()
    );
    (
        Some(collection),
        Some((factory5, loader)),
        Some(family_name),
    )
}

fn read_first_family_name(collection: &IDWriteFontCollection) -> Option<String> {
    // SAFETY: `collection` is a valid `IDWriteFontCollection`.
    let count = unsafe { collection.GetFontFamilyCount() };
    if count == 0 {
        return None;
    }
    // SAFETY: index 0 is within `count`.
    let family = unsafe { collection.GetFontFamily(0) }.ok()?;
    let names = unsafe { family.GetFamilyNames() }.ok()?;
    let len = unsafe { names.GetStringLength(0) }.ok()? as usize;
    let mut buf = vec![0u16; len + 1];
    unsafe { names.GetString(0, &mut buf) }.ok()?;
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let name = String::from_utf16_lossy(&buf[..end]);
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snap_px_aligns_to_physical_pixels_across_dpis() {
        // 100% DPI (1.0)
        assert_eq!(snap_px(12.4, 1.0), 12.0);
        assert_eq!(snap_px(12.6, 1.0), 13.0);
        assert!((one_physical_px(1.0) - 1.0).abs() < 1e-6);

        // 125% DPI (1.25): physical pixel step = 0.8 DIP
        let s125 = 1.25;
        let snapped = snap_px(10.0, s125);
        assert!(((snapped * s125) - (snapped * s125).round()).abs() < 1e-5);
        assert!((one_physical_px(s125) - 0.8).abs() < 1e-6);

        // 150% DPI (1.5): physical pixel step = 2/3 DIP
        let s150 = 1.5;
        let snapped = snap_px(17.2, s150);
        assert!(((snapped * s150) - (snapped * s150).round()).abs() < 1e-5);
    }

    #[test]
    fn blend_over_dims_for_stale_without_overflow() {
        let bg = Rgba::rgb(0x07, 0x08, 0x0A);
        let fg = Rgba::rgb(0xE8, 0xEC, 0xEF);
        let dimmed = blend_over(fg, bg, 0.40);
        assert_eq!(dimmed.3, 255);
        assert!(dimmed.0 > bg.0 && dimmed.0 < fg.0);
        assert!(dimmed.1 > bg.1 && dimmed.1 < fg.1);
        assert!(dimmed.2 > bg.2 && dimmed.2 < fg.2);
    }
}
