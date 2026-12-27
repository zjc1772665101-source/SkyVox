//! 120 fps click-through Direct2D visual guidance ("只教不点 / Guide") overlay layer.
//!
//! Consumes fixed-capacity `Copy` [`GuideOverlay`] frames from `kalino_agent_core::guide`,
//! renders soft pulsing highlight rounded boxes, smooth directional arrows, Set-of-Mark numbered
//! badges (for voice disambiguation like "点 2 号"), and a bottom hint capsule with zero Rust heap
//! allocations on the render hot path.
//!
//! The native Win32 window uses:
//! `WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE`
//! plus `WDA_EXCLUDEFROMCAPTURE` and `NonRudeHWND`, so it never steals focus, never intercepts real
//! user mouse clicks, and never pollutes desktop screenshots.

use super::paint::put;
use super::screen::{pixels, scale, Dib};
use crate::guide::{
    Arrow, ColorRgba, GuideItem, GuideOverlay, HighlightBox, NumberBadge, PointF, RectF,
};
use crate::wire::monotonic;
use serde_json::Value;
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::{Mutex, OnceLock};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory, ID2D1SolidColorBrush,
    D2D1_ANTIALIAS_MODE_PER_PRIMITIVE, D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE,
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_RENDER_TARGET_TYPE_DEFAULT, D2D1_RENDER_TARGET_USAGE_NONE, D2D1_ROUNDED_RECT,
    D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED,
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_BOLD,
    DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows_numerics::Vector2;

const WM_GUIDE_SYNC: u32 = WM_APP + 51;
const WM_GUIDE_DESTROY: u32 = WM_APP + 52;
const MIN_FRAME_SECS: f64 = 1.0 / 120.0;

/// Required extended styles for a click-through, non-activating topmost Guide surface.
pub const GUIDE_WINDOW_EX_STYLE: WINDOW_EX_STYLE = WINDOW_EX_STYLE(
    WS_EX_LAYERED.0
        | WS_EX_TRANSPARENT.0
        | WS_EX_TOPMOST.0
        | WS_EX_TOOLWINDOW.0
        | WS_EX_NOACTIVATE.0,
);

/// Pure-logic, zero-heap-allocation state holder for the Guide overlay.
#[derive(Clone, Copy, Debug)]
pub struct GuideOverlayState {
    overlay: GuideOverlay,
    visible: bool,
    generation: u64,
}

impl Default for GuideOverlayState {
    fn default() -> Self {
        Self::new()
    }
}

impl GuideOverlayState {
    pub fn new() -> Self {
        let mut overlay = GuideOverlay::default();
        overlay.ttl_ms = 0;
        Self {
            overlay,
            visible: false,
            generation: 0,
        }
    }

    /// Replace the active [`GuideOverlay`] in place without any heap allocation.
    pub fn set_overlay(&mut self, mut overlay: GuideOverlay, now_ms: u64) {
        if overlay.is_empty() || overlay.ttl_ms == 0 {
            self.clear();
            return;
        }
        if overlay.created_at_ms == 0 {
            overlay.created_at_ms = now_ms;
        }
        if overlay.is_expired(now_ms) {
            self.clear();
            return;
        }
        self.overlay = overlay;
        self.visible = true;
        self.generation = self.generation.wrapping_add(1);
    }

    /// Immediately hide and clear the overlay. Returns `true` if it was previously visible.
    pub fn clear(&mut self) -> bool {
        let was_visible = self.visible;
        self.overlay.clear();
        self.overlay.ttl_ms = 0;
        self.overlay.created_at_ms = 0;
        self.overlay.target_window_id.set("");
        self.overlay.snapshot_gen = 0;
        self.visible = false;
        if was_visible {
            self.generation = self.generation.wrapping_add(1);
        }
        was_visible
    }

    /// Expire the overlay automatically once its TTL elapses. Returns `true` when it expires.
    pub fn tick_expire(&mut self, now_ms: u64) -> bool {
        if self.visible && self.overlay.is_expired(now_ms) {
            self.clear();
            return true;
        }
        false
    }

    /// Dismiss on Escape key.
    pub fn on_escape(&mut self) -> bool {
        self.clear()
    }

    /// Auto-clear if the user switched away from the target window bound to this guide frame.
    pub fn on_window_changed(&mut self, active_window_id: &str) -> bool {
        if !self.visible {
            return false;
        }
        if !self.overlay.target_window_id.is_empty()
            && self.overlay.target_window_id.as_str() != active_window_id
        {
            return self.clear();
        }
        false
    }

