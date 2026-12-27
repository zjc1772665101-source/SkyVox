//! Direct2D + DirectWrite renderer for the SkyVox Memory Studio.
//! Faithfully mirrors both native SkyVox themes:
//! - ASCII: `tokens::reading` obsidian cards, SDF micro-particle borders, `//` section rulers,
//!   `[■ ON]` / `[□ OFF]` toggles, `[ Selected ]` segmented chips, and `chat.rs`-style item badges.
//! - Liquid Glass: translucent dark optical pane with micro-aurora reflections, optional `OceanEngine`
//!   ASCII wave backdrop, Fresnel specular rim, frameless underline segments, and pill toggle switches.

use super::layout::*;
use super::*;
use crate::canvas::Rgb;
use crate::island::ascii::{lerp_rgb, toggle_badge, ParticleRim};
use crate::island::ocean::{OceanDraw, OceanEngine};
use crate::island::tokens::{
    glass, reading, ACCENT_NEBULA, ACCENT_NEBULA_DEEP, ACCENT_NEBULA_SOFT, BLACK, FONT_CJK,
    FONT_LATIN, FONT_MONO, FONT_MONO_FALLBACK, RgbaF, WHITE,
};
use crate::island::RectF;
use crate::settings::{active_skin, glass_ocean_enabled, UiSkin};
use std::cell::RefCell;
use windows::core::{w, BOOL, HSTRING};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_GRADIENT_STOP, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1LinearGradientBrush,
    ID2D1RadialGradientBrush, ID2D1SolidColorBrush, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_EXTEND_MODE_CLAMP,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_GAMMA_2_2, D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES,
    D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_MEDIUM, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_PARAGRAPH_ALIGNMENT_NEAR, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_ALIGNMENT_TRAILING, DWRITE_TRIMMING,
    DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_NO_WRAP,
    DWRITE_WORD_WRAPPING_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::HDC;
use windows_numerics::Vector2;

fn color(rgb: Rgb, alpha: f64) -> D2D1_COLOR_F {
    let c = RgbaF::from_rgb(rgb, alpha.clamp(0.0, 1.0) as f32);
    D2D1_COLOR_F {
        r: c.r,
        g: c.g,
        b: c.b,
        a: c.a,
    }
}

fn rect_f(x: f64, y: f64, w: f64, h: f64) -> D2D_RECT_F {
    D2D_RECT_F {
        left: x as f32,
        top: y as f32,
        right: (x + w) as f32,
        bottom: (y + h) as f32,
    }
}

fn rrect(r: RectF, rad: f64) -> D2D1_ROUNDED_RECT {
    let rad = (rad as f32)
        .min((r.w as f32) * 0.5)
        .min((r.h as f32) * 0.5)
        .max(0.0);
    D2D1_ROUNDED_RECT {
        rect: rect_f(r.x, r.y, r.w, r.h),
        radiusX: rad,
        radiusY: rad,
    }
}

fn has_font(dwrite: &IDWriteFactory, name: &str) -> bool {
    unsafe {
        let mut coll = None;
        if dwrite.GetSystemFontCollection(&mut coll, false).is_err() {
            return false;
        }
        let Some(coll) = coll else { return false };
        let mut idx = 0u32;
        let mut exists = BOOL(0);
        coll.FindFamilyName(&HSTRING::from(name), &mut idx, &mut exists)
            .is_ok()
            && exists.as_bool()
    }
}

fn make_fmt(
    dwrite: &IDWriteFactory,
    family: &str,
    size: f32,
    weight: windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT,
    wrap: bool,
) -> IDWriteTextFormat {
    unsafe {
        let fmt = dwrite
            .CreateTextFormat(
                &HSTRING::from(family),
                None,
                weight,
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                size,
                w!("zh-CN"),
            )
            .expect("CreateTextFormat");
        let _ = fmt.SetWordWrapping(if wrap {
            DWRITE_WORD_WRAPPING_WRAP
        } else {
            DWRITE_WORD_WRAPPING_NO_WRAP
        });
        let _ = fmt.SetParagraphAlignment(if wrap {
            DWRITE_PARAGRAPH_ALIGNMENT_NEAR
        } else {
            DWRITE_PARAGRAPH_ALIGNMENT_CENTER
        });
        if !wrap {
            let trimming = DWRITE_TRIMMING {
                granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                delimiter: 0,
                delimiterCount: 0,
            };
            if let Ok(ellipsis) = dwrite.CreateEllipsisTrimmingSign(&fmt) {
                let _ = fmt.SetTrimming(&trimming, &ellipsis);
            }
        }
        fmt
    }
}

/// Colors matching our native borderless `EDIT` child controls so they blend seamlessly into D2D slots.
pub(super) fn edit_bg_rgb(skin: UiSkin) -> Rgb {
    match skin {
        UiSkin::Ascii => reading::BG_OBSIDIAN,
        UiSkin::LiquidGlass => (12, 18, 28),
    }
}

pub(super) fn edit_fg_rgb(skin: UiSkin) -> Rgb {
    match skin {
        UiSkin::Ascii => reading::TEXT_PRIMARY,
        UiSkin::LiquidGlass => (244, 248, 255),
    }
}

fn kind_color(kind: usize, is_glass: bool) -> Rgb {
    if is_glass {
        match kind {
            0 => glass::ACCENT_CYAN,
            1 => glass::ACCENT_EMERALD,
            2 => glass::ACCENT_AMBER,
            3 => glass::ACCENT_BLUE,
            4 => glass::ACCENT_VIOLET,
            _ => (196, 206, 224),
        }
    } else {
        match kind {
            0 => reading::ACCENT_SHIMMER,
            1 => reading::ACCENT_LISTEN,
            2 => reading::ACCENT_EMBER_GLOW,
            3 => ACCENT_NEBULA_SOFT,
            4 => (175, 198, 178),
            _ => reading::TEXT_SECONDARY,
        }
    }
}

pub(super) struct PaintState<'a> {
    pub skin: UiSkin,
    pub ocean_on: bool,
    pub phase: f64,
    pub hovered: Option<Hit>,
    pub pressed: Option<Hit>,
    pub focused_edit: Option<EditId>,
    pub hidden_values: &'a std::collections::HashMap<EditId, String>,
    pub notice: &'a str,
    pub notice_is_error: bool,
    pub dirty: bool,
    pub active_page: Page,
    pub search_empty: bool,
    pub project_empty: bool,
}

pub(super) struct MemoryD2d {
    _factory: ID2D1Factory,
    rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    glass_bg_grad: ID2D1LinearGradientBrush,
    glass_rim_grad: ID2D1LinearGradientBrush,
    glass_inner_grad: ID2D1LinearGradientBrush,
    glass_bead_grad: ID2D1LinearGradientBrush,
    aurora_blue: ID2D1RadialGradientBrush,
    aurora_emerald: ID2D1RadialGradientBrush,
    fmt_title: IDWriteTextFormat,
    fmt_section: IDWriteTextFormat,
    fmt_body: IDWriteTextFormat,
    fmt_body_bold: IDWriteTextFormat,
    fmt_small: IDWriteTextFormat,
    fmt_small_bold: IDWriteTextFormat,
    fmt_tiny: IDWriteTextFormat,
    fmt_wrap: IDWriteTextFormat,
    fmt_mono: IDWriteTextFormat,
    fmt_mono_bold: IDWriteTextFormat,
    fmt_mono_xs: IDWriteTextFormat,
    fmt_ocean: IDWriteTextFormat,
    rim_shell: RefCell<ParticleRim>,
    rim_cards: [RefCell<ParticleRim>; 2],
    ocean: RefCell<OceanEngine>,
    wide: RefCell<Vec<u16>>,
}