    #[inline]
    pub fn is_visible(&self) -> bool {
        self.visible
    }

    #[inline]
    pub fn generation(&self) -> u64 {
        self.generation
    }

    #[inline]
    pub fn current(&self) -> Option<&GuideOverlay> {
        self.visible.then_some(&self.overlay)
    }

    #[inline]
    pub fn snapshot(&self) -> Option<GuideOverlay> {
        self.visible.then_some(self.overlay)
    }

    /// Find a numbered Set-of-Mark badge by spoken number (e.g., "点 2 号").
    #[inline]
    pub fn find_badge(&self, number: u16) -> Option<&NumberBadge> {
        self.current()?.find_badge(number)
    }

    /// Parse and apply a `POST /show` `"guide"` payload (`null` / `{}` / `{"clear": true}` clears).
    pub fn apply_json(&mut self, v: &Value, now_ms: u64) -> bool {
        if v.is_null() {
            return self.clear();
        }
        let Some(obj) = v.as_object() else {
            return self.clear();
        };
        if obj.is_empty() || obj.get("clear").and_then(Value::as_bool) == Some(true) {
            return self.clear();
        }
        if let Some(overlay) = GuideOverlay::from_json(v) {
            let was = self.visible;
            self.set_overlay(overlay, now_ms);
            return self.visible || was;
        }
        false
    }
}

// ------------------------------------------------------------------ Pure rendering geometry helpers

/// Smooth pulsing intensity in `0.62..=1.0` driven at 120 fps from `now_ms`.
#[inline]
pub fn pulse_intensity(now_ms: u64, created_at_ms: u64) -> f32 {
    let elapsed_s = now_ms.saturating_sub(created_at_ms) as f32 * 0.001;
    let wave = 0.5 + 0.5 * (elapsed_s * 4.2).sin();
    0.62 + 0.38 * wave
}

/// Computes the softly expanded outer glow rectangle for a pulsing [`HighlightBox`].
#[inline]
pub fn highlight_glow_rect(hl: &HighlightBox, pulse: f32) -> RectF {
    let spread = 2.0 + 3.0 * pulse.clamp(0.0, 1.0);
    RectF::new(
        hl.rect.x - spread,
        hl.rect.y - spread,
        (hl.rect.w + spread * 2.0).max(1.0),
        (hl.rect.h + spread * 2.0).max(1.0),
    )
}

/// Computes the two arrowhead wing endpoints `(left_wing, right_wing)` for an [`Arrow`].
/// Safely handles degenerate zero-length arrows without NaN.
pub fn arrow_head_wings(arrow: &Arrow) -> (PointF, PointF) {
    let dx = arrow.to.x - arrow.from.x;
    let dy = arrow.to.y - arrow.from.y;
    let len = (dx * dx + dy * dy).sqrt();
    if len < 1e-3 {
        return (arrow.to, arrow.to);
    }
    let ux = dx / len;
    let uy = dy / len;
    let head = arrow.head_size.max(4.0).min(len * 0.75);
    let half_w = head * 0.55;
    let base_x = arrow.to.x - ux * head;
    let base_y = arrow.to.y - uy * head;
    let px = -uy;
    let py = ux;
    (
        PointF::new(base_x + px * half_w, base_y + py * half_w),
        PointF::new(base_x - px * half_w, base_y - py * half_w),
    )
}

/// Bounding rectangle of a [`NumberBadge`] circle in logical screen coordinates.
#[inline]
pub fn badge_circle_rect(badge: &NumberBadge) -> RectF {
    let r = badge.radius.max(8.0);
    RectF::new(badge.anchor.x - r, badge.anchor.y - r, r * 2.0, r * 2.0)
}

/// Computes the centred bottom hint capsule rectangle for `overlay.hint`.
pub fn hint_capsule_rect(screen_w: f32, screen_h: f32, hint_chars: usize) -> RectF {
    let est_w = (96.0 + hint_chars as f32 * 13.5).clamp(180.0, (screen_w - 48.0).max(180.0));
    let h = 42.0;
    let x = ((screen_w - est_w) * 0.5).max(16.0);
    let y = (screen_h - 86.0 - h).max(24.0);
    RectF::new(x, y, est_w, h)
}

/// Formats a `u16` badge number into a stack-allocated UTF-16 slice with zero heap allocation.
#[inline]
fn format_u16_utf16(mut n: u16, buf: &mut [u16; 6]) -> usize {
    if n == 0 {
        buf[0] = b'0' as u16;
        return 1;
    }
    let mut tmp = [0u16; 6];
    let mut len = 0usize;
    while n > 0 && len < tmp.len() {
        tmp[len] = b'0' as u16 + (n % 10);
        n /= 10;
        len += 1;
    }
    for i in 0..len {
        buf[i] = tmp[len - 1 - i];
    }
    len
}

// ------------------------------------------------------------------ Direct2D zero-alloc renderer

fn d2d_color(c: ColorRgba, alpha_scale: f32) -> D2D1_COLOR_F {
    D2D1_COLOR_F {
        r: c.r as f32 / 255.0,
        g: c.g as f32 / 255.0,
        b: c.b as f32 / 255.0,
        a: ((c.a as f32 / 255.0) * alpha_scale).clamp(0.0, 1.0),
    }
}

fn d2d_rect(r: RectF) -> D2D_RECT_F {
    D2D_RECT_F {
        left: r.x,
        top: r.y,
        right: r.x + r.w,
        bottom: r.y + r.h,
    }
}

fn d2d_rrect(r: RectF, rad: f32) -> D2D1_ROUNDED_RECT {
    let clamped = rad.min(r.w * 0.5).min(r.h * 0.5).max(0.0);
    D2D1_ROUNDED_RECT {
        rect: d2d_rect(r),
        radiusX: clamped,
        radiusY: clamped,
    }
}

/// Direct2D + DirectWrite renderer for [`GuideOverlay`], reusing all buffers for 0-alloc hot frames.
pub struct GuideD2dRenderer {
    factory: ID2D1Factory,
    rt: ID2D1DCRenderTarget,
    brush: ID2D1SolidColorBrush,
    fmt_badge: IDWriteTextFormat,
    fmt_label: IDWriteTextFormat,
    fmt_hint: IDWriteTextFormat,
    wide: RefCell<Vec<u16>>,
}

impl GuideD2dRenderer {
    pub fn new() -> Result<Self, String> {
        unsafe {
            let factory: ID2D1Factory = D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)
                .map_err(|e| format!("D2D1CreateFactory(guide) failed: {e}"))?;
            let dwrite: IDWriteFactory = DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)
                .map_err(|e| format!("DWriteCreateFactory(guide) failed: {e}"))?;
            let (rt, brush) = Self::create_rt(&factory)?;

            let make_fmt = |family: &str, size: f32, weight, align| -> Result<IDWriteTextFormat, String> {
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
                    .map_err(|e| format!("CreateTextFormat(guide:{family}) failed: {e}"))?;
                let _ = fmt.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
                let _ = fmt.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
                let _ = fmt.SetTextAlignment(align);
                Ok(fmt)
            };