impl MemoryD2d {
    pub fn new() -> Result<Self> {
        unsafe {
            let factory: ID2D1Factory =
                D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)?;
            let props = D2D1_RENDER_TARGET_PROPERTIES {
                r#type: D2D1_RENDER_TARGET_TYPE_DEFAULT,
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: 96.0,
                dpiY: 96.0,
                usage: D2D1_RENDER_TARGET_USAGE_NONE,
                ..Default::default()
            };
            let rt = factory.CreateDCRenderTarget(&props)?;
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = rt.CreateSolidColorBrush(&color(WHITE, 1.0), None)?;

            let gp = D2D1_LINEAR_GRADIENT_BRUSH_PROPERTIES {
                startPoint: Vector2::new(0.0, 0.0),
                endPoint: Vector2::new(0.0, 1.0),
            };
            // Deep optical dark glass pane matching `levels-preview/glass-more-150.png` on dark/ocean backdrop
            let bg_stops = [
                D2D1_GRADIENT_STOP { position: 0.00, color: color((6, 9, 14), 1.0) },
                D2D1_GRADIENT_STOP { position: 0.24, color: color((9, 15, 24), 1.0) },
                D2D1_GRADIENT_STOP { position: 0.62, color: color((12, 22, 34), 1.0) },
                D2D1_GRADIENT_STOP { position: 0.90, color: color((15, 29, 44), 1.0) },
                D2D1_GRADIENT_STOP { position: 1.00, color: color((18, 34, 52), 1.0) },
            ];
            let bg_coll = rt.CreateGradientStopCollection(
                &bg_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )?;
            let glass_bg_grad = rt.CreateLinearGradientBrush(&gp, None, &bg_coll)?;

            let rim_stops = [
                D2D1_GRADIENT_STOP { position: 0.00, color: color(WHITE, 0.56) },
                D2D1_GRADIENT_STOP { position: 0.18, color: color(WHITE, 0.22) },
                D2D1_GRADIENT_STOP { position: 0.50, color: color(WHITE, 0.05) },
                D2D1_GRADIENT_STOP { position: 0.82, color: color(WHITE, 0.18) },
                D2D1_GRADIENT_STOP { position: 1.00, color: color(WHITE, 0.46) },
            ];
            let rim_coll = rt.CreateGradientStopCollection(
                &rim_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )?;
            let glass_rim_grad = rt.CreateLinearGradientBrush(&gp, None, &rim_coll)?;

            let inner_stops = [
                D2D1_GRADIENT_STOP { position: 0.00, color: color(glass::ACCENT_CYAN, 0.24) },
                D2D1_GRADIENT_STOP { position: 0.28, color: color(WHITE, 0.04) },
                D2D1_GRADIENT_STOP { position: 0.55, color: color(WHITE, 0.0) },
                D2D1_GRADIENT_STOP { position: 1.00, color: color(glass::ACCENT_BLUE, 0.18) },
            ];
            let inner_coll = rt.CreateGradientStopCollection(
                &inner_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )?;
            let glass_inner_grad = rt.CreateLinearGradientBrush(&gp, None, &inner_coll)?;

            let bead_stops = [
                D2D1_GRADIENT_STOP { position: 0.00, color: color(WHITE, 0.36) },
                D2D1_GRADIENT_STOP { position: 0.35, color: color(WHITE, 0.05) },
                D2D1_GRADIENT_STOP { position: 1.00, color: color(WHITE, 0.14) },
            ];
            let bead_coll = rt.CreateGradientStopCollection(
                &bead_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )?;
            let glass_bead_grad = rt.CreateLinearGradientBrush(&gp, None, &bead_coll)?;

            let rp = D2D1_RADIAL_GRADIENT_BRUSH_PROPERTIES {
                center: Vector2::new(0.0, 0.0),
                gradientOriginOffset: Vector2::new(0.0, 0.0),
                radiusX: 1.0,
                radiusY: 1.0,
            };
            let blue_stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: color(glass::ACCENT_CYAN, 0.24) },
                D2D1_GRADIENT_STOP { position: 0.55, color: color(glass::ACCENT_BLUE, 0.10) },
                D2D1_GRADIENT_STOP { position: 1.0, color: color(glass::ACCENT_BLUE, 0.0) },
            ];
            let blue_coll = rt.CreateGradientStopCollection(
                &blue_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )?;
            let aurora_blue = rt.CreateRadialGradientBrush(&rp, None, &blue_coll)?;

            let em_stops = [
                D2D1_GRADIENT_STOP { position: 0.0, color: color(glass::ACCENT_EMERALD, 0.16) },
                D2D1_GRADIENT_STOP { position: 0.60, color: color(glass::ACCENT_CYAN, 0.06) },
                D2D1_GRADIENT_STOP { position: 1.0, color: color(glass::ACCENT_EMERALD, 0.0) },
            ];
            let em_coll = rt.CreateGradientStopCollection(
                &em_stops,
                D2D1_GAMMA_2_2,
                D2D1_EXTEND_MODE_CLAMP,
            )?;
            let aurora_emerald = rt.CreateRadialGradientBrush(&rp, None, &em_coll)?;

            let ui_font = if has_font(&dwrite, FONT_CJK) {
                FONT_CJK
            } else if has_font(&dwrite, FONT_LATIN) {
                FONT_LATIN
            } else {
                "Segoe UI"
            };
            let mono_font = if has_font(&dwrite, FONT_MONO) {
                FONT_MONO
            } else {
                FONT_MONO_FALLBACK
            };

            Ok(Self {
                _factory: factory,
                rt,
                brush,
                glass_bg_grad,
                glass_rim_grad,
                glass_inner_grad,
                glass_bead_grad,
                aurora_blue,
                aurora_emerald,
                fmt_title: make_fmt(&dwrite, ui_font, 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false),
                fmt_section: make_fmt(&dwrite, ui_font, 13.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, false),
                fmt_body: make_fmt(&dwrite, ui_font, 13.5, DWRITE_FONT_WEIGHT_NORMAL, false),
                fmt_body_bold: make_fmt(&dwrite, ui_font, 13.5, DWRITE_FONT_WEIGHT_SEMI_BOLD, false),
                fmt_small: make_fmt(&dwrite, ui_font, 12.0, DWRITE_FONT_WEIGHT_NORMAL, false),
                fmt_small_bold: make_fmt(&dwrite, ui_font, 12.0, DWRITE_FONT_WEIGHT_MEDIUM, false),
                fmt_tiny: make_fmt(&dwrite, ui_font, 11.2, DWRITE_FONT_WEIGHT_NORMAL, false),
                fmt_wrap: make_fmt(&dwrite, ui_font, 12.5, DWRITE_FONT_WEIGHT_NORMAL, true),
                fmt_mono: make_fmt(&dwrite, mono_font, 12.0, DWRITE_FONT_WEIGHT_NORMAL, false),
                fmt_mono_bold: make_fmt(&dwrite, mono_font, 12.5, DWRITE_FONT_WEIGHT_BOLD, false),
                fmt_mono_xs: make_fmt(&dwrite, mono_font, 10.5, DWRITE_FONT_WEIGHT_NORMAL, false),
                fmt_ocean: make_fmt(&dwrite, mono_font, 8.8, DWRITE_FONT_WEIGHT_NORMAL, false),
                rim_shell: RefCell::new(ParticleRim::default()),
                rim_cards: [
                    RefCell::new(ParticleRim::default()),
                    RefCell::new(ParticleRim::default()),
                ],
                ocean: RefCell::new(OceanEngine::new(0x51A4_2B90)),
                wide: RefCell::new(Vec::with_capacity(256)),
            })
        }
    }

    pub fn render(&self, dc: HDC, px_w: i32, px_h: i32, scale: f64, layout: &Layout, ps: &PaintState<'_>) {
        let dpi = (scale.max(0.5) * 96.0) as f32;
        let sub = RECT {
            left: 0,
            top: 0,
            right: px_w,
            bottom: px_h,
        };
        unsafe {
            if self.rt.BindDC(dc, &sub).is_err() {
                return;
            }
            self.rt.SetDpi(dpi, dpi);
            self.rt.BeginDraw();
            self.paint_all(layout, ps);
            let _ = self.rt.EndDraw(None, None);
        }
    }

    fn set_color(&self, rgb: Rgb, a: f64) {
        unsafe {
            self.brush.SetColor(&color(rgb, a));
        }
    }

    fn fill_rr(&self, r: RectF, rad: f64, rgb: Rgb, a: f64) {
        if a <= 0.002 || r.w <= 0.5 || r.h <= 0.5 {
            return;
        }
        self.set_color(rgb, a);
        unsafe {
            self.rt.FillRoundedRectangle(&rrect(r, rad), &self.brush);
        }
    }

    fn stroke_rr(&self, r: RectF, rad: f64, rgb: Rgb, a: f64, width: f32) {
        if a <= 0.002 || r.w <= 0.5 || r.h <= 0.5 {
            return;
        }
        self.set_color(rgb, a);
        unsafe {
            self.rt
                .DrawRoundedRectangle(&rrect(r, rad), &self.brush, width, None);
        }
    }

    fn fill_circle(&self, cx: f64, cy: f64, radius: f64, rgb: Rgb, a: f64) {
        if a <= 0.002 || radius <= 0.1 {
            return;
        }
        self.set_color(rgb, a);
        unsafe {
            self.rt.FillEllipse(
                &windows::Win32::Graphics::Direct2D::D2D1_ELLIPSE {
                    point: Vector2::new(cx as f32, cy as f32),
                    radiusX: radius as f32,
                    radiusY: radius as f32,
                },
                &self.brush,
            );
        }
    }

    fn draw_line(&self, from: (f64, f64), to: (f64, f64), rgb: Rgb, a: f64, width: f32) {
        self.set_color(rgb, a);
        unsafe {
            self.rt.DrawLine(
                Vector2::new(from.0 as f32, from.1 as f32),
                Vector2::new(to.0 as f32, to.1 as f32),
                &self.brush,
                width,
                None,
            );
        }
    }

    fn draw_text(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        r: RectF,
        rgb: Rgb,
        a: f64,
        align: DWRITE_TEXT_ALIGNMENT,
    ) {
        if text.is_empty() || a <= 0.004 || r.w <= 1.0 || r.h <= 1.0 {
            return;
        }
        let mut wide = self.wide.borrow_mut();
        wide.clear();
        wide.extend(text.encode_utf16());
        self.set_color(rgb, a);
        unsafe {
            let _ = fmt.SetTextAlignment(align);
            self.rt.DrawText(
                &wide,
                fmt,
                &rect_f(r.x, r.y, r.w, r.h),
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    fn paint_ascii_card(&self, r: RectF, rad: f64, seed: u32) {
        self.fill_rr(r, rad, reading::BG_OBSIDIAN_CARD, 0.96);
        let inset = rad.max(14.0);
        let span = (r.w - inset * 2.0).max(0.0);
        let dot_cols = (span / 10.0).floor().max(0.0) as usize;
        for c in 0..dot_cols.min(54) {
            if c % 2 == 0 {
                self.fill_circle(
                    r.x + inset + c as f64 * 10.0,
                    r.y + 4.5,
                    0.65,
                    ACCENT_NEBULA,
                    0.11,
                );
            }
        }
        let mut rim = self.rim_cards[usize::from(seed == 202)].borrow_mut();
        let pts = rim.points(r.w, r.h, rad, seed, false);
        for (idx, pt) in pts.iter().enumerate() {
            if idx % 2 != 0 && pt.tone < 0.55 {
                continue;
            }
            let rgb = lerp_rgb(ACCENT_NEBULA_DEEP, reading::RULE, pt.tone.clamp(0.2, 1.0));
            self.fill_circle(r.x + pt.x, r.y + pt.y, pt.radius * 0.78, rgb, pt.alpha * 0.36);
        }
        // Subtle rounded corner marks mirroring Hub cards
        for (right, bottom, mark) in [
            (false, false, "╭"),
            (true, false, "╮"),
            (false, true, "╰"),
            (true, true, "╯"),
        ] {
            self.draw_text(
                mark,
                &self.fmt_mono_xs,
                RectF {
                    x: if right { r.x + r.w - 13.0 } else { r.x + 3.0 },
                    y: if bottom { r.y + r.h - 13.5 } else { r.y + 2.0 },
                    w: 10.0,
                    h: 12.0,
                },
                reading::RULE,
                0.55,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
    }

    fn paint_ascii_chip(&self, r: RectF, rad: f64, fill: Rgb, fill_a: f64, rim: Rgb, rim_a: f64) {
        let r_eff = rad.min(r.w * 0.5).min(r.h * 0.5).max(0.0);
        self.fill_rr(r, r_eff, fill, fill_a);
        if rim_a > 0.02 {
            let inset = (r_eff * 0.85).max(4.0).min(r.w * 0.45);
            let span = (r.w - inset * 2.0).max(0.0);
            if span >= 4.0 {
                let nx = (span / 7.5).floor().max(1.0) as usize;
                for i in 0..=nx {
                    let px = r.x + inset + i as f64 * (span / nx as f64);
                    let boost = if i == 0 || i == nx { 1.15 } else { 0.62 };
                    self.fill_circle(px, r.y + 0.8, 0.68, rim, rim_a * boost);
                    self.fill_circle(px, r.y + r.h - 0.8, 0.68, rim, rim_a * boost);
                }
            }
            if r_eff >= 4.0 {
                let arc = r_eff * (1.0 - std::f64::consts::FRAC_1_SQRT_2) + 0.6;
                for (cx, cy) in [
                    (r.x + arc, r.y + arc),
                    (r.x + r.w - arc, r.y + arc),
                    (r.x + arc, r.y + r.h - arc),
                    (r.x + r.w - arc, r.y + r.h - arc),
                ] {
                    self.fill_circle(cx, cy, 0.75, rim, rim_a * 1.05);
                }
            }
        }
    }

    fn paint_liquid_pill(&self, r: RectF, tint: Rgb, alpha: f64) {
        if alpha <= 0.002 || r.w <= 1.0 || r.h <= 1.0 {
            return;
        }
        let rad = r.h * 0.5;
        self.fill_rr(r, rad, tint, alpha);
        unsafe {
            self.glass_bead_grad
                .SetStartPoint(Vector2::new(r.x as f32, r.y as f32));
            self.glass_bead_grad
                .SetEndPoint(Vector2::new(r.x as f32, (r.y + r.h) as f32));
            self.glass_bead_grad.SetOpacity(0.42);
            self.rt
                .FillRoundedRectangle(&rrect(r, rad), &self.glass_bead_grad);
        }
    }

    fn paint_glass_toggle(&self, r: RectF, on: bool, warn: bool) {
        let track_h = 20.0_f64.min(r.h);
        let track_w = 36.0_f64.min(r.w);
        let tr = RectF {
            x: r.x + r.w - track_w,
            y: r.y + (r.h - track_h) * 0.5,
            w: track_w,
            h: track_h,
        };
        if on {
            let tint = if warn { glass::ACCENT_AMBER } else { glass::ACCENT_EMERALD };
            self.paint_liquid_pill(tr, tint, 0.54);
        } else {
            self.fill_rr(tr, track_h * 0.5, WHITE, 0.16);
        }
        let knob_d = track_h - 4.0;
        let knob_x = if on { tr.x + tr.w - knob_d - 2.0 } else { tr.x + 2.0 };
        let knob_cy = tr.y + tr.h * 0.5;
        let knob_cx = knob_x + knob_d * 0.5;
        self.fill_circle(knob_cx, knob_cy + 0.6, knob_d * 0.5, BLACK, 0.28);
        self.fill_circle(knob_cx, knob_cy, knob_d * 0.5, WHITE, 0.98);
    }

    fn paint_ascii_toggle(&self, r: RectF, on: bool, warn: bool) {
        let bw = 62.0;
        let bh = 22.0;
        let br = RectF {
            x: r.x + r.w - bw,
            y: r.y + (r.h - bh) * 0.5,
            w: bw,
            h: bh,
        };
        let accent = if warn {
            reading::ACCENT_EMBER_GLOW
        } else {
            reading::ACCENT_LISTEN
        };
        self.paint_ascii_chip(
            br,
            10.0,
            if on { accent } else { reading::BG_OBSIDIAN },
            if on { 0.13 } else { 0.88 },
            if on { accent } else { reading::TEXT_MUTED },
            if on { 0.58 } else { 0.40 },
        );
        self.draw_text(
            toggle_badge(on),
            &self.fmt_mono,
            br,
            if on { accent } else { reading::TEXT_SECONDARY },
            0.96,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
    }

    fn paint_input_well(&self, slot: RectF, is_glass: bool, focused: bool) {
        if is_glass {
            self.fill_rr(slot, 9.0, edit_bg_rgb(UiSkin::LiquidGlass), 0.92);
            self.stroke_rr(
                slot,
                9.0,
                if focused { glass::ACCENT_CYAN } else { WHITE },
                if focused { 0.58 } else { 0.16 },
                if focused { 1.3 } else { 0.9 },
            );
        } else {
            self.paint_ascii_chip(
                slot,
                9.0,
                reading::BG_OBSIDIAN,
                0.98,
                if focused {
                    reading::ACCENT_SHIMMER
                } else {
                    ACCENT_NEBULA_DEEP
                },
                if focused { 0.72 } else { 0.42 },
            );
        }
    }

    fn paint_chip_btn(&self, btn: &ChipBtn, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        let hot = !btn.disabled && ps.hovered == Some(btn.hit);
        let pressed = !btn.disabled && ps.pressed == Some(btn.hit);
        let r = btn.rect;

        if is_glass {
            if btn.primary {
                if btn.disabled {
                    self.fill_rr(r, (r.h * 0.5).min(12.0), WHITE, 0.08);
                    self.draw_text(
                        &btn.label,
                        &self.fmt_small,
                        r,
                        glass::INK_PRIMARY,
                        0.40,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );
                } else {
                    let fill_a = if pressed {
                        0.78
                    } else if hot {
                        0.96
                    } else {
                        0.90
                    };
                    self.paint_liquid_pill(r, WHITE, fill_a);
                    self.draw_text(
                        &btn.label,
                        &self.fmt_body_bold,
                        r,
                        glass::INK_ON_PRIMARY_BTN,
                        0.96,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );
                }
            } else {
                let (tint, a) = if btn.danger {
                    (glass::ACCENT_CORAL, if hot { 0.28 } else { 0.14 })
                } else if btn.active {
                    (glass::ACCENT_CYAN, if hot { 0.30 } else { 0.20 })
                } else if pressed {
                    (WHITE, 0.20)
                } else if hot {
                    (WHITE, 0.14)
                } else {
                    (WHITE, 0.08)
                };
                self.fill_rr(r, (r.h * 0.5).min(12.0), tint, if btn.disabled { 0.04 } else { a });
                if btn.active && !btn.disabled {
                    self.stroke_rr(r, (r.h * 0.5).min(12.0), glass::ACCENT_CYAN, 0.36, 0.9);
                }
                let text_rgb = if btn.danger && !btn.disabled {
                    glass::ACCENT_CORAL
                } else if btn.active && !btn.disabled {
                    WHITE
                } else {
                    glass::INK_PRIMARY
                };
                self.draw_text(
                    &btn.label,
                    if btn.active { &self.fmt_small_bold } else { &self.fmt_small },
                    r,
                    text_rgb,
                    if btn.disabled { 0.34 } else { 0.94 },
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
            }
        } else {
            let accent = if btn.danger {
                reading::ACCENT_DANGER
            } else if btn.primary || btn.active {
                reading::ACCENT_LISTEN
            } else {
                ACCENT_NEBULA_SOFT
            };
            let (fill, fill_a, rim_a) = if btn.disabled {
                (reading::BG_OBSIDIAN, 0.65, 0.16)
            } else if btn.primary {
                let bg = lerp_rgb(
                    reading::BG_OBSIDIAN_CARD,
                    reading::ACCENT_LISTEN,
                    if pressed { 0.28 } else if hot { 0.22 } else if btn.active { 0.18 } else { 0.12 },
                );
                (bg, 0.98, if hot || btn.active { 0.72 } else { 0.52 })
            } else if btn.active {
                let bg = lerp_rgb(reading::BG_OBSIDIAN_CARD, accent, if hot { 0.20 } else { 0.14 });
                (bg, 0.96, 0.58)
            } else if pressed {
                (reading::BG_OBSIDIAN_RAISED, 0.98, 0.56)
            } else if hot {
                (reading::BG_OBSIDIAN_RAISED, 0.95, 0.48)
            } else {
                (reading::BG_OBSIDIAN_CARD, 0.90, 0.38)
            };
            self.paint_ascii_chip(r, 10.0, fill, fill_a, accent, rim_a);
            let txt = if !btn.disabled && (btn.primary || btn.active) {
                format!("[ {} ]", btn.label)
            } else {
                btn.label.clone()
            };
            let text_rgb = if btn.disabled {
                reading::TEXT_MUTED
            } else if btn.danger {
                reading::ACCENT_DANGER
            } else if btn.primary || btn.active {
                accent
            } else {
                reading::TEXT_PRIMARY
            };
            self.draw_text(
                &txt,
                if btn.primary || btn.active { &self.fmt_small_bold } else { &self.fmt_small },
                r,
                text_rgb,
                if btn.disabled { 0.48 } else { 0.96 },
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
    }

    fn paint_shell(&self, layout: &Layout, ps: &PaintState<'_>) {
        let bounds = RectF {
            x: 0.0,
            y: 0.0,
            w: layout.width,
            h: layout.height,
        };
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        unsafe {
            if is_glass {
                self.rt.Clear(Some(&color((6, 9, 14), 1.0)));
                self.glass_bg_grad.SetStartPoint(Vector2::new(0.0, 0.0));
                self.glass_bg_grad
                    .SetEndPoint(Vector2::new(0.0, layout.height as f32));
                self.rt
                    .FillRectangle(&rect_f(0.0, 0.0, layout.width, layout.height), &self.glass_bg_grad);

                // Dual subtle micro-aurora reflections (same optical recipe as `d2d_glass.rs`)
                self.aurora_blue.SetCenter(Vector2::new(
                    (layout.width * 0.08) as f32,
                    (layout.height * 0.58) as f32,
                ));
                self.aurora_blue.SetRadiusX((layout.width * 0.58) as f32);
                self.aurora_blue.SetRadiusY((layout.height * 0.50) as f32);
                self.rt.FillRectangle(
                    &rect_f(0.0, 0.0, layout.width, layout.height),
                    &self.aurora_blue,
                );

                self.aurora_emerald.SetCenter(Vector2::new(
                    (layout.width * 0.92) as f32,
                    (layout.height * 0.88) as f32,
                ));
                self.aurora_emerald.SetRadiusX((layout.width * 0.52) as f32);
                self.aurora_emerald.SetRadiusY((layout.height * 0.46) as f32);
                self.rt.FillRectangle(
                    &rect_f(0.0, 0.0, layout.width, layout.height),
                    &self.aurora_emerald,
                );

                // Optional ASCII ocean backdrop matching Liquid Glass Hub/Chat
                if ps.ocean_on {
                    let mut ocean = self.ocean.borrow_mut();
                    if ocean.prepare(layout.width, layout.height, ps.phase, false) {
                        let mut gbuf = [0u16; 2];
                        ocean.visit(bounds, 12.0, 0.88, |item| match item {
                            OceanDraw::Rect { rect: r, rgb, alpha } => {
                                self.set_color(rgb, alpha * 0.72);
                                self.rt.FillRectangle(&rect_f(r.x, r.y, r.w, r.h), &self.brush);
                            }
                            OceanDraw::Glyph { ch, rect: r, rgb, alpha } => {
                                let slice = ch.encode_utf16(&mut gbuf);
                                self.set_color(rgb, alpha * 0.78);
                                self.rt.DrawText(
                                    slice,
                                    &self.fmt_ocean,
                                    &rect_f(r.x - 1.5, r.y - 1.5, r.w + 3.0, r.h + 3.0),
                                    &self.brush,
                                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                                    DWRITE_MEASURING_MODE_NATURAL,
                                );
                            }
                        });
                    }
                }

                // Diagonal Fresnel glass rim + inner chromatic refraction line
                self.glass_rim_grad.SetStartPoint(Vector2::new(0.0, 0.0));
                self.glass_rim_grad
                    .SetEndPoint(Vector2::new(layout.width as f32, layout.height as f32));
                self.rt.DrawRoundedRectangle(
                    &rrect(
                        RectF {
                            x: 0.6,
                            y: 0.6,
                            w: layout.width - 1.2,
                            h: layout.height - 1.2,
                        },
                        8.0,
                    ),
                    &self.glass_rim_grad,
                    1.0,
                    None,
                );
                self.glass_inner_grad.SetStartPoint(Vector2::new(0.0, 0.0));
                self.glass_inner_grad
                    .SetEndPoint(Vector2::new(layout.width as f32, layout.height as f32));
                self.rt.DrawRoundedRectangle(
                    &rrect(
                        RectF {
                            x: 2.0,
                            y: 2.0,
                            w: layout.width - 4.0,
                            h: layout.height - 4.0,
                        },
                        7.0,
                    ),
                    &self.glass_inner_grad,
                    1.2,
                    None,
                );
            } else {
                self.rt.Clear(Some(&color(reading::BG_OBSIDIAN, 1.0)));
                // Subtle perimeter micro-particles matching ASCII Control Center
                let mut rim = self.rim_shell.borrow_mut();
                let pts = rim.points(layout.width - 2.0, layout.height - 2.0, 10.0, 507, false);
                for (i, pt) in pts.iter().enumerate() {
                    if i % 2 != 0 && pt.tone < 0.60 {
                        continue;
                    }
                    let rgb = lerp_rgb(ACCENT_NEBULA_DEEP, reading::RULE, pt.tone);
                    self.fill_circle(1.0 + pt.x, 1.0 + pt.y, pt.radius * 0.72, rgb, pt.alpha * 0.42);
                }
                for y in [1.0, layout.height - 13.0] {
                    self.draw_text(
                        "+────·────+",
                        &self.fmt_mono_xs,
                        RectF {
                            x: 0.0,
                            y,
                            w: layout.width,
                            h: 12.0,
                        },
                        reading::RULE,
                        0.68,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );
                }
            }
        }
    }

    fn paint_header_and_tabs(&self, layout: &Layout, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        let close_hot = ps.hovered == Some(Hit::Close);

        if is_glass {
            // Luminous orb + clean brand heading (no `[ ]` or `//`)
            self.fill_circle(28.0, 23.0, 6.2, glass::ACCENT_CYAN, 0.20);
            self.fill_circle(28.0, 23.0, 3.0, glass::ACCENT_EMERALD, 0.96);
            self.fill_circle(27.2, 22.2, 1.0, WHITE, 0.88);
            self.draw_text(
                "SkyVox · 记忆与个性化",
                &self.fmt_title,
                RectF { x: 42.0, y: 8.0, w: 320.0, h: 30.0 },
                glass::INK_PRIMARY,
                glass::INK_PRIMARY_ALPHA,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            // Minimalist × close icon
            let c = layout.close_btn;
            if close_hot {
                self.paint_liquid_pill(c, glass::ACCENT_CORAL, 0.28);
            }
            let (cx, cy) = (c.x + c.w * 0.5, c.y + c.h * 0.5);
            for d in [-4.5, 4.5] {
                self.draw_line((cx - 4.5, cy - d), (cx + 4.5, cy + d), WHITE, 0.86, 1.55);
            }

            // Frameless 5-tab bar with 2px luminous white underline (matching `glass-more-150.png`)
            let bar_y = layout.tabs[0].1.y + layout.tabs[0].1.h;
            self.draw_line((20.0, bar_y), (layout.width - 20.0, bar_y), WHITE, 0.08, 1.0);
            for (page, r) in layout.tabs {
                let active = page == ps.active_page;
                let hot = ps.hovered == Some(Hit::Tab(page));
                if hot && !active {
                    self.fill_rr(
                        RectF { x: r.x + 6.0, y: r.y + 3.0, w: r.w - 12.0, h: r.h - 6.0 },
                        (r.h - 6.0) * 0.5,
                        WHITE,
                        0.08,
                    );
                }
                self.draw_text(
                    page.label(),
                    if active { &self.fmt_body_bold } else { &self.fmt_body },
                    r,
                    glass::INK_PRIMARY,
                    if active { 0.98 } else if hot { 0.88 } else { 0.62 },
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
                if active {
                    let uw = (r.w * 0.34).clamp(24.0, 44.0);
                    self.fill_rr(
                        RectF {
                            x: r.x + (r.w - uw) * 0.5,
                            y: r.y + r.h - 2.0,
                            w: uw,
                            h: 2.0,
                        },
                        1.0,
                        WHITE,
                        0.92,
                    );
                }
            }
        } else {
            // ASCII header matching `hub-150.png` & `more-150.png`
            self.fill_circle(26.0, 23.0, 3.2, reading::ACCENT_LISTEN, 0.92);
            self.draw_text(
                "[ SKYVOX ]",
                &self.fmt_mono_bold,
                RectF { x: 36.0, y: 9.0, w: 92.0, h: 28.0 },
                reading::TEXT_PRIMARY,
                0.96,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.draw_text(
                "// 记忆与个性化",
                &self.fmt_title,
                RectF { x: 126.0, y: 9.0, w: 220.0, h: 28.0 },
                reading::ACCENT_SHIMMER,
                0.96,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            // Close `[×]` chip
            let c = layout.close_btn;
            self.paint_ascii_chip(
                c,
                9.0,
                if close_hot { reading::ACCENT_DANGER } else { reading::BG_OBSIDIAN_CARD },
                if close_hot { 0.24 } else { 0.88 },
                if close_hot { reading::ACCENT_DANGER } else { reading::TEXT_MUTED },
                0.45,
            );
            self.draw_text(
                "[×]",
                &self.fmt_mono,
                c,
                if close_hot { reading::TEXT_PRIMARY } else { reading::TEXT_SECONDARY },
                0.95,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );

            // Recessed 5-tab capsule track matching ASCII segmented controls
            let track = RectF {
                x: layout.tabs[0].1.x,
                y: layout.tabs[0].1.y,
                w: layout.width - 40.0,
                h: layout.tabs[0].1.h,
            };
            self.fill_rr(track, 11.0, reading::BG_OBSIDIAN_CARD, 0.90);
            for (page, r) in layout.tabs {
                let active = page == ps.active_page;
                let hot = ps.hovered == Some(Hit::Tab(page));
                let inner = RectF {
                    x: r.x + 3.0,
                    y: r.y + 3.0,
                    w: r.w - 6.0,
                    h: r.h - 6.0,
                };
                if active {
                    self.paint_ascii_chip(
                        inner,
                        9.0,
                        lerp_rgb(reading::BG_OBSIDIAN_CARD, reading::ACCENT_LISTEN, 0.14),
                        0.96,
                        reading::ACCENT_LISTEN,
                        0.56,
                    );
                } else if hot {
                    self.fill_rr(inner, 9.0, reading::BG_OBSIDIAN_RAISED, 0.82);
                }
                let lbl = if active {
                    format!("[ {} ]", page.label())
                } else {
                    page.label().to_string()
                };
                self.draw_text(
                    &lbl,
                    if active { &self.fmt_small_bold } else { &self.fmt_small },
                    inner,
                    if active {
                        reading::ACCENT_LISTEN
                    } else if hot {
                        reading::TEXT_PRIMARY
                    } else {
                        reading::TEXT_SECONDARY
                    },
                    0.96,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
            }
        }
    }

    fn paint_section(&self, sec: &SectionLabel, is_glass: bool) {
        if is_glass {
            self.draw_text(
                &sec.title,
                &self.fmt_section,
                RectF { x: sec.rect.x, y: sec.rect.y, w: 180.0, h: sec.rect.h },
                glass::INK_PRIMARY,
                0.86,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            if !sec.subtitle.is_empty() {
                self.draw_text(
                    &sec.subtitle,
                    &self.fmt_tiny,
                    RectF {
                        x: sec.rect.x + 150.0,
                        y: sec.rect.y,
                        w: (sec.rect.w - 150.0).max(20.0),
                        h: sec.rect.h,
                    },
                    glass::INK_PRIMARY,
                    0.50,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                );
            }
        } else {
            let heading = format!("// {}", sec.title);
            self.draw_text(
                &heading,
                &self.fmt_section,
                RectF { x: sec.rect.x, y: sec.rect.y, w: 170.0, h: sec.rect.h },
                reading::ACCENT_SHIMMER,
                0.96,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            // Classic ASCII slate ruler (`· ───┬───┬─── +`) or concise subtitle
            if !sec.subtitle.is_empty() {
                self.draw_text(
                    &sec.subtitle,
                    &self.fmt_tiny,
                    RectF {
                        x: sec.rect.x + 155.0,
                        y: sec.rect.y,
                        w: (sec.rect.w - 155.0).max(20.0),
                        h: sec.rect.h,
                    },
                    reading::TEXT_MUTED,
                    0.90,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                );
            }
        }
    }

    fn paint_status_banner(&self, b: &StatusBanner, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        if is_glass {
            self.fill_rr(b.rect, 14.0, WHITE, 0.055);
            self.stroke_rr(b.rect, 14.0, WHITE, 0.10, 0.9);
        } else {
            self.paint_ascii_card(b.rect, 16.0, 101);
        }

        let dot_rgb = match (b.tone, is_glass) {
            (StatusTone::Active, true) => glass::ACCENT_EMERALD,
            (StatusTone::Active, false) => reading::ACCENT_LISTEN,
            (StatusTone::Info, true) => glass::ACCENT_CYAN,
            (StatusTone::Info, false) => reading::ACCENT_SHIMMER,
            (StatusTone::Warning, true) => glass::ACCENT_AMBER,
            (StatusTone::Warning, false) => reading::ACCENT_EMBER_GLOW,
            (StatusTone::Muted, _) => reading::TEXT_MUTED,
        };
        let x = b.rect.x + 16.0;
        let y = b.rect.y + 14.0;
        if is_glass {
            self.fill_circle(x + 5.0, y + 11.0, 5.8, dot_rgb, 0.22);
            self.fill_circle(x + 5.0, y + 11.0, 3.0, dot_rgb, 0.98);
        } else {
            self.fill_circle(x + 5.0, y + 11.0, 3.4, dot_rgb, 0.96);
        }

        let pending_txt = if b.pending_count > 0 {
            format!(" · 待确认 {} 条", b.pending_count)
        } else {
            String::new()
        };
        let line1 = format!(
            "{}  ·  已收录 {} 条{}  ·  待总结 {} 轮",
            b.headline, b.confirmed_count, pending_txt, b.queue_count
        );
        self.draw_text(
            &line1,
            &self.fmt_body_bold,
            RectF {
                x: x + 16.0,
                y,
                w: (b.summarize_btn.rect.x - (x + 24.0)).max(120.0),
                h: 22.0,
            },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
            0.96,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let line2 = format!("数据边界：{}   /   总结模型：{}", b.scope, b.model);
        self.draw_text(
            &line2,
            &self.fmt_small,
            RectF { x, y: y + 26.0, w: b.rect.w - 32.0, h: 18.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_SECONDARY },
            if is_glass { 0.72 } else { 0.94 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let line3 = format!("已保存的总结时机：{}", b.timing);
        self.draw_text(
            &line3,
            &self.fmt_tiny,
            RectF { x, y: y + 46.0, w: b.rect.w - 32.0, h: 18.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.56 } else { 0.92 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        self.paint_chip_btn(&b.summarize_btn, ps);
        self.paint_chip_btn(&b.compact_btn, ps);
    }

    fn paint_toggle_row(&self, t: &ToggleRow, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        let hot = ps.hovered == Some(t.hit);
        if hot {
            if is_glass {
                self.fill_rr(t.rect, 10.0, WHITE, 0.08);
            } else {
                self.fill_rr(t.rect, 10.0, reading::BG_OBSIDIAN_RAISED, 0.78);
            }
        } else if t.compact && !is_glass {
            self.fill_rr(t.rect, 10.0, reading::BG_OBSIDIAN, 0.50);
        }
        let pad_l = if t.compact { 10.0 } else { 6.0 };
        let toggle_w = if is_glass { 44.0 } else { 70.0 };
        let text_w = (t.rect.w - pad_l - toggle_w - 8.0).max(60.0);
        self.draw_text(
            &t.title,
            &self.fmt_body,
            RectF {
                x: t.rect.x + pad_l,
                y: t.rect.y + 4.0,
                w: text_w,
                h: 20.0,
            },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
            0.96,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &t.desc,
            &self.fmt_tiny,
            RectF {
                x: t.rect.x + pad_l,
                y: t.rect.y + 24.0,
                w: text_w,
                h: 16.0,
            },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.56 } else { 0.92 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let tr = RectF {
            x: t.rect.x + t.rect.w - toggle_w - if t.compact { 8.0 } else { 4.0 },
            y: t.rect.y,
            w: toggle_w,
            h: t.rect.h,
        };
        if is_glass {
            self.paint_glass_toggle(tr, t.on, t.warn);
        } else {
            self.paint_ascii_toggle(tr, t.on, t.warn);
        }
    }

    fn paint_seg_group(&self, g: &SegGroup, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        self.draw_text(
            &g.title,
            &self.fmt_body,
            RectF { x: g.rect.x + 4.0, y: g.rect.y, w: g.rect.w - 8.0, h: 18.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
            0.96,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &g.desc,
            &self.fmt_tiny,
            RectF { x: g.rect.x + 4.0, y: g.rect.y + 18.0, w: g.rect.w - 8.0, h: 16.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.54 } else { 0.90 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        if let (Some(first), Some(last)) = (g.items.first(), g.items.last()) {
            let track = RectF {
                x: first.0.x,
                y: first.0.y,
                w: (last.0.x + last.0.w) - first.0.x,
                h: first.0.h,
            };
            if is_glass {
                self.draw_line(
                    (track.x, track.y + track.h),
                    (track.x + track.w, track.y + track.h),
                    WHITE,
                    0.08,
                    1.0,
                );
            } else {
                self.fill_rr(track, 10.0, reading::BG_OBSIDIAN, 0.92);
            }
        }
        for (r, hit, label, active) in &g.items {
            let hot = ps.hovered == Some(*hit);
            if is_glass {
                if *active {
                    let uw = (r.w * 0.34).clamp(18.0, 32.0);
                    self.fill_rr(
                        RectF {
                            x: r.x + (r.w - uw) * 0.5,
                            y: r.y + r.h - 2.0,
                            w: uw,
                            h: 2.0,
                        },
                        1.0,
                        WHITE,
                        0.92,
                    );
                } else if hot {
                    self.fill_rr(*r, r.h * 0.5, WHITE, 0.08);
                }
                self.draw_text(
                    label,
                    if *active { &self.fmt_small_bold } else { &self.fmt_small },
                    *r,
                    glass::INK_PRIMARY,
                    if *active { 0.98 } else if hot { 0.88 } else { 0.62 },
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
            } else {
                let inner = RectF {
                    x: r.x + 2.0,
                    y: r.y + 2.0,
                    w: r.w - 4.0,
                    h: r.h - 4.0,
                };
                if *active {
                    self.paint_ascii_chip(
                        inner,
                        8.0,
                        lerp_rgb(reading::BG_OBSIDIAN_CARD, reading::ACCENT_SHIMMER, 0.16),
                        0.98,
                        reading::ACCENT_SHIMMER,
                        0.55,
                    );
                } else if hot {
                    self.fill_rr(inner, 8.0, reading::BG_OBSIDIAN_RAISED, 0.85);
                }
                let text = if *active && g.items.len() <= 5 {
                    format!("[ {label} ]")
                } else {
                    label.clone()
                };
                self.draw_text(
                    &text,
                    if *active { &self.fmt_small_bold } else { &self.fmt_small },
                    inner,
                    if *active {
                        reading::TEXT_PRIMARY
                    } else if hot {
                        reading::TEXT_PRIMARY
                    } else {
                        reading::TEXT_SECONDARY
                    },
                    0.96,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
            }
        }
    }

    fn paint_number_row(&self, n: &NumberRow, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        let toggle_hot = n.toggle_hit.is_some_and(|h| ps.hovered == Some(h));
        if toggle_hot {
            self.fill_rr(
                n.rect,
                10.0,
                if is_glass { WHITE } else { reading::BG_OBSIDIAN_RAISED },
                if is_glass { 0.07 } else { 0.72 },
            );
        }

        let mut left_x = n.rect.x + 6.0;
        if n.toggle_hit.is_some() {
            // Left inline status check/dot
            let box_r = RectF {
                x: left_x,
                y: n.rect.y + 12.0,
                w: 18.0,
                h: 18.0,
            };
            let accent = if is_glass {
                glass::ACCENT_EMERALD
            } else {
                reading::ACCENT_LISTEN
            };
            if n.enabled {
                self.fill_rr(box_r, 5.0, accent, if is_glass { 0.28 } else { 0.18 });
                self.stroke_rr(box_r, 5.0, accent, 0.72, 1.1);
                self.draw_text("✓", &self.fmt_mono, box_r, accent, 0.98, DWRITE_TEXT_ALIGNMENT_CENTER);
            } else {
                self.stroke_rr(
                    box_r,
                    5.0,
                    if is_glass { WHITE } else { reading::TEXT_MUTED },
                    if is_glass { 0.34 } else { 0.55 },
                    1.0,
                );
            }
            left_x += 26.0;
        }

        let right_edge = if n.show_input {
            n.minus.x - 10.0
        } else {
            n.rect.x + n.rect.w - 80.0
        };
        let text_w = (right_edge - left_x).max(80.0);
        let dim = if n.enabled { 1.0 } else { 0.65 };
        self.draw_text(
            &n.title,
            &self.fmt_body,
            RectF { x: left_x, y: n.rect.y + 4.0, w: text_w, h: 20.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
            0.96 * dim,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &n.desc,
            &self.fmt_tiny,
            RectF { x: left_x, y: n.rect.y + 24.0, w: text_w, h: 16.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.54 * dim } else { 0.90 * dim },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        if !n.show_input {
            self.draw_text(
                if is_glass { "未开启" } else { "[□ OFF]" },
                if is_glass { &self.fmt_small } else { &self.fmt_mono },
                RectF {
                    x: n.rect.x + n.rect.w - 72.0,
                    y: n.rect.y,
                    w: 66.0,
                    h: n.rect.h,
                },
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
                if is_glass { 0.45 } else { 0.80 },
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            );
            return;
        }

        // Stepper minus / input slot / stepper plus / unit
        for (btn_r, sym, hit) in [
            (n.minus, "−", Hit::StepNumber(n.edit_id, -1)),
            (n.plus, "+", Hit::StepNumber(n.edit_id, 1)),
        ] {
            let hot = ps.hovered == Some(hit);
            if is_glass {
                self.fill_rr(btn_r, 8.0, WHITE, if hot { 0.16 } else { 0.08 });
            } else {
                self.paint_ascii_chip(
                    btn_r,
                    8.0,
                    if hot { reading::BG_OBSIDIAN_RAISED } else { reading::BG_OBSIDIAN },
                    0.92,
                    if hot { reading::ACCENT_SHIMMER } else { ACCENT_NEBULA_DEEP },
                    if hot { 0.58 } else { 0.34 },
                );
            }
            self.draw_text(
                sym,
                &self.fmt_mono_bold,
                btn_r,
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
                0.92,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
        self.paint_input_well(n.slot, is_glass, ps.focused_edit == Some(n.edit_id));
        if let Some(fallback) = ps.hidden_values.get(&n.edit_id) {
            self.draw_text(
                fallback,
                &self.fmt_body,
                n.slot,
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
                0.94,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
        self.draw_text(
            &n.unit,
            &self.fmt_small,
            RectF {
                x: n.plus.x + n.plus.w + 6.0,
                y: n.plus.y,
                w: 42.0,
                h: n.plus.h,
            },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_SECONDARY },
            if is_glass { 0.72 } else { 0.92 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }

    fn paint_time_row(&self, tr: &TimeRow, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        let text_w = (tr.hour_minus.x - tr.rect.x - 14.0).max(80.0);
        self.draw_text(
            &tr.title,
            &self.fmt_body,
            RectF { x: tr.rect.x + 32.0, y: tr.rect.y + 4.0, w: text_w, h: 20.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
            0.96,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &tr.desc,
            &self.fmt_tiny,
            RectF { x: tr.rect.x + 32.0, y: tr.rect.y + 24.0, w: text_w, h: 16.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.54 } else { 0.90 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        for (r, sym, hit) in [
            (tr.hour_minus, "−", Hit::StepClockHour(-1)),
            (tr.hour_plus, "+", Hit::StepClockHour(1)),
            (tr.min_minus, "−", Hit::StepClockMinute(-5)),
            (tr.min_plus, "+", Hit::StepClockMinute(5)),
        ] {
            let hot = ps.hovered == Some(hit);
            if is_glass {
                self.fill_rr(r, 8.0, WHITE, if hot { 0.16 } else { 0.08 });
            } else {
                self.paint_ascii_chip(
                    r,
                    8.0,
                    if hot { reading::BG_OBSIDIAN_RAISED } else { reading::BG_OBSIDIAN },
                    0.92,
                    if hot { reading::ACCENT_SHIMMER } else { ACCENT_NEBULA_DEEP },
                    if hot { 0.58 } else { 0.34 },
                );
            }
            self.draw_text(
                sym,
                &self.fmt_mono_bold,
                r,
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
                0.92,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
        for (box_r, val, unit, unit_x) in [
            (tr.hour_box, format!("{:02}", tr.hour), "时", tr.hour_plus.x + tr.hour_plus.w + 4.0),
            (tr.min_box, format!("{:02}", tr.minute), "分", tr.min_plus.x + tr.min_plus.w + 4.0),
        ] {
            self.paint_input_well(box_r, is_glass, false);
            self.draw_text(
                &val,
                &self.fmt_mono_bold,
                box_r,
                if is_glass { glass::INK_PRIMARY } else { reading::ACCENT_SHIMMER },
                0.96,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
            self.draw_text(
                unit,
                &self.fmt_small,
                RectF { x: unit_x, y: box_r.y, w: 20.0, h: box_r.h },
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_SECONDARY },
                if is_glass { 0.72 } else { 0.92 },
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }
    }

    fn paint_fold_row(&self, f: &FoldRow, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        let hot = ps.hovered == Some(f.hit);
        if hot {
            self.fill_rr(
                f.rect,
                9.0,
                if is_glass { WHITE } else { reading::BG_OBSIDIAN_RAISED },
                if is_glass { 0.08 } else { 0.72 },
            );
        }
        let arrow = if f.open { "▾" } else { "▸" };
        let title = if is_glass {
            format!("{arrow}  {}", f.title)
        } else {
            format!("[{arrow}]  {}", f.title)
        };
        self.draw_text(
            &title,
            &self.fmt_body_bold,
            RectF { x: f.rect.x + 6.0, y: f.rect.y, w: 250.0, h: f.rect.h },
            if is_glass { glass::INK_PRIMARY } else { reading::ACCENT_SHIMMER },
            0.94,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &f.summary,
            &self.fmt_tiny,
            RectF {
                x: f.rect.x + 250.0,
                y: f.rect.y,
                w: (f.rect.w - 258.0).max(40.0),
                h: f.rect.h,
            },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.56 } else { 0.88 },
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );
    }

    fn paint_model_selector(&self, ms: &ModelSelector, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        let text_w = (ms.button.x - ms.rect.x - 14.0).max(80.0);
        self.draw_text(
            &ms.title,
            &self.fmt_body,
            RectF { x: ms.rect.x + 4.0, y: ms.rect.y + 4.0, w: text_w, h: 20.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
            0.96,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &ms.desc,
            &self.fmt_tiny,
            RectF { x: ms.rect.x + 4.0, y: ms.rect.y + 24.0, w: text_w, h: 16.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.54 } else { 0.90 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let hot = ps.hovered == Some(Hit::ToggleModelMenu);
        if is_glass {
            self.fill_rr(ms.button, 9.0, WHITE, if ms.open || hot { 0.14 } else { 0.08 });
            self.stroke_rr(
                ms.button,
                9.0,
                if ms.open { glass::ACCENT_CYAN } else { WHITE },
                if ms.open { 0.50 } else { 0.14 },
                1.0,
            );
        } else {
            self.paint_ascii_chip(
                ms.button,
                9.0,
                if hot || ms.open { reading::BG_OBSIDIAN_RAISED } else { reading::BG_OBSIDIAN },
                0.96,
                if ms.open { reading::ACCENT_SHIMMER } else { ACCENT_NEBULA_DEEP },
                if ms.open || hot { 0.62 } else { 0.42 },
            );
        }
        let label = if ms.effective != ms.current && ms.current != "本地规则" {
            format!("{} ({})", ms.current, ms.effective)
        } else {
            ms.current.clone()
        };
        self.draw_text(
            &label,
            &self.fmt_small_bold,
            RectF { x: ms.button.x + 10.0, y: ms.button.y, w: ms.button.w - 30.0, h: ms.button.h },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
            0.96,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            if ms.open { "▴" } else { "▾" },
            &self.fmt_mono,
            RectF { x: ms.button.x + ms.button.w - 22.0, y: ms.button.y, w: 18.0, h: ms.button.h },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_SECONDARY },
            0.86,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
    }

    fn paint_model_popup(&self, ms: &ModelSelector, ps: &PaintState<'_>) {
        if !ms.open {
            return;
        }
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        if is_glass {
            self.fill_rr(ms.popup, 12.0, (10, 16, 26), 0.97);
            self.stroke_rr(ms.popup, 12.0, WHITE, 0.22, 1.0);
        } else {
            self.fill_rr(ms.popup, 12.0, reading::BG_OBSIDIAN_CARD, 0.99);
            self.stroke_rr(ms.popup, 12.0, reading::ACCENT_SHIMMER, 0.48, 1.0);
        }
        for (r, hit, name, active) in &ms.options {
            let hot = ps.hovered == Some(*hit);
            if *active || hot {
                self.fill_rr(
                    *r,
                    7.0,
                    if is_glass {
                        if *active { glass::ACCENT_CYAN } else { WHITE }
                    } else if *active {
                        reading::ACCENT_LISTEN
                    } else {
                        reading::BG_OBSIDIAN_RAISED
                    },
                    if *active { 0.18 } else if is_glass { 0.10 } else { 0.90 },
                );
            }
            let prefix = if *active { "✓  " } else { "    " };
            self.draw_text(
                &format!("{prefix}{name}"),
                if *active { &self.fmt_small_bold } else { &self.fmt_small },
                RectF { x: r.x + 8.0, y: r.y, w: r.w - 16.0, h: r.h },
                if *active {
                    if is_glass { glass::ACCENT_CYAN } else { reading::ACCENT_LISTEN }
                } else if is_glass {
                    glass::INK_PRIMARY
                } else {
                    reading::TEXT_PRIMARY
                },
                0.96,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }
    }

    fn paint_library(&self, lib: &LibraryPane, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        // Search slot + New button + Filter chips
        self.paint_input_well(lib.search_slot, is_glass, ps.focused_edit == Some(EditId::Search));
        if ps.search_empty && ps.focused_edit != Some(EditId::Search) {
            self.draw_text(
                "搜索记忆正文、项目或来源…",
                &self.fmt_small,
                RectF {
                    x: lib.search_slot.x + 10.0,
                    y: lib.search_slot.y,
                    w: lib.search_slot.w - 20.0,
                    h: lib.search_slot.h,
                },
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
                if is_glass { 0.42 } else { 0.72 },
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }
        self.paint_chip_btn(&lib.new_btn, ps);
        for f in &lib.filters {
            self.paint_chip_btn(f, ps);
        }

        // Left list & Right detail panes
        if is_glass {
            self.fill_rr(lib.list_rect, 14.0, WHITE, 0.045);
            self.stroke_rr(lib.list_rect, 14.0, WHITE, 0.10, 0.9);
            self.fill_rr(lib.detail_rect, 14.0, WHITE, 0.055);
            self.stroke_rr(lib.detail_rect, 14.0, WHITE, 0.10, 0.9);
        } else {
            self.paint_ascii_card(lib.list_rect, 14.0, 101);
            self.paint_ascii_card(lib.detail_rect, 14.0, 202);
        }

        // Clipped memory card list (reusing `chat.rs` ASCII / Glass card grammar!)
        let lv = lib.list_viewport;
        unsafe {
            self.rt.PushAxisAlignedClip(
                &rect_f(lv.x, lv.y, lv.w, lv.h),
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }
        if lib.rows.is_empty() {
            self.draw_text(
                &lib.empty_note,
                &self.fmt_wrap,
                RectF { x: lv.x + 12.0, y: lv.y + 16.0, w: lv.w - 24.0, h: 64.0 },
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
                if is_glass { 0.56 } else { 0.88 },
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        } else {
            for row in &lib.rows {
                if row.rect.y + row.rect.h < lv.y || row.rect.y > lv.y + lv.h {
                    continue;
                }
                let hot = ps.hovered == Some(row.hit);
                let k_rgb = kind_color(row.kind, is_glass);
                let kind_name = KINDS.get(row.kind).copied().unwrap_or("记忆");
                if is_glass {
                    if row.selected {
                        self.fill_rr(row.rect, 10.0, glass::ACCENT_CYAN, 0.18);
                        self.stroke_rr(row.rect, 10.0, glass::ACCENT_CYAN, 0.42, 0.9);
                    } else if hot {
                        self.fill_rr(row.rect, 10.0, WHITE, 0.08);
                    }
                    // Luminous role dot + kind label (just like `glass-chat-150.png`)
                    self.fill_circle(row.rect.x + 12.0, row.rect.y + 15.0, 4.4, k_rgb, 0.24);
                    self.fill_circle(row.rect.x + 12.0, row.rect.y + 15.0, 2.5, k_rgb, 0.98);
                    self.draw_text(
                        kind_name,
                        &self.fmt_small_bold,
                        RectF { x: row.rect.x + 21.0, y: row.rect.y + 6.0, w: 80.0, h: 18.0 },
                        k_rgb,
                        0.96,
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                    );
                    let status_txt = if row.pending {
                        "待确认"
                    } else if row.pinned {
                        "已固定"
                    } else if !row.project.is_empty() {
                        row.project.as_str()
                    } else {
                        ""
                    };
                    if !status_txt.is_empty() {
                        let st_rgb = if row.pending {
                            glass::ACCENT_AMBER
                        } else if row.pinned {
                            glass::ACCENT_CYAN
                        } else {
                            glass::INK_PRIMARY
                        };
                        self.draw_text(
                            status_txt,
                            &self.fmt_tiny,
                            RectF {
                                x: row.rect.x + row.rect.w - 92.0,
                                y: row.rect.y + 6.0,
                                w: 84.0,
                                h: 18.0,
                            },
                            st_rgb,
                            0.86,
                            DWRITE_TEXT_ALIGNMENT_TRAILING,
                        );
                    }
                    self.draw_text(
                        &row.text,
                        &self.fmt_body,
                        RectF { x: row.rect.x + 10.0, y: row.rect.y + 28.0, w: row.rect.w - 20.0, h: 24.0 },
                        glass::INK_PRIMARY,
                        0.94,
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                    );
                    if !row.selected {
                        self.draw_line(
                            (row.rect.x + 10.0, row.rect.y + row.rect.h + 3.0),
                            (row.rect.x + row.rect.w - 10.0, row.rect.y + row.rect.h + 3.0),
                            WHITE,
                            0.07,
                            0.8,
                        );
                    }
                } else {
                    // ASCII `chat-150.png` style card with `[ 偏好 ]` pill, `#001` id & left guide rail
                    let bg = if row.selected {
                        lerp_rgb(reading::BG_OBSIDIAN_CARD, k_rgb, 0.12)
                    } else if hot {
                        reading::BG_OBSIDIAN_RAISED
                    } else {
                        reading::BG_OBSIDIAN
                    };
                    self.fill_rr(row.rect, 10.0, bg, 0.92);
                    if row.selected {
                        self.stroke_rr(row.rect, 10.0, k_rgb, 0.56, 1.0);
                    }
                    // Kind badge pill (wide enough so `[ 偏好 ]` never truncates)
                    let badge_w = (kind_name.chars().count() as f64 * 14.0 + 30.0).clamp(62.0, 96.0);
                    let badge_r = RectF {
                        x: row.rect.x + 8.0,
                        y: row.rect.y + 7.0,
                        w: badge_w,
                        h: 18.0,
                    };
                    self.fill_rr(badge_r, 9.0, k_rgb, 0.14);
                    self.draw_text(
                        &format!("[ {kind_name} ]"),
                        &self.fmt_mono_xs,
                        badge_r,
                        k_rgb,
                        0.96,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );
                    let right_meta = if row.pending {
                        format!("待确认  #{:03}", row.id)
                    } else if row.pinned {
                        format!("★ 固定  #{:03}", row.id)
                    } else {
                        format!("#{:03}", row.id)
                    };
                    self.draw_text(
                        &right_meta,
                        &self.fmt_mono_xs,
                        RectF {
                            x: badge_r.x + badge_r.w + 4.0,
                            y: row.rect.y + 7.0,
                            w: (row.rect.x + row.rect.w - 8.0 - (badge_r.x + badge_r.w + 4.0)).max(36.0),
                            h: 18.0,
                        },
                        if row.pending {
                            reading::ACCENT_EMBER_GLOW
                        } else if row.pinned {
                            reading::ACCENT_SHIMMER
                        } else {
                            reading::TEXT_MUTED
                        },
                        0.92,
                        DWRITE_TEXT_ALIGNMENT_TRAILING,
                    );
                    // Vertical guide rail
                    self.draw_line(
                        (row.rect.x + 12.0, row.rect.y + 28.0),
                        (row.rect.x + 12.0, row.rect.y + 52.0),
                        reading::RULE,
                        0.68,
                        1.0,
                    );
                    self.draw_line(
                        (row.rect.x + 12.0, row.rect.y + 52.0),
                        (row.rect.x + 18.0, row.rect.y + 52.0),
                        k_rgb,
                        0.72,
                        1.0,
                    );
                    self.draw_text(
                        &row.text,
                        &self.fmt_body,
                        RectF { x: row.rect.x + 22.0, y: row.rect.y + 29.0, w: row.rect.w - 30.0, h: 24.0 },
                        reading::TEXT_PRIMARY,
                        0.96,
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                    );
                }
            }
        }
        unsafe {
            self.rt.PopAxisAlignedClip();
        }

        // Right detail editor pane
        for k in &lib.kind_chips {
            self.paint_chip_btn(k, ps);
        }
        self.draw_text(
            "记忆正文（语音纠错请写为 误识别 => 正确写法）",
            &self.fmt_tiny,
            RectF {
                x: lib.text_slot.x,
                y: lib.text_slot.y - 18.0,
                w: lib.text_slot.w,
                h: 16.0,
            },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.56 } else { 0.90 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.paint_input_well(lib.text_slot, is_glass, ps.focused_edit == Some(EditId::ItemText));

        // Project & Importance labels + input wells + pin chip
        self.draw_text(
            "项目",
            &self.fmt_tiny,
            RectF {
                x: lib.detail_rect.x + 14.0,
                y: lib.project_slot.y,
                w: 32.0,
                h: lib.project_slot.h,
            },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.62 } else { 0.92 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.paint_input_well(lib.project_slot, is_glass, ps.focused_edit == Some(EditId::ItemProject));
        self.draw_text(
            "重要性",
            &self.fmt_tiny,
            RectF {
                x: lib.importance_slot.x - 46.0,
                y: lib.importance_slot.y,
                w: 42.0,
                h: lib.importance_slot.h,
            },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.62 } else { 0.92 },
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );
        self.paint_input_well(
            lib.importance_slot,
            is_glass,
            ps.focused_edit == Some(EditId::ItemImportance),
        );
        self.paint_chip_btn(&lib.pinned_btn, ps);

        // Metadata lines
        let my = lib.project_slot.y + lib.project_slot.h + 8.0;
        self.draw_text(
            &lib.meta_line1,
            &self.fmt_tiny,
            RectF { x: lib.text_slot.x, y: my, w: lib.text_slot.w, h: 16.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_SECONDARY },
            if is_glass { 0.66 } else { 0.92 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_text(
            &lib.meta_line2,
            &self.fmt_tiny,
            RectF { x: lib.text_slot.x, y: my + 16.0, w: lib.text_slot.w, h: 16.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
            if is_glass { 0.48 } else { 0.86 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        self.paint_chip_btn(&lib.save_btn, ps);
        self.paint_chip_btn(&lib.delete_btn, ps);
        self.paint_chip_btn(&lib.import_btn, ps);
        self.paint_chip_btn(&lib.export_btn, ps);
    }

    fn paint_records(&self, rec: &RecordsPane, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        for b in &rec.mode_tabs {
            self.paint_chip_btn(b, ps);
        }
        self.paint_chip_btn(&rec.restore_btn, ps);

        if is_glass {
            self.fill_rr(rec.list_rect, 14.0, WHITE, 0.045);
            self.stroke_rr(rec.list_rect, 14.0, WHITE, 0.10, 0.9);
            self.fill_rr(rec.detail_rect, 14.0, WHITE, 0.055);
            self.stroke_rr(rec.detail_rect, 14.0, WHITE, 0.10, 0.9);
        } else {
            self.paint_ascii_card(rec.list_rect, 14.0, 101);
            self.paint_ascii_card(rec.detail_rect, 14.0, 202);
        }

        let lv = rec.list_viewport;
        unsafe {
            self.rt.PushAxisAlignedClip(
                &rect_f(lv.x, lv.y, lv.w, lv.h),
                D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            );
        }
        if rec.rows.is_empty() {
            self.draw_text(
                &rec.empty_note,
                &self.fmt_small,
                RectF { x: lv.x + 12.0, y: lv.y + 14.0, w: lv.w - 24.0, h: 24.0 },
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
                if is_glass { 0.56 } else { 0.88 },
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        } else {
            for row in &rec.rows {
                if row.rect.y + row.rect.h < lv.y || row.rect.y > lv.y + lv.h {
                    continue;
                }
                let hot = ps.hovered == Some(row.hit);
                if is_glass {
                    if row.selected {
                        self.fill_rr(row.rect, 10.0, glass::ACCENT_CYAN, 0.18);
                        self.stroke_rr(row.rect, 10.0, glass::ACCENT_CYAN, 0.40, 0.9);
                    } else if hot {
                        self.fill_rr(row.rect, 10.0, WHITE, 0.08);
                    }
                } else {
                    let bg = if row.selected {
                        lerp_rgb(reading::BG_OBSIDIAN_CARD, reading::ACCENT_SHIMMER, 0.14)
                    } else if hot {
                        reading::BG_OBSIDIAN_RAISED
                    } else {
                        reading::BG_OBSIDIAN
                    };
                    self.fill_rr(row.rect, 9.0, bg, 0.92);
                    if row.selected {
                        self.stroke_rr(row.rect, 9.0, reading::ACCENT_SHIMMER, 0.52, 1.0);
                    }
                }
                self.draw_text(
                    &format!("{}  ·  {}", row.time, row.badge),
                    &self.fmt_mono_xs,
                    RectF { x: row.rect.x + 10.0, y: row.rect.y + 6.0, w: row.rect.w - 20.0, h: 16.0 },
                    if is_glass { glass::ACCENT_CYAN } else { reading::ACCENT_SHIMMER },
                    0.90,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
                self.draw_text(
                    &row.summary,
                    &self.fmt_small,
                    RectF { x: row.rect.x + 10.0, y: row.rect.y + 24.0, w: row.rect.w - 20.0, h: 20.0 },
                    if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
                    0.94,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }
        }
        unsafe {
            self.rt.PopAxisAlignedClip();
        }

        // Right detail preview card
        let dx = rec.detail_rect.x + 14.0;
        let dw = rec.detail_rect.w - 28.0;
        self.draw_text(
            &rec.detail_title,
            &self.fmt_section,
            RectF { x: dx, y: rec.detail_rect.y + 14.0, w: dw, h: 22.0 },
            if is_glass { glass::INK_PRIMARY } else { reading::ACCENT_SHIMMER },
            0.96,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.draw_line(
            (dx, rec.detail_rect.y + 42.0),
            (dx + dw, rec.detail_rect.y + 42.0),
            if is_glass { WHITE } else { reading::RULE },
            if is_glass { 0.10 } else { 0.36 },
            0.9,
        );
        self.draw_text(
            &rec.detail_body,
            &self.fmt_wrap,
            RectF {
                x: dx,
                y: rec.detail_rect.y + 52.0,
                w: dw,
                h: (rec.detail_rect.h - 66.0).max(40.0),
            },
            if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
            if is_glass { 0.86 } else { 0.94 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }

    fn paint_footer(&self, layout: &Layout, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        self.draw_line(
            (20.0, layout.footer.y),
            (layout.width - 20.0, layout.footer.y),
            if is_glass { WHITE } else { reading::RULE },
            if is_glass { 0.10 } else { 0.35 },
            1.0,
        );
        let dot_rgb = if ps.notice_is_error {
            if is_glass { glass::ACCENT_CORAL } else { reading::ACCENT_DANGER }
        } else if ps.dirty {
            if is_glass { glass::ACCENT_AMBER } else { reading::ACCENT_EMBER_GLOW }
        } else if is_glass {
            glass::ACCENT_EMERALD
        } else {
            reading::ACCENT_LISTEN
        };
        let cy = layout.notice_rect.y + layout.notice_rect.h * 0.5;
        self.fill_circle(layout.notice_rect.x + 5.0, cy, 3.0, dot_rgb, 0.92);
        self.draw_text(
            ps.notice,
            &self.fmt_small,
            RectF {
                x: layout.notice_rect.x + 15.0,
                y: layout.notice_rect.y,
                w: (layout.notice_rect.w - 15.0).max(40.0),
                h: layout.notice_rect.h,
            },
            if ps.notice_is_error {
                dot_rgb
            } else if ps.dirty {
                dot_rgb
            } else if is_glass {
                glass::INK_PRIMARY
            } else {
                reading::TEXT_SECONDARY
            },
            if is_glass && !ps.dirty && !ps.notice_is_error { 0.66 } else { 0.96 },
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.paint_chip_btn(&layout.cancel_btn, ps);
        self.paint_chip_btn(&layout.save_btn, ps);
    }

    fn paint_all(&self, layout: &Layout, ps: &PaintState<'_>) {
        let is_glass = ps.skin == UiSkin::LiquidGlass;
        self.paint_shell(layout, ps);
        self.paint_header_and_tabs(layout, ps);

        // Clipped body viewport for scrollable setting tabs
        let vp = layout.viewport;
        let clip_body = matches!(ps.active_page, Page::Overview | Page::Schedule | Page::Privacy);
        if clip_body {
            unsafe {
                self.rt.PushAxisAlignedClip(
                    &rect_f(vp.x - 2.0, vp.y - 2.0, vp.w + 4.0, vp.h + 4.0),
                    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                );
            }
        }

        if let Some(ref b) = layout.status_banner {
            self.paint_status_banner(b, ps);
        }
        if let Some(ref pb) = layout.paused_banner {
            if is_glass {
                self.fill_rr(pb.rect, 14.0, WHITE, 0.06);
                self.stroke_rr(pb.rect, 14.0, glass::ACCENT_AMBER, 0.36, 1.0);
            } else {
                self.paint_ascii_card(pb.rect, 16.0, 101);
            }
            self.draw_text(
                &pb.message,
                &self.fmt_wrap,
                RectF {
                    x: pb.rect.x + 20.0,
                    y: pb.rect.y + 18.0,
                    w: pb.rect.w - 40.0,
                    h: 46.0,
                },
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
                0.94,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.paint_chip_btn(&pb.action, ps);
        }

        // Card backdrops: ASCII uses obsidian particle cards; Liquid Glass stays flat with subtle hairlines
        for (idx, card) in layout.cards.iter().enumerate() {
            if is_glass {
                if idx > 0 {
                    self.draw_line(
                        (card.rect.x + 8.0, card.rect.y - 6.0),
                        (card.rect.x + card.rect.w - 8.0, card.rect.y - 6.0),
                        WHITE,
                        0.08,
                        1.0,
                    );
                }
            } else {
                self.paint_ascii_card(card.rect, 16.0, card.seed);
            }
        }

        for sec in &layout.sections {
            self.paint_section(sec, is_glass);
        }
        for c in &layout.extra_chips {
            self.paint_chip_btn(c, ps);
        }
        for t in &layout.toggles {
            self.paint_toggle_row(t, ps);
        }
        for g in &layout.segs {
            self.paint_seg_group(g, ps);
        }
        for n in &layout.numbers {
            self.paint_number_row(n, ps);
        }
        if let Some(ref tr) = layout.time_row {
            self.paint_time_row(tr, ps);
        }
        for tx in &layout.texts {
            let text_w = if tx.multiline {
                tx.rect.w - 8.0
            } else {
                (tx.slot.x - tx.rect.x - 14.0).max(80.0)
            };
            self.draw_text(
                &tx.title,
                &self.fmt_body,
                RectF { x: tx.rect.x + 4.0, y: tx.rect.y + 4.0, w: text_w, h: 18.0 },
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
                0.96,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.draw_text(
                &tx.desc,
                &self.fmt_tiny,
                RectF { x: tx.rect.x + 4.0, y: tx.rect.y + 22.0, w: text_w, h: 16.0 },
                if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
                if is_glass { 0.54 } else { 0.90 },
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.paint_input_well(tx.slot, is_glass, ps.focused_edit == Some(tx.edit_id));
            if let Some(fallback) = ps.hidden_values.get(&tx.edit_id) {
                if !fallback.is_empty() {
                    self.draw_text(
                        fallback,
                        if tx.multiline { &self.fmt_wrap } else { &self.fmt_small },
                        RectF {
                            x: tx.slot.x + 8.0,
                            y: tx.slot.y + if tx.multiline { 6.0 } else { 0.0 },
                            w: (tx.slot.w - 16.0).max(20.0),
                            h: (tx.slot.h - if tx.multiline { 12.0 } else { 0.0 }).max(16.0),
                        },
                        if is_glass { glass::INK_PRIMARY } else { reading::TEXT_PRIMARY },
                        0.92,
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                    );
                }
            }
            if tx.edit_id == EditId::Project
                && ps.project_empty
                && ps.focused_edit != Some(EditId::Project)
            {
                self.draw_text(
                    &tx.placeholder,
                    &self.fmt_small,
                    RectF { x: tx.slot.x + 10.0, y: tx.slot.y, w: tx.slot.w - 20.0, h: tx.slot.h },
                    if is_glass { glass::INK_PRIMARY } else { reading::TEXT_MUTED },
                    if is_glass { 0.40 } else { 0.68 },
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }
        }
        for f in &layout.folds {
            self.paint_fold_row(f, ps);
        }
        for k in &layout.kind_chips {
            self.paint_chip_btn(k, ps);
        }
        if let Some(ref ms) = layout.model_selector {
            self.paint_model_selector(ms, ps);
        }
        if let Some(ref lib) = layout.library {
            self.paint_library(lib, ps);
        }
        if let Some(ref rec) = layout.records {
            self.paint_records(rec, ps);
        }

        // Open model popup renders above viewport siblings
        if let Some(ref ms) = layout.model_selector {
            self.paint_model_popup(ms, ps);
        }

        if clip_body {
            unsafe {
                self.rt.PopAxisAlignedClip();
            }
        }

        // Sleek capsule scrollbar
        if let (Some(track), Some(thumb)) = (layout.scrollbar_track, layout.scrollbar_thumb) {
            self.fill_rr(track, track.w * 0.5, WHITE, if is_glass { 0.08 } else { 0.06 });
            self.fill_rr(
                thumb,
                thumb.w * 0.5,
                if is_glass { WHITE } else { reading::RULE },
                if is_glass { 0.36 } else { 0.72 },
            );
        }

        self.paint_footer(layout, ps);
    }
}

pub(super) fn skin_and_ocean() -> (UiSkin, bool) {
    let skin = active_skin();
    let ocean = skin == UiSkin::LiquidGlass && glass_ocean_enabled();
    (skin, ocean)
}