            let fmt_badge = make_fmt(
                "Segoe UI",
                12.5,
                DWRITE_FONT_WEIGHT_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;
            let fmt_label = make_fmt(
                "Microsoft YaHei UI",
                12.0,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            )?;
            let fmt_hint = make_fmt(
                "Microsoft YaHei UI",
                14.5,
                DWRITE_FONT_WEIGHT_SEMI_BOLD,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            )?;

            Ok(Self {
                factory,
                rt,
                brush,
                fmt_badge,
                fmt_label,
                fmt_hint,
                wide: RefCell::new(Vec::with_capacity(256)),
            })
        }
    }

    fn create_rt(factory: &ID2D1Factory) -> Result<(ID2D1DCRenderTarget, ID2D1SolidColorBrush), String> {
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
        unsafe {
            let rt = factory
                .CreateDCRenderTarget(&props)
                .map_err(|e| format!("CreateDCRenderTarget(guide) failed: {e}"))?;
            rt.SetAntialiasMode(D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE);
            let brush = rt
                .CreateSolidColorBrush(&d2d_color(ColorRgba::ACCENT, 1.0), None)
                .map_err(|e| format!("CreateSolidColorBrush(guide) failed: {e}"))?;
            Ok((rt, brush))
        }
    }

    fn draw_str(&self, text: &str, fmt: &IDWriteTextFormat, rect: RectF, color: ColorRgba, alpha: f32) {
        if text.is_empty() || rect.w <= 1.0 || rect.h <= 1.0 {
            return;
        }
        let mut wide = self.wide.borrow_mut();
        wide.clear();
        wide.extend(text.encode_utf16());
        unsafe {
            self.brush.SetColor(&d2d_color(color, alpha));
            self.rt.DrawText(
                &wide,
                fmt,
                &d2d_rect(rect),
                &self.brush,
                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }

    /// Paint `overlay` into `dib` with zero Rust heap allocation once `self.wide` is warmed.
    pub fn paint(
        &mut self,
        dib: &Dib,
        overlay: &GuideOverlay,
        scale_factor: f64,
        now_ms: u64,
        screen_w_dp: f32,
        screen_h_dp: f32,
    ) -> Result<(), String> {
        let rc = RECT {
            left: 0,
            top: 0,
            right: dib.w,
            bottom: dib.h,
        };
        let dpi = (96.0 * scale_factor.max(0.5)) as f32;
        let pulse = pulse_intensity(now_ms, overlay.created_at_ms);

        let draw_once = |this: &mut Self| -> windows::core::Result<()> {
            unsafe {
                this.rt.BindDC(dib.dc, &rc)?;
                this.rt.SetDpi(dpi, dpi);
                this.rt.BeginDraw();
                this.rt.Clear(Some(&D2D1_COLOR_F {
                    r: 0.0,
                    g: 0.0,
                    b: 0.0,
                    a: 0.0,
                }));

                for item in overlay.items() {
                    match item {
                        GuideItem::Highlight(hl) => {
                            let glow = highlight_glow_rect(hl, pulse);
                            // Soft outer halo
                            this.brush.SetColor(&d2d_color(hl.color, 0.22 * pulse));
                            this.rt.DrawRoundedRectangle(
                                &d2d_rrect(glow, hl.corner_radius + 2.5),
                                &this.brush,
                                hl.stroke_width + 2.5,
                                None,
                            );
                            // Subtle translucent interior tint
                            this.brush.SetColor(&d2d_color(hl.color, 0.09 * pulse));
                            this.rt
                                .FillRoundedRectangle(&d2d_rrect(hl.rect, hl.corner_radius), &this.brush);
                            // Dark keyline for legibility on white backgrounds
                            let dark = RectF::new(
                                hl.rect.x - 1.0,
                                hl.rect.y - 1.0,
                                hl.rect.w + 2.0,
                                hl.rect.h + 2.0,
                            );
                            this.brush
                                .SetColor(&d2d_color(ColorRgba::new(12, 16, 24, 210), 0.85));
                            this.rt.DrawRoundedRectangle(
                                &d2d_rrect(dark, hl.corner_radius + 1.0),
                                &this.brush,
                                hl.stroke_width + 1.4,
                                None,
                            );
                            // Main crisp highlight ring
                            this.brush.SetColor(&d2d_color(hl.color, 0.96 * pulse));
                            this.rt.DrawRoundedRectangle(
                                &d2d_rrect(hl.rect, hl.corner_radius),
                                &this.brush,
                                hl.stroke_width.max(1.5),
                                None,
                            );
                            if !hl.label.is_empty() {
                                let label_str = hl.label.as_str();
                                let tag_w = (18.0 + label_str.chars().count() as f32 * 11.0).clamp(44.0, 220.0);
                                let tag_h = 22.0;
                                let tag_y = if hl.rect.y >= tag_h + 6.0 {
                                    hl.rect.y - tag_h - 4.0
                                } else {
                                    hl.rect.y + hl.rect.h + 4.0
                                };
                                let tag_r = RectF::new(hl.rect.x, tag_y, tag_w, tag_h);
                                this.brush.SetColor(&d2d_color(ColorRgba::BADGE_BG, 0.94));
                                this.rt.FillRoundedRectangle(&d2d_rrect(tag_r, 6.0), &this.brush);
                                this.brush.SetColor(&d2d_color(hl.color, 0.72));
                                this.rt.DrawRoundedRectangle(&d2d_rrect(tag_r, 6.0), &this.brush, 1.0, None);
                                this.draw_str(
                                    label_str,
                                    &this.fmt_label,
                                    RectF::new(tag_r.x + 7.0, tag_r.y, tag_r.w - 12.0, tag_r.h),
                                    ColorRgba::BADGE_FG,
                                    0.98,
                                );
                            }
                        }
                        GuideItem::Arrow(arrow) => {
                            let (w1, w2) = arrow_head_wings(arrow);
                            let p0 = Vector2::new(arrow.from.x, arrow.from.y);
                            let p1 = Vector2::new(arrow.to.x, arrow.to.y);
                            let v1 = Vector2::new(w1.x, w1.y);
                            let v2 = Vector2::new(w2.x, w2.y);

                            // Dark keyline
                            this.brush
                                .SetColor(&d2d_color(ColorRgba::new(12, 16, 24, 215), 0.85));
                            this.rt
                                .DrawLine(p0, p1, &this.brush, arrow.stroke_width + 2.2, None);
                            this.rt
                                .DrawLine(p1, v1, &this.brush, arrow.stroke_width + 2.0, None);
                            this.rt
                                .DrawLine(p1, v2, &this.brush, arrow.stroke_width + 2.0, None);

                            // Accent shaft & head
                            this.brush.SetColor(&d2d_color(arrow.color, 0.96 * pulse));
                            this.rt
                                .DrawLine(p0, p1, &this.brush, arrow.stroke_width.max(1.5), None);
                            this.rt
                                .DrawLine(p1, v1, &this.brush, arrow.stroke_width.max(1.5), None);
                            this.rt
                                .DrawLine(p1, v2, &this.brush, arrow.stroke_width.max(1.5), None);
                        }
                        GuideItem::Badge(badge) => {
                            let r = badge.radius.max(9.0);
                            let ellipse = D2D1_ELLIPSE {
                                point: Vector2::new(badge.anchor.x, badge.anchor.y),
                                radiusX: r,
                                radiusY: r,
                            };
                            this.brush.SetColor(&d2d_color(badge.bg, 0.95));
                            this.rt.FillEllipse(&ellipse, &this.brush);
                            this.brush.SetColor(&d2d_color(ColorRgba::ACCENT, 0.92 * pulse));
                            this.rt.DrawEllipse(&ellipse, &this.brush, 1.8, None);

                            let mut num_buf = [0u16; 6];
                            let nlen = format_u16_utf16(badge.number, &mut num_buf);
                            this.brush.SetColor(&d2d_color(badge.fg, 0.98));
                            let circ = badge_circle_rect(badge);
                            this.rt.DrawText(
                                &num_buf[..nlen],
                                &this.fmt_badge,
                                &d2d_rect(circ),
                                &this.brush,
                                D2D1_DRAW_TEXT_OPTIONS_CLIP,
                                DWRITE_MEASURING_MODE_NATURAL,
                            );

                            if !badge.label.is_empty() {
                                let lbl = badge.label.as_str();
                                let lw = (16.0 + lbl.chars().count() as f32 * 10.5).clamp(40.0, 180.0);
                                let lr = RectF::new(badge.anchor.x + r + 5.0, badge.anchor.y - 11.0, lw, 22.0);
                                this.brush.SetColor(&d2d_color(badge.bg, 0.90));
                                this.rt.FillRoundedRectangle(&d2d_rrect(lr, 6.0), &this.brush);
                                this.draw_str(
                                    lbl,
                                    &this.fmt_label,
                                    RectF::new(lr.x + 6.0, lr.y, lr.w - 10.0, lr.h),
                                    badge.fg,
                                    0.95,
                                );
                            }
                        }
                    }
                }

                // Bottom hint capsule + subtle remaining-TTL progress hairline
                if !overlay.hint.is_empty() {
                    let hint_str = overlay.hint.as_str();
                    let cap = hint_capsule_rect(screen_w_dp, screen_h_dp, hint_str.chars().count());
                    this.brush.SetColor(&d2d_color(ColorRgba::new(14, 18, 26, 232), 0.96));
                    this.rt.FillRoundedRectangle(&d2d_rrect(cap, 21.0), &this.brush);
                    this.brush.SetColor(&d2d_color(ColorRgba::ACCENT, 0.65 * pulse));
                    this.rt.DrawRoundedRectangle(&d2d_rrect(cap, 21.0), &this.brush, 1.2, None);

                    this.draw_str(
                        hint_str,
                        &this.fmt_hint,
                        RectF::new(cap.x + 16.0, cap.y + 2.0, cap.w - 32.0, cap.h - 6.0),
                        ColorRgba::BADGE_FG,
                        0.98,
                    );

                    if overlay.ttl_ms > 0 {
                        let frac = (overlay.remaining_ms(now_ms) as f32 / overlay.ttl_ms as f32).clamp(0.0, 1.0);
                        let bar_w = (cap.w - 36.0) * frac;
                        if bar_w > 2.0 {
                            let bar = RectF::new(cap.x + 18.0, cap.y + cap.h - 4.5, bar_w, 2.0);
                            this.brush.SetColor(&d2d_color(ColorRgba::ACCENT, 0.85));
                            this.rt.FillRoundedRectangle(&d2d_rrect(bar, 1.0), &this.brush);
                        }
                    }
                }

                this.rt.EndDraw(None, None)
            }
        };

        match draw_once(self) {
            Err(e) if e.code() == windows::Win32::Foundation::D2DERR_RECREATE_TARGET => {
                let (rt, brush) = Self::create_rt(&self.factory)?;
                self.rt = rt;
                self.brush = brush;
                draw_once(self).map_err(|err| err.to_string())
            }
            res => res.map_err(|err| err.to_string()),
        }
    }
}

// ------------------------------------------------------------------ Shared process controller

struct GuideShared {
    state: Mutex<GuideOverlayState>,
    hwnd: AtomicIsize,
    stopping: AtomicBool,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

fn shared() -> &'static GuideShared {
    static S: OnceLock<GuideShared> = OnceLock::new();
    S.get_or_init(|| GuideShared {
        state: Mutex::new(GuideOverlayState::new()),
        hwnd: AtomicIsize::new(0),
        stopping: AtomicBool::new(false),
        thread: Mutex::new(None),
    })
}

#[inline]
pub fn now_ms() -> u64 {
    (monotonic() * 1000.0).round().max(0.0) as u64
}

fn wake_window() {
    let raw = shared().hwnd.load(Ordering::Acquire);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_GUIDE_SYNC, WPARAM(0), LPARAM(0));
        }
    }
}

/// Start the dedicated click-through Direct2D Guide overlay window thread (called from `ui::run`).
pub fn init() {
    let sh = shared();
    sh.stopping.store(false, Ordering::Release);
    let mut guard = sh.thread.lock().unwrap();
    if guard.is_some() {
        return;
    }
    let (tx, rx) = std::sync::mpsc::sync_channel::<()>(1);
    *guard = std::thread::Builder::new()
        .name("skyvox-guide".into())
        .spawn(move || guide_thread_main(tx))
        .ok();
    drop(guard);
    let _ = rx.recv_timeout(std::time::Duration::from_secs(2));
}

/// Destroy the click-through Guide overlay window and release all D2D/GDI resources.
pub fn destroy() {
    let sh = shared();
    sh.stopping.store(true, Ordering::Release);
    sh.state.lock().unwrap().clear();
    let raw = sh.hwnd.swap(0, Ordering::SeqCst);
    if raw != 0 {
        unsafe {
            let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_GUIDE_DESTROY, WPARAM(0), LPARAM(0));
        }
    }
    if let Some(worker) = sh.thread.lock().unwrap().take() {
        let _ = worker.join();
    }
}

pub fn set_overlay(overlay: GuideOverlay) {
    set_overlay_at(overlay, now_ms());
}

pub fn set_overlay_at(overlay: GuideOverlay, ts_ms: u64) {
    shared().state.lock().unwrap().set_overlay(overlay, ts_ms);
    wake_window();
}

pub fn clear() {
    if shared().state.lock().unwrap().clear() {
        wake_window();
    }
}

pub fn tick_expire(ts_ms: u64) -> bool {
    let expired = shared().state.lock().unwrap().tick_expire(ts_ms);
    if expired {
        wake_window();
    }
    expired
}

pub fn on_escape() -> bool {
    let cleared = shared().state.lock().unwrap().on_escape();
    if cleared {
        wake_window();
    }
    cleared
}

pub fn on_foreground_window_changed(active_window_id: &str) -> bool {
    let cleared = shared().state.lock().unwrap().on_window_changed(active_window_id);
    if cleared {
        wake_window();
    }
    cleared
}

pub fn active_snapshot() -> Option<GuideOverlay> {
    shared().state.lock().unwrap().snapshot()
}

pub fn find_badge(number: u16) -> Option<NumberBadge> {
    shared().state.lock().unwrap().find_badge(number).copied()
}

/// Route a `POST /show` `"guide"` JSON payload into the global Guide overlay state.
pub fn apply_show_payload(v: &Value, ts_ms: u64) -> bool {
    let changed = shared().state.lock().unwrap().apply_json(v, ts_ms);
    if changed {
        wake_window();
    }
    changed
}

// ------------------------------------------------------------------ Dedicated render thread

struct GuideThreadState {
    exiting: bool,
    dirty: bool,
}

thread_local! {
    static THREAD_STATE: RefCell<GuideThreadState> = const {
        RefCell::new(GuideThreadState { exiting: false, dirty: true })
    };
}

unsafe extern "system" fn guide_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_GUIDE_SYNC | WM_DISPLAYCHANGE | WM_DPICHANGED => {
            THREAD_STATE.with(|s| s.borrow_mut().dirty = true);
            LRESULT(0)
        }
        WM_GUIDE_DESTROY => {
            THREAD_STATE.with(|s| s.borrow_mut().exiting = true);
            let _ = unsafe { DestroyWindow(hwnd) };
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, w, l) },
    }
}

struct ComGuard(bool);
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

fn guide_thread_main(ready_tx: std::sync::mpsc::SyncSender<()>) {
    let _com = ComGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());
    let (w, h) = pixels();

    let hwnd = unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None).unwrap_or_default().into();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(guide_proc),
            hInstance: instance,
            lpszClassName: w!("SkyVoxGuideOverlay"),
            ..Default::default()
        };
        RegisterClassW(&wc);
        let Ok(h_win) = CreateWindowExW(
            GUIDE_WINDOW_EX_STYLE,
            w!("SkyVoxGuideOverlay"),
            w!("SkyVox Guide"),
            WS_POPUP,
            0,
            0,
            w,
            h,
            None,
            None,
            Some(instance),
            None,
        ) else {
            let _ = ready_tx.send(());
            return;
        };
        let _ = SetWindowDisplayAffinity(h_win, WDA_EXCLUDEFROMCAPTURE);
        let _ = SetPropW(h_win, w!("NonRudeHWND"), Some(windows::Win32::Foundation::HANDLE(1 as *mut _)));
        shared().hwnd.store(h_win.0 as isize, Ordering::Release);
        h_win
    };
    let _ = ready_tx.send(());

    let mut renderer = GuideD2dRenderer::new().ok();
    let mut dib: Option<Dib> = None;
    let mut shown = false;
    let mut last_present = 0.0f64;

    unsafe {
        let mut msg = MSG::default();
        loop {
            let exiting = THREAD_STATE.with(|s| s.borrow().exiting)
                || shared().stopping.load(Ordering::Acquire);
            if exiting {
                break;
            }

            let cur_ms = now_ms();
            let snapshot = {
                let mut st = shared().state.lock().unwrap();
                st.tick_expire(cur_ms);
                st.snapshot()
            };

            if let Some(overlay) = snapshot {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    if msg.message == WM_QUIT {
                        THREAD_STATE.with(|s| s.borrow_mut().exiting = true);
                        break;
                    }
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
                if THREAD_STATE.with(|s| s.borrow().exiting) {
                    break;
                }
                let _ = DwmFlush();
                let now_s = monotonic();
                if now_s - last_present < MIN_FRAME_SECS - 0.00035 {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                    continue;
                }
                last_present = now_s;

                let (pw, ph) = pixels();
                let sc = scale();
                if dib.as_ref().map_or(true, |d| d.w != pw || d.h != ph) {
                    dib = Dib::new(pw, ph).ok();
                    let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, pw, ph, SWP_NOACTIVATE);
                }
                if let (Some(d), Some(ren)) = (dib.as_ref(), renderer.as_mut()) {
                    if ren
                        .paint(d, &overlay, sc, now_ms(), (pw as f64 / sc) as f32, (ph as f64 / sc) as f32)
                        .is_ok()
                    {
                        put(hwnd, d, (0, 0));
                        if !shown {
                            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                            shown = true;
                        }
                    }
                }
            } else {
                if shown {
                    let _ = ShowWindow(hwnd, SW_HIDE);
                    shown = false;
                }
                if GetMessageW(&mut msg, None, 0, 0).0 <= 0 {
                    break;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        if IsWindow(Some(hwnd)).as_bool() {
            let _ = DestroyWindow(hwnd);
        }
    }
    shared().hwnd.store(0, Ordering::Release);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guide_state_handles_show_badge_lookup_expire_escape_and_window_switch() {
        let mut st = GuideOverlayState::new();
        assert!(!st.is_visible());

        let mut ov = GuideOverlay::new(10, "0x00001234", 1_000, 3_000)
            .with_hint("请点击 2 号按钮继续");
        assert!(ov.push_highlight(HighlightBox::new(100.0, 120.0, 90.0, 34.0).with_label("保存")));
        assert!(ov.push_arrow(Arrow::new(PointF::new(40.0, 80.0), PointF::new(100.0, 137.0))));
        assert!(ov.push_badge(NumberBadge::new(2, PointF::new(100.0, 120.0)).with_label("保存")));

        st.set_overlay(ov, 1_000);
        assert!(st.is_visible());
        assert_eq!(st.find_badge(2).unwrap().label.as_str(), "保存");
        assert!(st.find_badge(7).is_none());

        // Not expired yet at t=3999ms
        assert!(!st.tick_expire(3_999));
        assert!(st.is_visible());

        // Automatically clears at t=4000ms
        assert!(st.tick_expire(4_000));
        assert!(!st.is_visible());
        assert!(st.current().is_none());

        // Window switch clears bound overlay immediately
        st.set_overlay(ov, 1_500);
        assert!(!st.on_window_changed("0x00001234"));
        assert!(st.is_visible());
        assert!(st.on_window_changed("0x00009999"));
        assert!(!st.is_visible());

        // Escape clears overlay immediately
        st.set_overlay(ov, 1_500);
        assert!(st.on_escape());
        assert!(!st.is_visible());
    }

    #[test]
    fn guide_geometry_helpers_are_finite_and_bounded() {
        let hl = HighlightBox::new(50.0, 60.0, 120.0, 40.0);
        let p = pulse_intensity(1_500, 1_000);
        assert!((0.62..=1.0).contains(&p));
        let glow = highlight_glow_rect(&hl, p);
        assert!(glow.x < hl.rect.x && glow.w > hl.rect.w && glow.h > hl.rect.h);

        let arrow = Arrow::new(PointF::new(0.0, 0.0), PointF::new(100.0, 0.0));
        let (w1, w2) = arrow_head_wings(&arrow);
        assert!(w1.x < 100.0 && w2.x < 100.0);
        assert!((w1.y + w2.y).abs() < 1e-4);

        // Degenerate zero-length arrow never produces NaN
        let zero = Arrow::new(PointF::new(20.0, 30.0), PointF::new(20.0, 30.0));
        let (z1, z2) = arrow_head_wings(&zero);
        assert_eq!(z1, PointF::new(20.0, 30.0));
        assert_eq!(z2, PointF::new(20.0, 30.0));

        let cap = hint_capsule_rect(1920.0, 1080.0, 12);
        assert!(cap.x > 0.0 && cap.y > 0.0 && cap.x + cap.w <= 1920.0 && cap.y + cap.h <= 1080.0);

        // Click-through window styles strictly enforce transparent + noactivate + topmost
        assert_ne!(GUIDE_WINDOW_EX_STYLE.0 & WS_EX_LAYERED.0, 0);
        assert_ne!(GUIDE_WINDOW_EX_STYLE.0 & WS_EX_TRANSPARENT.0, 0);
        assert_ne!(GUIDE_WINDOW_EX_STYLE.0 & WS_EX_TOPMOST.0, 0);
        assert_ne!(GUIDE_WINDOW_EX_STYLE.0 & WS_EX_NOACTIVATE.0, 0);
    }

    #[test]
    fn guide_d2d_renderer_paints_premultiplied_frame_with_copy_snapshot() {
        let _com = ComGuard(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());
        let mut ren = GuideD2dRenderer::new().expect("Direct2D guide renderer should initialize");
        let dib = Dib::new(640, 360).expect("offscreen DIB");

        let mut ov = GuideOverlay::new(1, "0x0001", 1_000, 5_000).with_hint("点击 2 号完成操作");
        ov.push_highlight(HighlightBox::new(80.0, 60.0, 140.0, 44.0).with_label("确认"));
        ov.push_arrow(Arrow::new(PointF::new(20.0, 30.0), PointF::new(80.0, 82.0)));
        ov.push_badge(NumberBadge::new(2, PointF::new(80.0, 60.0)).with_label("确认"));

        ren.paint(&dib, &ov, 1.0, 1_250, 640.0, 360.0).unwrap();
        let px = dib.pixels();
        assert!(px.chunks_exact(4).any(|p| p[3] > 0), "rendered guide frame must have visible alpha");
        assert!(px.chunks_exact(4).all(|p| p[..3].iter().all(|&c| c <= p[3])), "DIB must stay premultiplied");
    }
}
