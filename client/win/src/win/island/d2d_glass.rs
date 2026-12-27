//! Glass controls share hit rectangles with the island input dispatcher.
use super::d2d::{color, palette_code, rect_f, rrect, D2dSurface};
use super::surface::RenderContext;
use crate::canvas::Rgb;
use crate::hotkey::HotkeyAction;
use crate::island::approval::ApprovalCard;
use crate::island::ascii::{lerp_rgb, rebrand, ShellPalette, BRAND_NAME};
use crate::island::hub::{
    guard_description, hint_for_hit, hotkey_label, shortcut_text, HubHit, HubLayout, HubPage,
    ReasoningLevel, SettingsLayout,
};
use crate::island::tokens::glass::{
    self, ACCENT_AMBER, ACCENT_BLUE, ACCENT_CORAL, ACCENT_CYAN, ACCENT_EMERALD, AURORA_ACTIVE_EMERALD,
    AURORA_BRAND_BLUE, AURORA_SUBSTAGE_INDIGO, AURORA_WARNING_AMBER, HAIRLINE_DIVIDER_ALPHA,
    INK_PRIMARY, INK_PRIMARY_ALPHA, INK_SECONDARY_ALPHA, RADIUS_SM,
};
use crate::island::tokens::{BLACK, SHADOW_LAYERS, WHITE};
use crate::island::{
    button_rects, pulse, stop_button_rects, text_right_edge, truncate_tail, ApprovalLayout, IslandMode, RectF,
    ReplyLayout, UpgradedHit, HEADER_HEIGHT,
};
use crate::lang;
use std::cell::Ref;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Brush, ID2D1PathGeometry, ID2D1RenderTarget, D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
};
use windows::Win32::Graphics::DirectWrite::{
    IDWriteTextFormat, DWRITE_TEXT_ALIGNMENT, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING,
    DWRITE_TEXT_ALIGNMENT_TRAILING,
};
use windows_numerics::Vector2;

macro_rules! glabel {
    ($expr:expr) => {{
        static LABEL: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        LABEL.get_or_init(|| $expr).as_str()
    }};
}

fn strip_brackets(s: &str) -> &str {
    s.trim()
        .strip_prefix('[')
        .and_then(|t| t.strip_suffix(']'))
        .map(str::trim)
        .unwrap_or(s.trim())
}

/// Normalise a straight parameterisation of a quadrant in the L^n norm.
/// The derivative supplies matching tangents on both sides of each cubic join.
fn quadrant(t: f64, n: f64) -> (f64, f64, f64, f64) {
    let (u, v) = (1.0 - t, t);
    let sum = u.powf(n) + v.powf(n);
    let scale = sum.powf(-1.0 / n);
    let slope = scale / sum;
    (u * scale, v * scale, -v.powf(n - 1.0) * slope, u.powf(n - 1.0) * slope)
}

fn make_squircle_geometry(
    factory: &windows::Win32::Graphics::Direct2D::ID2D1Factory,
    r: RectF,
    rad: f64,
) -> Option<ID2D1PathGeometry> {
    if r.w <= 1.0 || r.h <= 1.0 {
        return None;
    }
    const STEPS: usize = 8;
    type Samples = [(f64, f64, f64, f64); STEPS + 1];
    static CAPSULE: std::sync::OnceLock<Samples> = std::sync::OnceLock::new();
    static PANEL: std::sync::OnceLock<Samples> = std::sync::OnceLock::new();
    let limit = r.w.min(r.h) * 0.5;
    let radius = rad.clamp(0.0, limit);
    let n = glass::corner_exponent(radius, limit);
    let cache = if n == glass::PILL_EXPONENT { &CAPSULE } else { &PANEL };
    let samples = cache.get_or_init(|| std::array::from_fn(|i| quadrant(i as f64 / STEPS as f64, n)));
    let (left, right) = (r.x + radius, r.x + r.w - radius);
    let (top, bottom) = (r.y + radius, r.y + r.h - radius);
    unsafe {
        let geom = factory.CreatePathGeometry().ok()?;
        let sink = geom.Open().ok()?;
        for (corner, (cx, cy)) in [(right, bottom), (left, bottom), (left, top), (right, top)]
            .into_iter()
            .enumerate()
        {
            let point = |i: usize, direction: f64| {
                let (x, y, dx, dy) = samples[i];
                let h = direction / (3.0 * STEPS as f64);
                let (x, y) = (x + dx * h, y + dy * h);
                let (x, y) = match corner {
                    0 => (x, y),
                    1 => (-y, x),
                    2 => (-x, -y),
                    _ => (y, -x),
                };
                Vector2::new((cx + x * radius) as f32, (cy + y * radius) as f32)
            };
            if corner == 0 {
                sink.BeginFigure(point(0, 0.0), D2D1_FIGURE_BEGIN_FILLED);
            } else {
                sink.AddLine(point(0, 0.0));
            }
            let curves: [_; STEPS] = std::array::from_fn(|i| D2D1_BEZIER_SEGMENT {
                point1: point(i, 1.0),
                point2: point(i + 1, -1.0),
                point3: point(i + 1, 0.0),
            });
            sink.AddBeziers(&curves);
        }
        sink.EndFigure(D2D1_FIGURE_END_CLOSED);
        sink.Close().ok()?;
        Some(geom)
    }
}

impl D2dSurface {
    pub(super) fn render_glass_shell_into(
        &self,
        rt: &ID2D1RenderTarget,
        cap: RectF,
        online: bool,
        palette: ShellPalette,
        master: f64,
    ) {
        let rad = glass::capsule_radius(cap.h);
        let brush = &self.brush;
        let is_card = cap.h >= 88.0;
        let is_dormant = cap.h <= 14.0;
        let shell_geom = make_squircle_geometry(&self.factory, cap, rad);
        let rr = rrect(cap.x, cap.y, cap.w, cap.h, rad);

        unsafe {
            for (dy, spread, a) in SHADOW_LAYERS {
                let sr = RectF {
                    x: cap.x - spread * 0.75,
                    y: cap.y + dy - spread * 0.20,
                    w: cap.w + spread * 1.50,
                    h: cap.h + spread * 1.15,
                };
                brush.SetColor(&color(BLACK, a * 0.22 * master));
                if let Some(sg) = make_squircle_geometry(&self.factory, sr, rad + spread * 0.50) {
                    rt.FillGeometry(&sg, brush, None);
                } else {
                    rt.FillRoundedRectangle(&rrect(sr.x, sr.y, sr.w, sr.h, rad + spread * 0.50), brush);
                }
            }

            let fill_shell = |b: &ID2D1Brush| {
                if let Some(ref g) = shell_geom {
                    rt.FillGeometry(g, b, None);
                } else {
                    rt.FillRoundedRectangle(&rr, b);
                }
            };

            if is_dormant {
                brush.SetColor(&color((4, 8, 14), 0.44 * master));
                fill_shell(brush.into());
            } else if is_card {
                let feather = &self.glass_feather_card_grad;
                feather.SetStartPoint(Vector2::new(cap.x as f32, cap.y as f32));
                feather.SetEndPoint(Vector2::new(cap.x as f32, (cap.y + cap.h) as f32));
                feather.SetOpacity((if online { 1.0 } else { 0.90 } * master).clamp(0.0, 1.0) as f32);
                fill_shell(feather.into());
            } else {
                let feather = &self.glass_feather_pill_grad;
                feather.SetStartPoint(Vector2::new(cap.x as f32, cap.y as f32));
                feather.SetEndPoint(Vector2::new(cap.x as f32, (cap.y + cap.h) as f32));
                feather.SetOpacity((if online { 1.0 } else { 0.88 } * master).clamp(0.0, 1.0) as f32);
                fill_shell(feather.into());
            }

            if is_card {
                // Offset the two reflected lights so the central reading column stays clear.
                for (slot, x, y, opacity) in [(0, 0.02, 0.63, 0.115), (1, 0.94, 0.89, 0.085)] {
                    let light = self.aurora_brush_for(palette, slot);
                    light.SetCenter(Vector2::new((cap.x + x * cap.w) as f32, (cap.y + y * cap.h) as f32));
                    light.SetRadiusX((cap.w * 0.62) as f32);
                    light.SetRadiusY((cap.h * 0.52) as f32);
                    light.SetOpacity((opacity * master) as f32);
                    fill_shell(light.into());
                }
            }

            // 3. Subtle edge refraction tint for active semantic states (approval/listening only)
            if !is_dormant && online && matches!(palette, ShellPalette::Approval | ShellPalette::Listening) {
                let edge_glow = self.aurora_brush_for(palette, 0);
                edge_glow.SetCenter(Vector2::new(
                    (cap.x + cap.w * 0.5) as f32,
                    (cap.y + cap.h * 0.95) as f32,
                ));
                edge_glow.SetRadiusX((cap.w * 0.58).max(36.0) as f32);
                edge_glow.SetRadiusY((cap.h * 0.36).max(16.0) as f32);
                edge_glow.SetOpacity((if palette == ShellPalette::Approval { 0.16 } else { 0.10 } * master) as f32);
                fill_shell(edge_glow.into());
            }

            // 4. Diagonal Fresnel specular glass rim (top-left bright catchlight -> transparent sides -> bottom-right caustic)
            let rim = &self.glass_diag_rim_grad;
            rim.SetStartPoint(Vector2::new(cap.x as f32, cap.y as f32));
            rim.SetEndPoint(Vector2::new((cap.x + cap.w) as f32, (cap.y + cap.h) as f32));
            rim.SetOpacity(master.clamp(0.0, 1.0) as f32);
            let rim_rect = RectF {
                x: cap.x + 0.6,
                y: cap.y + 0.6,
                w: (cap.w - 1.2).max(1.0),
                h: (cap.h - 1.2).max(1.0),
            };
            if let Some(rg) = make_squircle_geometry(&self.factory, rim_rect, glass::concentric_radius(rad, 0.6)) {
                rt.DrawGeometry(&rg, rim, 0.85, None);
            }

            if !is_dormant && cap.w >= 48.0 && cap.h >= 24.0 {
                let inner_rect = RectF {
                    x: cap.x + 2.2,
                    y: cap.y + 2.2,
                    w: (cap.w - 4.4).max(1.0),
                    h: (cap.h - 4.4).max(1.0),
                };
                let refr = &self.glass_inner_refract_grad;
                refr.SetStartPoint(Vector2::new(cap.x as f32, cap.y as f32));
                refr.SetEndPoint(Vector2::new((cap.x + cap.w) as f32, (cap.y + cap.h) as f32));
                refr.SetOpacity(master.clamp(0.0, 1.0) as f32);
                if let Some(ig) = make_squircle_geometry(&self.factory, inner_rect, glass::concentric_radius(rad, 2.2))
                {
                    rt.DrawGeometry(&ig, refr, 1.6, None);
                }
            }

            brush.SetColor(&color(BLACK, 0.16 * master));
            if let Some(ref g) = shell_geom {
                rt.DrawGeometry(g, brush, 0.55, None);
            }
        }
    }

    pub(super) fn paint_glass_ocean(&self, cap: RectF, ctx: &RenderContext<'_>) {
        if cap.h < 22.0 || cap.w < 64.0 || ctx.master_alpha <= 0.004 {
            return;
        }
        let mut ocean = self.ocean.borrow_mut();
        if !ocean.prepare(cap.w, cap.h, ctx.phase, ctx.reduced_motion) {
            return;
        }
        let rad = glass::capsule_radius(cap.h);
        let fmt = if cap.h >= 190.0 {
            &self.glass_ocean_fmt
        } else {
            &self.glass_ocean_pill_fmt
        };
        let mut glyph_buf = [0u16; 2];
        ocean.visit(cap, rad, ctx.master_alpha, |item| match item {
            crate::island::ocean::OceanDraw::Rect { rect: r, rgb, alpha: a } => unsafe {
                self.brush.SetColor(&color(rgb, a));
                self.rt.FillRectangle(&rect_f(r.x, r.y, r.w, r.h), &self.brush);
            },
            crate::island::ocean::OceanDraw::Glyph { ch, rect: r, rgb, alpha: a } => {
                let slice = ch.encode_utf16(&mut glyph_buf);
                unsafe {
                    self.brush.SetColor(&color(rgb, a));
                    self.rt.DrawText(
                        slice,
                        fmt,
                        &rect_f(r.x - 1.5, r.y - 1.5, r.w + 3.0, r.h + 3.0),
                        &self.brush,
                        windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE,
                        windows::Win32::Graphics::DirectWrite::DWRITE_MEASURING_MODE_NATURAL,
                    );
                }
            }
        });
    }

    fn icon_line(&self, from: (f64, f64), to: (f64, f64), ink: Rgb, a: f64) {
        self.set_color(ink, a);
        unsafe {
            self.rt.DrawLine(
                Vector2::new(from.0 as f32, from.1 as f32),
                Vector2::new(to.0 as f32, to.1 as f32),
                &self.brush,
                1.65,
                None,
            );
        }
    }

    fn close_icon(&self, r: RectF, a: f64) {
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        for d in [-4.6, 4.6] {
            self.icon_line((x - 4.6, y - d), (x + 4.6, y + d), WHITE, a);
        }
    }

    fn draw_glass_text(
        &self,
        text: &str,
        fmt: &IDWriteTextFormat,
        r: RectF,
        rgb: Rgb,
        alpha: f64,
        align: DWRITE_TEXT_ALIGNMENT,
    ) {
        if text.is_empty() || alpha <= 0.005 || r.w <= 1.0 || r.h <= 1.0 {
            return;
        }
        self.draw_text(text, fmt, r, rgb, alpha, align);
    }

    fn paint_liquid_pill(&self, r: RectF, tint_rgb: Rgb, alpha: f64, master: f64) {
        if alpha <= 0.002 || r.w <= 1.0 || r.h <= 1.0 {
            return;
        }
        let rad = r.h * 0.5;
        self.fill_rr(r, rad, tint_rgb, alpha * master);
        unsafe {
            let bead = &self.glass_bead_grad;
            bead.SetStartPoint(Vector2::new(r.x as f32, r.y as f32));
            bead.SetEndPoint(Vector2::new(r.x as f32, (r.y + r.h) as f32));
            bead.SetOpacity((0.45 * master).clamp(0.0, 1.0) as f32);
            self.rt.FillRoundedRectangle(&rrect(r.x, r.y, r.w, r.h, rad), bead);
        }
    }

    fn paint_liquid_circle(&self, r: RectF, tint_rgb: Rgb, alpha: f64, master: f64) {
        if alpha <= 0.002 {
            return;
        }
        self.paint_liquid_pill(r, tint_rgb, alpha, master);
    }

    /// Luminous status orb with crisp specular highlight.
    fn paint_liquid_orb(&self, cx: f64, cy: f64, core: Rgb, halo: Rgb, master: f64) {
        self.fill_circle(cx, cy, 6.8, halo, 0.22 * master);
        self.fill_circle(cx, cy, 3.2, core, 0.98 * master);
        self.fill_circle(cx - 0.9, cy - 0.9, 1.05, WHITE, 0.88 * master);
    }

    fn paint_lensing_ring(&self, cx: f64, cy: f64, radius: f64, phase: f64, accent: Rgb, reduced: bool, master: f64) {
        self.fill_circle(cx, cy, radius * 0.70, accent, 0.14 * master);
        let base_ang = if reduced { 0.4 } else { phase * 3.2 };
        let steps = 12usize;
        for i in 0..steps {
            let frac = i as f64 / steps as f64;
            let ang = base_ang - frac * std::f64::consts::TAU * 0.78;
            let tail = (1.0 - frac).powf(1.65);
            let px = cx + (radius * 0.62) * ang.cos();
            let py = cy + (radius * 0.62) * ang.sin();
            let dot_r = 0.75 + 1.55 * tail;
            let rgb = lerp_rgb(accent, WHITE, tail * 0.65);
            self.fill_circle(px, py, dot_r, rgb, (0.16 + 0.82 * tail) * master);
        }
        let lx = cx + (radius * 0.62) * base_ang.cos();
        let ly = cy + (radius * 0.62) * base_ang.sin();
        self.fill_circle(lx, ly, 3.4, accent, 0.34 * master);
        self.fill_circle(lx, ly, 1.8, WHITE, 0.96 * master);
    }

    /// Restrained prism light sweep inside the capsule during Thinking.
    fn paint_glass_thinking_shimmer(&self, cap: RectF, phase: f64, master: f64) {
        const CYCLE_SECS: f64 = 3.4;
        const SWEEP_SECS: f64 = 2.0;
        let t = phase.rem_euclid(CYCLE_SECS);
        if t > SWEEP_SECS || cap.w <= 8.0 || cap.h <= 4.0 {
            return;
        }
        let u = (t / SWEEP_SECS).clamp(0.0, 1.0);
        let eased = u * u * (3.0 - 2.0 * u);
        let env = (u * std::f64::consts::PI).sin().powf(0.5);
        let peak = 0.16 * env * master;
        if peak <= 0.002 {
            return;
        }
        let band_w = (cap.w * 0.46).clamp(110.0, 200.0);
        let cx = (cap.x - band_w * 0.5) + eased * (cap.w + band_w);
        let rad = glass::capsule_radius(cap.h);
        unsafe {
            self.glass_shimmer_grad
                .SetStartPoint(Vector2::new((cx - band_w * 0.5) as f32, cap.y as f32));
            self.glass_shimmer_grad
                .SetEndPoint(Vector2::new((cx + band_w * 0.5) as f32, (cap.y + cap.h * 0.5) as f32));
            self.glass_shimmer_grad.SetOpacity(peak.clamp(0.0, 1.0) as f32);
            self.rt
                .FillRoundedRectangle(&rrect(cap.x, cap.y, cap.w, cap.h, rad), &self.glass_shimmer_grad);
        }
    }

    fn paint_glass_stop_button(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let (vis, _) = stop_button_rects(cap.w, cap.h);
        let r = RectF {
            x: cap.x + vis.x,
            y: cap.y + vis.y,
            w: vis.w,
            h: vis.h,
        };
        let is_hover = ctx.hovered == UpgradedHit::Stop;
        let is_press = ctx.pressed == UpgradedHit::Stop;
        let bg_a = if is_press {
            0.42
        } else if is_hover {
            0.30
        } else {
            0.18
        };
        self.paint_liquid_circle(r, ACCENT_CORAL, bg_a, ctx.master_alpha);
        let sq = 9.5;
        self.fill_rr(
            RectF {
                x: r.x + (r.w - sq) * 0.5,
                y: r.y + (r.h - sq) * 0.5,
                w: sq,
                h: sq,
            },
            2.2,
            if is_hover || is_press { WHITE } else { ACCENT_CORAL },
            0.98 * ctx.master_alpha,
        );
    }

    fn paint_glass_compact_buttons(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let rects = button_rects(cap.w, cap.h, false);
        let master = ctx.master_alpha;

        {
            let r = RectF {
                x: cap.x + rects.mic.x,
                y: cap.y + rects.mic.y,
                w: rects.mic.w,
                h: rects.mic.h,
            };
            let is_hover = ctx.hovered == UpgradedHit::Mic;
            let is_press = ctx.pressed == UpgradedHit::Mic;
            let listening = ctx.hub_snap.listening;
            let always = ctx.hub_snap.always;
            if listening {
                self.paint_liquid_circle(
                    r,
                    ACCENT_AMBER,
                    if is_press {
                        0.36
                    } else if is_hover {
                        0.28
                    } else {
                        0.18
                    },
                    master,
                );
            } else if always {
                self.paint_liquid_circle(
                    r,
                    ACCENT_EMERALD,
                    if is_press {
                        0.30
                    } else if is_hover {
                        0.22
                    } else {
                        0.14
                    },
                    master,
                );
            } else if is_hover || is_press {
                self.paint_liquid_circle(r, WHITE, if is_press { 0.22 } else { 0.14 }, master);
            }
            let cx = r.x + r.w * 0.5;
            let cy = r.y + r.h * 0.5;
            let ink = if listening {
                ACCENT_AMBER
            } else if always {
                ACCENT_EMERALD
            } else {
                WHITE
            };
            self.fill_rr(
                RectF {
                    x: cx - 2.8,
                    y: cy - 7.2,
                    w: 5.6,
                    h: 9.5,
                },
                2.8,
                ink,
                master,
            );
            let mut prev = (cx - 5.3, cy - 0.6);
            for i in 1..=12 {
                let t = std::f64::consts::PI * i as f64 / 12.0;
                let next = (cx - 5.3 * t.cos(), cy - 0.6 + 5.3 * t.sin());
                self.icon_line(prev, next, ink, master);
                prev = next;
            }
            self.icon_line((cx, cy + 4.4), (cx, cy + 7.5), ink, master);
        }

        {
            let r = RectF {
                x: cap.x + rects.menu.x,
                y: cap.y + rects.menu.y,
                w: rects.menu.w,
                h: rects.menu.h,
            };
            let is_hover = ctx.hovered == UpgradedHit::Menu;
            let is_press = ctx.pressed == UpgradedHit::Menu;
            if is_hover || is_press {
                self.paint_liquid_circle(r, WHITE, if is_press { 0.22 } else { 0.14 }, master);
            }
            let cy = r.y + r.h * 0.5;
            let cx = r.x + r.w * 0.5;
            let dot_a = (if is_hover || is_press { 0.98 } else { 0.86 }) * master;
            for dx in [-4.5, 0.0, 4.5] {
                self.fill_circle(cx + dx, cy, 1.4, WHITE, dot_a);
            }
        }
    }

    fn paint_glass_toggle(&self, r: RectF, on: bool, master: f64) {
        let track_h = 20.0_f64.min(r.h);
        let track_w = 36.0_f64.min(r.w);
        let tr = RectF {
            x: r.x + r.w - track_w,
            y: r.y + (r.h - track_h) * 0.5,
            w: track_w,
            h: track_h,
        };
        if on {
            self.paint_liquid_pill(tr, ACCENT_EMERALD, 0.52, master);
        } else {
            self.fill_rr(tr, track_h * 0.5, WHITE, 0.16 * master);
        }
        let knob_d = track_h - 4.0;
        let knob_x = if on { tr.x + tr.w - knob_d - 2.0 } else { tr.x + 2.0 };
        let knob_cy = tr.y + tr.h * 0.5;
        let knob_cx = knob_x + knob_d * 0.5;
        self.fill_circle(knob_cx, knob_cy + 0.6, knob_d * 0.5, BLACK, 0.28 * master);
        self.fill_circle(knob_cx, knob_cy, knob_d * 0.5, WHITE, 0.98 * master);
    }

    fn paint_glass_segment_item(&self, r: RectF, selected: bool, hovered: bool, master: f64) {
        if selected {
            let w = (r.w * 0.34).clamp(16.0, 27.0);
            self.fill_rr(
                RectF {
                    x: r.x + (r.w - w) * 0.5,
                    y: r.y + r.h - 2.0,
                    w,
                    h: 2.0,
                },
                1.0,
                WHITE,
                0.90 * master,
            );
        } else if hovered {
            self.fill_rr(r, r.h * 0.5, WHITE, 0.08 * master);
        }
    }

    pub(super) fn paint_glass_mode(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let master = ctx.master_alpha;
        let p = if ctx.reduced_motion { 0.5 } else { pulse(ctx.phase) };
        let text_a = master * ctx.text_fade_in.clamp(0.42, 1.0);
        let bar_h = if cap.h > 48.0 { HEADER_HEIGHT } else { cap.h };
        let bar_cy = cap.y + bar_h * 0.5;

        match ctx.mode {
            IslandMode::Dormant { connected, always } => {
                let col = if !connected {
                    WHITE
                } else if *always {
                    ACCENT_EMERALD
                } else {
                    ACCENT_CYAN
                };
                let bar_w = (cap.w * (0.34 + 0.12 * p)).clamp(14.0, cap.w - 14.0);
                let cx = cap.x + cap.w * 0.5;
                let cy = cap.y + cap.h * 0.5;
                self.fill_rr(
                    RectF {
                        x: cx - bar_w * 0.5,
                        y: cy - 1.5,
                        w: bar_w,
                        h: 3.0,
                    },
                    1.5,
                    col,
                    (if *connected { 0.56 + 0.34 * p } else { 0.34 }) * master,
                );
                if *connected {
                    self.fill_circle(cx, cy, 1.8, WHITE, 0.92 * master);
                }
            }
            IslandMode::Idle { connected } => {
                if *connected {
                    self.paint_liquid_orb(
                        cap.x + 17.0,
                        bar_cy,
                        ACCENT_CYAN,
                        ACCENT_BLUE,
                        (0.80 + 0.20 * p) * master,
                    );
                } else {
                    self.fill_circle(cap.x + 17.0, bar_cy, 3.0, WHITE, 0.50 * master);
                }
                self.paint_glass_compact_buttons(cap, ctx);
                let avail = (text_right_edge(cap.w, cap.h, false) - 29.0).max(20.0);
                let label = if ctx.hover_hint {
                    glabel!(lang::tr("Click for hub", &[]))
                } else if *connected {
                    BRAND_NAME
                } else {
                    glabel!(format!("{BRAND_NAME} · {}", lang::tr("Offline", &[])))
                };
                self.draw_glass_text(
                    label,
                    &self.glass_body,
                    RectF {
                        x: cap.x + 29.0,
                        y: cap.y,
                        w: avail,
                        h: bar_h,
                    },
                    INK_PRIMARY,
                    if *connected {
                        INK_PRIMARY_ALPHA * text_a
                    } else {
                        INK_SECONDARY_ALPHA * text_a
                    },
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }
            IslandMode::AlwaysListening { connected } => {
                if *connected {
                    self.paint_liquid_orb(cap.x + 17.0, bar_cy, ACCENT_EMERALD, ACCENT_CYAN, master);
                    if !ctx.hover_hint && lang::code() == "zh" && cap.w >= 205.0 {
                        let wx = cap.x + 98.0;
                        let heights = [4.0, 8.5, 12.0, 7.5, 4.5];
                        for (i, base_h) in heights.into_iter().enumerate() {
                            let wave = if ctx.reduced_motion {
                                0.72
                            } else {
                                0.55 + 0.45 * ((ctx.phase * 3.4 + i as f64 * 0.9).sin() * 0.5 + 0.5)
                            };
                            let h = (base_h * wave).max(3.0);
                            self.fill_rr(
                                RectF {
                                    x: wx + i as f64 * 5.2,
                                    y: bar_cy - h * 0.5,
                                    w: 2.6,
                                    h,
                                },
                                1.3,
                                lerp_rgb(ACCENT_EMERALD, ACCENT_CYAN, i as f64 / 4.0),
                                0.90 * master,
                            );
                        }
                    }
                } else {
                    self.fill_circle(cap.x + 17.0, bar_cy, 3.0, WHITE, 0.50 * master);
                }
                self.paint_glass_compact_buttons(cap, ctx);
                let avail = (text_right_edge(cap.w, cap.h, false) - 29.0).max(20.0);
                let label = if ctx.hover_hint {
                    glabel!(lang::tr("Click for hub", &[]))
                } else if *connected {
                    glabel!(lang::tr("Always listening", &[]))
                } else {
                    glabel!(format!("{BRAND_NAME} · {}", lang::tr("Offline", &[])))
                };
                self.draw_glass_text(
                    label,
                    &self.glass_label,
                    RectF {
                        x: cap.x + 29.0,
                        y: cap.y,
                        w: avail,
                        h: bar_h,
                    },
                    INK_PRIMARY,
                    if *connected {
                        INK_PRIMARY_ALPHA * text_a
                    } else {
                        INK_SECONDARY_ALPHA * text_a
                    },
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }
            IslandMode::Listening {
                text,
                connected,
                elapsed_secs,
                ..
            } => {
                let start_x = cap.x + 16.0;
                let col_pitch = 6.2;
                let bar_w = 3.2;
                let max_h = (bar_h - 14.0).clamp(14.0, 26.0);
                for (i, &lvl_raw) in ctx.wave_bars.iter().enumerate() {
                    let lvl = if lvl_raw.is_finite() {
                        lvl_raw.clamp(0.0, 1.0)
                    } else {
                        0.15
                    };
                    let shimmer = if ctx.reduced_motion {
                        0.0
                    } else {
                        ((ctx.phase * 5.0 + i as f64 * 0.7).sin() * 0.08).max(0.0)
                    };
                    let h = (4.0 + (lvl + shimmer).min(1.0) * (max_h - 4.0)).clamp(4.0, max_h);
                    let t = i as f64 / (ctx.wave_bars.len().saturating_sub(1).max(1)) as f64;
                    let col = if !connected {
                        ACCENT_AMBER
                    } else if lvl > 0.78 {
                        lerp_rgb(ACCENT_CYAN, WHITE, 0.42)
                    } else {
                        lerp_rgb(ACCENT_EMERALD, ACCENT_CYAN, t)
                    };
                    self.fill_rr(
                        RectF {
                            x: start_x + i as f64 * col_pitch,
                            y: bar_cy - h * 0.5,
                            w: bar_w,
                            h,
                        },
                        bar_w * 0.5,
                        col,
                        (0.76 + 0.24 * lvl) * master,
                    );
                }

                self.paint_glass_compact_buttons(cap, ctx);
                let text_x = start_x + ctx.wave_bars.len() as f64 * col_pitch + 12.0;
                let right_edge = cap.x + text_right_edge(cap.w, cap.h, false);
                let avail = (right_edge - text_x).max(24.0);
                if text.is_empty() {
                    let secs = *elapsed_secs as u64;
                    let mut counter = self.counter.borrow_mut();
                    let timer_str = counter.get("time", secs as usize, || format!("{}:{:02}", secs / 60, secs % 60));
                    self.draw_glass_text(
                        glabel!(lang::tr("Listening…", &[])),
                        &self.glass_body,
                        RectF {
                            x: text_x,
                            y: cap.y,
                            w: (avail - 46.0).max(20.0),
                            h: bar_h,
                        },
                        INK_PRIMARY,
                        INK_PRIMARY_ALPHA * text_a,
                        DWRITE_TEXT_ALIGNMENT_LEADING,
                    );
                    self.draw_glass_text(
                        timer_str,
                        &self.glass_key,
                        RectF {
                            x: right_edge - 44.0,
                            y: cap.y,
                            w: 44.0,
                            h: bar_h,
                        },
                        ACCENT_AMBER,
                        0.96 * master,
                        DWRITE_TEXT_ALIGNMENT_TRAILING,
                    );
                } else {
                    self.paint_caption(
                        text,
                        ctx,
                        RectF {
                            x: text_x,
                            y: cap.y,
                            w: avail,
                            h: bar_h,
                        },
                    );
                }
            }
            IslandMode::Thinking { text, meta } => {
                if !ctx.reduced_motion {
                    self.paint_glass_thinking_shimmer(cap, ctx.phase, master);
                }
                self.paint_lensing_ring(
                    cap.x + 22.0,
                    bar_cy,
                    12.5,
                    ctx.phase,
                    ACCENT_CYAN,
                    ctx.reduced_motion,
                    master,
                );
                self.paint_glass_stop_button(cap, ctx);

                let (stop_vis, _) = stop_button_rects(cap.w, cap.h);
                let mut right_cursor = cap.x + stop_vis.x - 8.0;

                if meta.step > 0 {
                    let mut counter = self.counter.borrow_mut();
                    let step_label = counter.get("step", meta.step, || format!("#{}", meta.step));
                    let bw = 28.0;
                    right_cursor -= bw;
                    self.draw_glass_text(
                        step_label,
                        &self.glass_key,
                        RectF {
                            x: right_cursor,
                            y: cap.y,
                            w: bw,
                            h: bar_h,
                        },
                        INK_PRIMARY,
                        0.72 * master,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );
                    right_cursor -= 4.0;
                }
                if meta.fast {
                    let bw = 48.0;
                    right_cursor -= bw;
                    self.draw_glass_text(
                        if lang::code() == "zh" { "快速" } else { "Fast" },
                        &self.glass_label,
                        RectF {
                            x: right_cursor,
                            y: cap.y,
                            w: bw,
                            h: bar_h,
                        },
                        ACCENT_AMBER,
                        master,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );
                    right_cursor -= 4.0;
                }
                if !meta.effort.is_empty() {
                    let mut effort = self.effort.borrow_mut();
                    let lvl = effort.get(&meta.effort, 0, || ReasoningLevel::parse(&meta.effort).short_label());
                    let bw = 38.0;
                    right_cursor -= bw;
                    self.draw_glass_text(
                        lvl,
                        &self.glass_label,
                        RectF {
                            x: right_cursor,
                            y: cap.y,
                            w: bw,
                            h: bar_h,
                        },
                        ACCENT_CYAN,
                        0.90 * master,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );
                    right_cursor -= 4.0;
                }

                let text_x = cap.x + 40.0;
                let avail = (right_cursor - text_x).max(24.0);
                let mut status = self.status.borrow_mut();
                let label = status.get(text, 0, || {
                    if text.is_empty() {
                        lang::tr("Thinking", &[])
                    } else {
                        rebrand(text)
                    }
                });
                self.draw_glass_text(
                    label,
                    &self.glass_body,
                    RectF {
                        x: text_x,
                        y: cap.y,
                        w: avail,
                        h: bar_h,
                    },
                    INK_PRIMARY,
                    INK_PRIMARY_ALPHA * text_a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }
            IslandMode::Working { text, acting, step } => {
                let is_done = !*acting && (text == glabel!(lang::tr("Done", &[])) || text == "Done");
                if *acting {
                    self.paint_lensing_ring(
                        cap.x + 22.0,
                        bar_cy,
                        12.5,
                        ctx.phase * 1.25,
                        ACCENT_BLUE,
                        ctx.reduced_motion,
                        master,
                    );
                } else {
                    self.paint_liquid_orb(
                        cap.x + 18.0,
                        bar_cy,
                        if is_done { ACCENT_EMERALD } else { ACCENT_AMBER },
                        if is_done { ACCENT_CYAN } else { ACCENT_AMBER },
                        (0.80 + 0.20 * p) * master,
                    );
                }

                let mut right_cursor = if *acting {
                    self.paint_glass_stop_button(cap, ctx);
                    let (stop_vis, _) = stop_button_rects(cap.w, cap.h);
                    cap.x + stop_vis.x - 8.0
                } else {
                    self.paint_glass_compact_buttons(cap, ctx);
                    cap.x + text_right_edge(cap.w, cap.h, false)
                };

                if *acting && *step > 0 {
                    let mut counter = self.counter.borrow_mut();
                    let step_label = counter.get("step", *step, || format!("#{}", step));
                    let bw = 30.0;
                    right_cursor -= bw;
                    self.draw_glass_text(
                        step_label,
                        &self.glass_key,
                        RectF {
                            x: right_cursor,
                            y: cap.y,
                            w: bw,
                            h: bar_h,
                        },
                        INK_PRIMARY,
                        0.72 * master,
                        DWRITE_TEXT_ALIGNMENT_CENTER,
                    );
                    right_cursor -= 4.0;
                }

                let text_x = if *acting { cap.x + 40.0 } else { cap.x + 32.0 };
                let avail = (right_cursor - text_x).max(24.0);
                let max_u = (avail / 6.8).floor().max(4.0) as usize;
                let mut status = self.status.borrow_mut();
                let label = status.get(text, usize::MAX - max_u, || {
                    let full = if text.is_empty() {
                        lang::tr("Working…", &[])
                    } else {
                        rebrand(text)
                    };
                    truncate_tail(&full, max_u)
                });
                self.draw_glass_text(
                    label,
                    &self.glass_body,
                    RectF {
                        x: text_x,
                        y: cap.y,
                        w: avail,
                        h: bar_h,
                    },
                    INK_PRIMARY,
                    INK_PRIMARY_ALPHA * text_a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }
            IslandMode::Approving {
                card,
                armed,
                hold_progress,
            } => {
                self.paint_glass_approval(cap, card, *armed, *hold_progress, ctx);
            }
            IslandMode::Replying {
                status,
                preview_lines,
                all_lines,
                alpha,
                final_progress,
                expanded,
                scroll_y,
                copied,
                show_stop,
                ..
            } => {
                self.paint_glass_reply(
                    cap,
                    status,
                    preview_lines,
                    all_lines,
                    *alpha,
                    *final_progress,
                    *expanded,
                    *scroll_y,
                    *copied,
                    *show_stop,
                    ctx,
                );
            }
            IslandMode::Hub => {
                self.paint_glass_hub(cap, ctx);
            }
        }
    }

    fn paint_glass_approval(
        &self,
        cap: RectF,
        card: &ApprovalCard,
        armed: bool,
        hold_progress: f64,
        ctx: &RenderContext<'_>,
    ) {
        let master = ctx.master_alpha;
        let pad = 18.0;
        let inner_w = cap.w - pad * 2.0;

        let mut cached = self.approval_labels.borrow_mut();
        if cached.as_ref().is_some_and(|(old, ..)| !old.same_request(card)) {
            *cached = None;
        }
        let (_, badge, detail, verb) = cached.get_or_insert_with(|| {
            (
                card.clone(),
                card.kind.badge_label().to_string(),
                card.detail_line(),
                card.kind.confirm_verb().to_string(),
            )
        });
        let clean_badge = badge.trim_start_matches("::").trim();
        let clean_verb = strip_brackets(verb);

        let intensity = if ctx.reduced_motion {
            1.0
        } else {
            0.8 + 0.2 * pulse(ctx.phase * 1.4)
        };
        self.paint_liquid_orb(
            cap.x + pad + 4.0,
            cap.y + 22.0,
            ACCENT_AMBER,
            ACCENT_AMBER,
            master * intensity,
        );
        self.draw_glass_text(
            clean_badge,
            &self.glass_title,
            RectF {
                x: cap.x + pad + 18.0,
                y: cap.y + 10.0,
                w: inner_w - 18.0,
                h: 24.0,
            },
            ACCENT_AMBER,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let why_text = if card.why.is_empty() {
            glabel!(lang::tr("Confirm this action before continuing", &[]))
        } else {
            &card.why
        };
        self.draw_glass_text(
            why_text,
            &self.glass_wrap,
            RectF {
                x: cap.x + pad,
                y: cap.y + 42.0,
                w: inner_w,
                h: (cap.h - 42.0 - if detail.is_empty() { 54.0 } else { 82.0 }).max(1.0),
            },
            INK_PRIMARY,
            INK_PRIMARY_ALPHA * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        if !detail.is_empty() {
            self.draw_glass_text(
                detail,
                &self.glass_key,
                RectF {
                    x: cap.x + pad,
                    y: cap.y + cap.h - 80.0,
                    w: inner_w,
                    h: 22.0,
                },
                INK_PRIMARY,
                0.78 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }

        let layout = ApprovalLayout::for_skin(cap.w, cap.h, ctx.hub_snap.skin);
        let arm_alpha = if armed { 1.0 } else { 0.45 };

        let deny_r = RectF {
            x: cap.x + layout.deny.x,
            y: cap.y + layout.deny.y,
            w: layout.deny.w,
            h: layout.deny.h,
        };
        let deny_hot = ctx.hovered == UpgradedHit::ApproveDeny || ctx.pressed == UpgradedHit::ApproveDeny;
        if deny_hot {
            self.paint_liquid_pill(
                deny_r,
                WHITE,
                if ctx.pressed == UpgradedHit::ApproveDeny {
                    0.20
                } else {
                    0.12
                },
                master * arm_alpha,
            );
        }
        self.draw_glass_text(
            glabel!(lang::tr("Deny", &[])),
            &self.glass_body,
            deny_r,
            INK_PRIMARY,
            (if deny_hot { 0.98 } else { 0.80 }) * master * arm_alpha,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let confirm_r = RectF {
            x: cap.x + layout.confirm.x,
            y: cap.y + layout.confirm.y,
            w: layout.confirm.w,
            h: layout.confirm.h,
        };
        let destructive = card.requires_hold();
        let confirm_hover = ctx.hovered == UpgradedHit::ApproveConfirm;
        if !destructive {
            self.paint_liquid_pill(
                confirm_r,
                ACCENT_EMERALD,
                if confirm_hover { 0.28 } else { 0.10 },
                master * arm_alpha,
            );
        } else {
            self.paint_liquid_pill(
                confirm_r,
                ACCENT_CORAL,
                if confirm_hover { 0.24 } else { 0.075 },
                master * arm_alpha,
            );
            if hold_progress > 0.005 {
                let p = hold_progress.clamp(0.0, 1.0);
                let w = (confirm_r.w - 32.0).max(1.0);
                self.fill_rr(
                    RectF {
                        x: confirm_r.x + 16.0,
                        y: confirm_r.y + confirm_r.h - 3.0,
                        w: w * p,
                        h: 2.0,
                    },
                    1.0,
                    ACCENT_CORAL,
                    master,
                );
            }
        }
        self.draw_glass_text(
            clean_verb,
            &self.glass_body,
            confirm_r,
            INK_PRIMARY,
            0.98 * master * arm_alpha,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_glass_reply(
        &self,
        cap: RectF,
        status: &str,
        preview_lines: &[String],
        all_lines: &[String],
        alpha: f64,
        final_progress: Option<f64>,
        expanded: bool,
        scroll_y: f64,
        copied: bool,
        show_stop: bool,
        ctx: &RenderContext<'_>,
    ) {
        let master = ctx.master_alpha * alpha.clamp(0.0, 1.0);
        let pad = 18.0;
        let header_cy = cap.y + HEADER_HEIGHT * 0.5;

        let done = !show_stop && (status == "Done" || status == glabel!(lang::tr("Done", &[])));
        self.paint_liquid_orb(
            cap.x + pad + 4.0,
            header_cy,
            if show_stop { ACCENT_CYAN } else { ACCENT_EMERALD },
            if show_stop { ACCENT_BLUE } else { ACCENT_EMERALD },
            master,
        );
        let mut cached = self.status.borrow_mut();
        let title_raw = cached.get(status, 2, || {
            if status.is_empty() {
                BRAND_NAME.to_string()
            } else {
                rebrand(status)
            }
        });
        let title = title_raw.trim_start_matches("::").trim();
        self.draw_glass_text(
            title,
            &self.glass_body,
            RectF {
                x: cap.x + pad + 18.0,
                y: cap.y,
                w: (cap.w - pad * 2.0 - if show_stop { 132.0 } else { 94.0 }).max(40.0),
                h: HEADER_HEIGHT,
            },
            if done { ACCENT_EMERALD } else { INK_PRIMARY },
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let layout = ReplyLayout::compute(cap.w, cap.h, preview_lines.len(), all_lines.len(), expanded);

        let copy_r = RectF {
            x: cap.x + layout.copy_rect(show_stop).x,
            y: cap.y + layout.copy.y,
            w: layout.copy.w,
            h: layout.copy.h,
        };
        let copy_hover = ctx.hovered == UpgradedHit::ReplyCopy;
        if copied {
            self.paint_liquid_pill(copy_r, ACCENT_EMERALD, 0.22, master);
        } else if copy_hover {
            self.paint_liquid_pill(copy_r, WHITE, 0.14, master);
        }
        let copy_label = if copied {
            glabel!(format!("✓ {}", lang::tr("Copied", &[])))
        } else {
            glabel!(lang::tr("Copy", &[]))
        };
        self.draw_glass_text(
            copy_label,
            &self.glass_label,
            copy_r,
            if copied { ACCENT_EMERALD } else { INK_PRIMARY },
            (if copy_hover || copied { 0.98 } else { 0.78 }) * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        if show_stop {
            self.paint_glass_stop_button(cap, ctx);
        }

        let vp = RectF {
            x: cap.x + layout.body_viewport.x,
            y: cap.y + layout.body_viewport.y,
            w: layout.body_viewport.w,
            h: layout.body_viewport.h,
        };
        let lines = if expanded { all_lines } else { preview_lines };
        unsafe {
            self.rt
                .PushAxisAlignedClip(&rect_f(vp.x, vp.y, vp.w, vp.h), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }
        let offset = if expanded {
            scroll_y.clamp(0.0, layout.max_scroll)
        } else {
            0.0
        };
        for (idx, line) in lines.iter().enumerate() {
            let ly = vp.y + idx as f64 * 20.0 - offset;
            if ly + 20.0 < vp.y || ly > vp.y + vp.h {
                continue;
            }
            self.draw_glass_text(
                line,
                &self.glass_body,
                RectF {
                    x: vp.x,
                    y: ly,
                    w: vp.w - 6.0,
                    h: 20.0,
                },
                INK_PRIMARY,
                INK_PRIMARY_ALPHA * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }
        if expanded && layout.max_scroll > 1.0 {
            let total_h = (lines.len() as f64 * 20.0).max(vp.h);
            let thumb_h = (vp.h * (vp.h / total_h)).max(24.0);
            let ratio = offset / layout.max_scroll;
            let thumb_y = vp.y + ratio * (vp.h - thumb_h);
            self.fill_rr(
                RectF {
                    x: vp.x + vp.w - 3.0,
                    y: thumb_y,
                    w: 3.0,
                    h: thumb_h,
                },
                1.5,
                WHITE,
                0.48 * master,
            );
        }
        unsafe {
            self.rt.PopAxisAlignedClip();
        }

        if let Some(exp) = layout.expand {
            let er = RectF {
                x: cap.x + exp.x,
                y: cap.y + exp.y,
                w: exp.w,
                h: exp.h,
            };
            let is_hover = ctx.hovered == UpgradedHit::ReplyToggleExpand;
            if is_hover {
                self.paint_liquid_pill(er, WHITE, 0.14, master);
            }
            let txt = if expanded {
                glabel!(lang::tr("Show less", &[]))
            } else {
                glabel!(lang::tr("Expand full", &[]))
            };
            self.draw_glass_text(
                txt,
                &self.glass_caption,
                er,
                INK_PRIMARY,
                (if is_hover { 0.98 } else { 0.78 }) * master,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        if let Some(prog) = final_progress {
            let edge = 24.0;
            let start = if layout.expand.is_some() { 104.0 } else { 0.0 };
            let track_w = (cap.w - edge * 2.0 - start).max(16.0);
            let track_r = RectF {
                x: cap.x + edge + start,
                y: cap.y + cap.h - 9.0,
                w: track_w,
                h: 3.0,
            };
            self.fill_rr(track_r, 1.5, WHITE, 0.18 * master);
            let fill_w = (track_w * prog.clamp(0.0, 1.0)).max(3.0);
            self.fill_rr(RectF { w: fill_w, ..track_r }, 1.5, ACCENT_EMERALD, 0.96 * master);
        }
    }

    fn paint_glass_settings(&self, cap: RectF, ctx: &RenderContext<'_>, a: f64) {
        let snap = ctx.hub_snap;
        let mut cache = self.settings.borrow_mut();
        // Scrolling moves the existing geometry without changing the labels.
        if let Some((old, ..)) = cache.as_mut() {
            old.nav.scroll = snap.nav.scroll;
        }
        if cache.as_ref().is_some_and(|(old, ..)| old != snap) {
            *cache = None;
        }
        let (_, heading_text, layout) = cache.get_or_insert_with(|| {
            let rows = SettingsLayout::compute(cap.w, cap.h, snap);
            (snap.clone(), rebrand(&snap.title()), rows)
        });
        layout.resize(cap.w, cap.h, snap.nav.scroll);
        let absolute = |r: RectF| RectF {
            x: cap.x + r.x,
            y: cap.y + r.y,
            ..r
        };
        let hovered = |hit| ctx.hovered == UpgradedHit::Hub(hit);
        let back = absolute(layout.back);
        let close = absolute(layout.close);

        if hovered(HubHit::Back) {
            self.paint_liquid_pill(back, WHITE, 0.14, a);
        }
        self.draw_glass_text(
            glabel!(lang::tr("Back", &[])),
            &self.glass_label,
            RectF {
                x: back.x + 12.0,
                w: back.w - 12.0,
                ..back
            },
            INK_PRIMARY,
            (if hovered(HubHit::Back) { 0.98 } else { 0.86 }) * a,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let y = back.y + back.h * 0.5;
        for dy in [-4.5, 4.5] {
            self.icon_line((back.x + 16.0, y + dy), (back.x + 11.5, y), WHITE, a);
        }
        let close_hover = hovered(HubHit::Close);
        if close_hover {
            self.paint_liquid_circle(close, ACCENT_CORAL, 0.28, a);
        }
        self.close_icon(close, a * 0.88);

        let clean_heading = heading_text.trim_start_matches("//").trim();
        let heading = RectF {
            x: cap.x + 88.0,
            w: (cap.w - 176.0).max(1.0),
            ..back
        };
        self.draw_glass_text(
            clean_heading,
            &self.glass_title,
            heading,
            INK_PRIMARY,
            INK_PRIMARY_ALPHA * a,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let vp = absolute(layout.viewport);
        unsafe {
            self.rt
                .PushAxisAlignedClip(&rect_f(vp.x, vp.y, vp.w, vp.h), D2D1_ANTIALIAS_MODE_PER_PRIMITIVE);
        }

        if let Some(segs) = layout.asr_segs {
            self.paint_glass_segments(segs, snap.asr_backend, |v| v.label(), HubHit::AsrBackend, 0.72, cap, vp, ctx, a);
        }
        if let Some(segs) = layout.qwen_idle_segs {
            self.paint_glass_segments(segs, snap.qwen_idle_policy, |v| v.label(), HubHit::QwenIdlePolicy, 0.72, cap, vp, ctx, a);
        }
        if let Some(segs) = layout.interaction_mode_segs {
            self.paint_glass_segments(segs, snap.interaction_mode, |v| v.label(), HubHit::InteractionMode, 0.72, cap, vp, ctx, a);
        }
        if let Some(segs) = layout.skin_segs {
            self.paint_glass_segments(segs, snap.skin, |v| v.label(), HubHit::Skin, 0.74, cap, vp, ctx, a);
        }

        if let Some(r_local) = layout.ocean_toggle {
            let r = absolute(r_local);
            if r.y < vp.y + vp.h && r.y + r.h > vp.y {
                let hot = hovered(HubHit::ToggleGlassOcean);
                let pressed = ctx.pressed == UpgradedHit::Hub(HubHit::ToggleGlassOcean);
                if hot || pressed {
                    self.fill_rr(r, RADIUS_SM, WHITE, if pressed { 0.20 } else { 0.11 } * a);
                }
                let zh = lang::code() == "zh";
                let label_r = RectF {
                    x: r.x + 4.0,
                    w: (r.w - 48.0).max(1.0),
                    ..r
                };
                self.draw_glass_text(
                    if zh { "海洋背景" } else { "Ocean backdrop" },
                    &self.glass_caption,
                    label_r,
                    INK_PRIMARY,
                    INK_PRIMARY_ALPHA * a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
                self.paint_glass_toggle(
                    RectF {
                        x: r.x + r.w - 38.0,
                        y: r.y,
                        w: 36.0,
                        h: r.h,
                    },
                    snap.glass_ocean,
                    a,
                );
            }
        }

        if let Some(btns) = layout.hotkey_alt_btns {
            let zh = lang::code() == "zh";
            for (action, r_local) in btns {
                let r = absolute(r_local);
                if r.y >= vp.y + vp.h || r.y + r.h <= vp.y {
                    continue;
                }
                let raw = snap
                    .hotkeys
                    .get_slot(action, crate::hotkey::HotkeySlot::Secondary)
                    .trim();
                let set_alt = !raw.is_empty();
                let warn = set_alt && !snap.available_alt[action as usize];
                let hit = HubHit::HotkeyAlt(action);
                let hot = hovered(hit);
                let pressed = ctx.pressed == UpgradedHit::Hub(hit);
                if warn {
                    self.paint_liquid_pill(r, ACCENT_CORAL, 0.22, a);
                } else if hot || pressed {
                    self.paint_liquid_pill(r, WHITE, if pressed { 0.20 } else { 0.12 }, a);
                }
                let mut cache = self.hub_text.keys_alt[action as usize].borrow_mut();
                let lbl = cache.get(raw, zh as usize | ((warn as usize) << 1), || {
                    crate::island::hub::secondary_label(raw, zh, warn)
                });
                self.draw_glass_text(
                    lbl,
                    &self.glass_caption,
                    RectF {
                        x: r.x + 4.0,
                        w: (r.w - 8.0).max(1.0),
                        ..r
                    },
                    if warn { ACCENT_CORAL } else { INK_PRIMARY },
                    (if set_alt || warn {
                        0.96
                    } else if hot {
                        0.92
                    } else {
                        0.70
                    }) * a,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
            }
        }

        for row in &layout.rows {
            let r = absolute(row.rect);
            if r.y >= vp.y + vp.h || r.y + r.h <= vp.y {
                continue;
            }
            if row.title.is_empty() {
                continue;
            }
            let active = row.hit.is_some();
            let hot = row.hit.is_some_and(hovered);
            let pressed = row.hit.is_some_and(|hit| ctx.pressed == UpgradedHit::Hub(hit));
            if active && (hot || pressed) {
                self.fill_rr(
                    r,
                    RADIUS_SM,
                    if row.warning { ACCENT_CORAL } else { WHITE },
                    if pressed { 0.20 } else { 0.11 } * a,
                );
            }

            let toggle = match row.hit {
                Some(
                    HubHit::ToggleIsland
                    | HubHit::TogglePanel
                    | HubHit::TogglePrivacyBlackout
                    | HubHit::ToggleNoShots
                    | HubHit::ToggleEarcons
                    | HubHit::ToggleTts
                    | HubHit::ToggleSingleWindow,
                ) => true,
                Some(HubHit::Model(i)) => matches!(
                    snap.entries().and_then(|entries| entries.get(i)),
                    Some(crate::model_menu::Entry::Item { act: Some(crate::model_menu::Act::Post(event)), .. })
                        if event.get("set").and_then(|set| set.get("speed")).is_some()
                ),
                _ => false,
            };
            let space = if toggle {
                40.0
            } else if row.hit == Some(HubHit::StopBgJobs) {
                48.0
            } else if row.hit == Some(HubHit::RunDiagnostics) {
                56.0
            } else if row.is_note && !row.detail.is_empty() {
                104.0
            } else if matches!(row.hit, Some(HubHit::Hotkey(_))) {
                (r.w * 0.54).min(156.0)
            } else if row.hit == Some(HubHit::ResetPosition) {
                16.0
            } else if row.hit == Some(HubHit::CheckUpdate) {
                76.0
            } else if matches!(row.hit, Some(HubHit::Models | HubHit::Memory | HubHit::EditInstructions)) {
                r.w * 0.49
            } else if row.detail.is_empty() {
                0.0
            } else {
                26.0
            };

            let left = if snap.nav.page == HubPage::Models && active && !toggle {
                if row.checked {
                    self.fill_circle(r.x + 12.0, r.y + r.h * 0.5, 3.2, ACCENT_EMERALD, a);
                }
                if row.checked {
                    24.0
                } else {
                    4.0
                }
            } else if row.checked && !toggle {
                self.draw_glass_text(
                    "✓",
                    &self.glass_label,
                    RectF {
                        x: r.x + 4.0,
                        w: 18.0,
                        ..r
                    },
                    ACCENT_EMERALD,
                    a,
                    DWRITE_TEXT_ALIGNMENT_CENTER,
                );
                22.0
            } else {
                4.0
            };

            let label_r = RectF {
                x: r.x + left,
                w: (r.w - left - space - 8.0).max(1.0),
                ..r
            };
            let clean_title = row.title.trim_start_matches("//").trim_start_matches("::").trim();
            if row.is_note {
                self.draw_glass_text(
                    clean_title,
                    &self.glass_caption,
                    label_r,
                    INK_PRIMARY,
                    (if hot { 0.96 } else { 0.72 }) * a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            } else if active {
                self.draw_glass_text(
                    clean_title,
                    if matches!(
                        row.hit,
                        Some(
                            HubHit::Hotkey(_)
                                | HubHit::ResetHotkeys
                                | HubHit::ToggleIsland
                                | HubHit::TogglePanel
                                | HubHit::ResetPosition
                                | HubHit::CheckUpdate
                                | HubHit::TogglePrivacyBlackout
                                | HubHit::ToggleNoShots
                                | HubHit::ToggleEarcons
                                | HubHit::ToggleTts
                                | HubHit::ToggleSingleWindow
                                | HubHit::RunDiagnostics
                                | HubHit::StopBgJobs
                        )
                    ) {
                        &self.glass_caption
                    } else {
                        &self.glass_label
                    },
                    label_r,
                    INK_PRIMARY,
                    INK_PRIMARY_ALPHA * a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            } else if snap.nav.page == HubPage::More {
                self.draw_glass_text(
                    clean_title,
                    &self.glass_caption,
                    label_r,
                    INK_PRIMARY,
                    0.68 * a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            } else {
                self.draw_glass_text(
                    clean_title,
                    &self.glass_caption,
                    label_r,
                    INK_PRIMARY,
                    0.76 * a,
                    DWRITE_TEXT_ALIGNMENT_LEADING,
                );
            }

            if toggle {
                self.paint_glass_toggle(
                    RectF {
                        x: r.x + r.w - 38.0,
                        y: r.y,
                        w: 36.0,
                        h: r.h,
                    },
                    row.checked,
                    a,
                );
            } else if row.detail == "›" {
                let x = r.x + r.w - 7.0;
                let y = r.y + r.h * 0.5;
                for dy in [-4.0, 4.0] {
                    self.icon_line((x - 4.0, y + dy), (x, y), WHITE, a * 0.76);
                }
            } else if !row.detail.is_empty() {
                let detail_r = RectF {
                    x: r.x + r.w - space - 4.0,
                    w: space,
                    ..r
                };
                let clean_detail = strip_brackets(&row.detail);
                self.draw_glass_text(
                    clean_detail,
                    if row.is_note || row.hit == Some(HubHit::CheckUpdate) {
                        &self.glass_caption
                    } else {
                        &self.glass_key
                    },
                    detail_r,
                    if row.warning {
                        ACCENT_CORAL
                    } else {
                        INK_PRIMARY
                    },
                    (if row.warning || hot {
                        0.98
                    } else {
                        0.86
                    }) * a,
                    DWRITE_TEXT_ALIGNMENT_TRAILING,
                );
            }
        }
        unsafe {
            self.rt.PopAxisAlignedClip();
        }
        if layout.max_scroll > 0.0 {
            let h = (vp.h * vp.h / (vp.h + layout.max_scroll)).max(18.0);
            let y = vp.y + (vp.h - h) * layout.offset / layout.max_scroll;
            self.fill_rr(
                RectF {
                    x: vp.x + vp.w + 5.0,
                    y,
                    w: 3.0,
                    h,
                },
                1.5,
                WHITE,
                a * 0.48,
            );
        }
        self.paint_glass_hint_bar(cap, layout.hint_bar, ctx, a);
    }

    /// A row of choices, the current one underlined; `dim`: how strongly the others are written.
    fn paint_glass_segments<T: Copy + PartialEq, const N: usize>(
        &self,
        segs: [(T, RectF); N],
        current: T,
        label: fn(T) -> &'static str,
        hit: fn(T) -> HubHit,
        dim: f64,
        cap: RectF,
        vp: RectF,
        ctx: &RenderContext<'_>,
        a: f64,
    ) {
        for (value, r_local) in segs {
            let r = RectF {
                x: cap.x + r_local.x + 2.0,
                y: cap.y + r_local.y + 1.0,
                w: r_local.w - 4.0,
                h: r_local.h - 2.0,
            };
            if r.y >= vp.y + vp.h || r.y + r.h <= vp.y {
                continue;
            }
            let selected = current == value;
            self.paint_glass_segment_item(r, selected, ctx.hovered == UpgradedHit::Hub(hit(value)), a);
            self.draw_glass_text(
                label(value),
                if selected { &self.glass_label } else { &self.glass_caption },
                r,
                INK_PRIMARY,
                (if selected { 0.98 } else { dim }) * a,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }
    }

    fn paint_glass_hint_bar(&self, cap: RectF, bar_local: RectF, ctx: &RenderContext<'_>, master: f64) {
        if bar_local.h <= 1.0 || bar_local.w <= 12.0 {
            return;
        }
        let bar = RectF {
            x: cap.x + bar_local.x,
            y: cap.y + bar_local.y,
            w: bar_local.w,
            h: bar_local.h,
        };
        let hovered_hit = match ctx.hovered {
            UpgradedHit::Hub(h) => Some(h),
            _ => None,
        };
        let hint = hint_for_hit(hovered_hit, ctx.hub_snap, lang::code() == "zh");
        self.fill_rr(
            RectF {
                x: bar.x,
                y: bar.y - 4.0,
                w: bar.w,
                h: 0.75,
            },
            0.4,
            WHITE,
            HAIRLINE_DIVIDER_ALPHA * 1.45 * master,
        );
        self.fill_circle(
            bar.x + 4.0,
            bar.y + bar.h * 0.5,
            if hovered_hit.is_some() { 2.0 } else { 1.6 },
            if hovered_hit.is_some() { ACCENT_CYAN } else { WHITE },
            if hovered_hit.is_some() { 0.85 } else { 0.38 } * master,
        );
        self.draw_glass_text(
            hint,
            &self.glass_caption,
            RectF {
                x: bar.x + 13.0,
                y: bar.y,
                w: (bar.w - 15.0).max(1.0),
                h: bar.h,
            },
            INK_PRIMARY,
            if hovered_hit.is_some() { 0.88 } else { 0.58 } * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
    }

    fn key_plain(&self, action: HotkeyAction, text: &str) -> Ref<'_, str> {
        let slot = &self.hub_text.keys[action as usize];
        slot.borrow_mut().get(text, 1, || shortcut_text(text));
        Ref::map(slot.borrow(), |c| c.output.as_str())
    }

    fn paint_glass_hub(&self, cap: RectF, ctx: &RenderContext<'_>) {
        let master = ctx.master_alpha * (0.45 + 0.55 * ctx.text_fade_in);
        let snap = ctx.hub_snap;
        if snap.nav.page != HubPage::Main {
            self.paint_glass_settings(cap, ctx, master);
            return;
        }
        let layout = HubLayout::for_skin(cap.w, snap.skin);
        let pad = layout.brain_card.x;

        self.paint_liquid_orb(
            cap.x + pad + 4.0,
            cap.y + 28.0,
            if snap.connected { ACCENT_EMERALD } else { WHITE },
            if snap.connected { ACCENT_CYAN } else { WHITE },
            master,
        );
        self.draw_glass_text(
            BRAND_NAME,
            &self.glass_title,
            RectF {
                x: cap.x + pad + 18.0,
                y: cap.y + 14.0,
                w: 80.0,
                h: 28.0,
            },
            INK_PRIMARY,
            INK_PRIMARY_ALPHA * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        let status_label = if snap.connected {
            glabel!(if lang::code() == "zh" {
                "在线".into()
            } else {
                "Online".into()
            })
        } else {
            glabel!(if lang::code() == "zh" {
                "离线".into()
            } else {
                "Offline".into()
            })
        };
        self.draw_glass_text(
            status_label,
            &self.glass_caption,
            RectF {
                x: cap.x + pad + 90.0,
                y: cap.y + 16.0,
                w: 54.0,
                h: 24.0,
            },
            if snap.connected { ACCENT_EMERALD } else { INK_PRIMARY },
            (if snap.connected { 0.94 } else { 0.58 }) * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        let more_r = RectF {
            x: cap.x + layout.more_btn.x,
            y: cap.y + layout.more_btn.y,
            w: layout.more_btn.w,
            h: layout.more_btn.h,
        };
        let more_hover = ctx.hovered == UpgradedHit::Hub(HubHit::MoreMenu);
        if more_hover {
            self.paint_liquid_pill(more_r, WHITE, 0.14, master);
        }
        self.draw_glass_text(
            if lang::code() == "zh" { "设置" } else { "Settings" },
            &self.glass_label,
            more_r,
            INK_PRIMARY,
            (if more_hover { 0.98 } else { 0.82 }) * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let close_r = RectF {
            x: cap.x + layout.close_btn.x,
            y: cap.y + layout.close_btn.y,
            w: layout.close_btn.w,
            h: layout.close_btn.h,
        };
        let close_hover = ctx.hovered == UpgradedHit::Hub(HubHit::Close);
        if close_hover {
            self.paint_liquid_circle(close_r, ACCENT_CORAL, 0.28, master);
        }
        self.close_icon(close_r, master * 0.88);

        let bc = RectF {
            x: cap.x + layout.brain_card.x,
            y: cap.y + layout.brain_card.y,
            w: layout.brain_card.w,
            h: layout.brain_card.h,
        };
        self.draw_glass_text(
            self.hub_text
                .model
                .borrow_mut()
                .get(&snap.model_name, snap.connected as usize, || format!("{}  ›", snap.display_model())),
            &self.glass_hero,
            RectF {
                x: cap.x + pad,
                y: bc.y,
                w: bc.w,
                h: 34.0,
            },
            INK_PRIMARY,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        if !snap.account_note.is_empty() {
            self.draw_glass_text(
                &snap.account_note,
                &self.glass_caption,
                RectF {
                    x: cap.x + pad,
                    y: bc.y + 36.0,
                    w: bc.w,
                    h: 20.0,
                },
                INK_PRIMARY,
                0.70 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
        }

        let tuning_alpha = if snap.connected && snap.supports_brain_tuning {
            1.0
        } else {
            0.65
        };
        for (lvl, r_local) in layout.reasoning_segs {
            let r = RectF {
                x: cap.x + r_local.x + 1.0,
                y: cap.y + r_local.y + 1.0,
                w: r_local.w - 2.0,
                h: r_local.h - 2.0,
            };
            let selected = snap.reasoning == lvl;
            self.paint_glass_segment_item(
                r,
                selected,
                ctx.hovered == UpgradedHit::Hub(HubHit::Reasoning(lvl)),
                master * tuning_alpha,
            );
            let mut cache = self.hub_text.reasoning[lvl as usize].borrow_mut();
            let lbl = cache.get("", 100 + selected as usize, || lvl.short_label());
            self.draw_glass_text(
                lbl,
                if selected {
                    &self.glass_label
                } else {
                    &self.glass_caption
                },
                r,
                INK_PRIMARY,
                (if selected { 0.98 } else { 0.72 }) * master * tuning_alpha,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        let fast_r = RectF {
            x: cap.x + layout.fast_btn.x,
            y: cap.y + layout.fast_btn.y,
            w: layout.fast_btn.w,
            h: layout.fast_btn.h,
        };
        let fast_hover = ctx.hovered == UpgradedHit::Hub(HubHit::FastToggle);
        if fast_hover {
            self.paint_liquid_pill(fast_r, WHITE, 0.08, master * tuning_alpha);
        }
        if snap.fast {
            self.fill_circle(
                fast_r.x + 13.0,
                fast_r.y + fast_r.h / 2.0,
                2.6,
                ACCENT_AMBER,
                master * tuning_alpha,
            );
        }
        self.draw_glass_text(
            if lang::code() == "zh" { "快速" } else { "Fast" },
            if snap.fast {
                &self.glass_label
            } else {
                &self.glass_caption
            },
            fast_r,
            if snap.fast { ACCENT_AMBER } else { INK_PRIMARY },
            (if snap.fast { 0.98 } else { 0.76 }) * master * tuning_alpha,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let al_r = RectF {
            x: cap.x + layout.always_toggle.x,
            y: cap.y + layout.always_toggle.y,
            w: layout.always_toggle.w,
            h: layout.always_toggle.h,
        };
        if ctx.hovered == UpgradedHit::Hub(HubHit::AlwaysToggle) {
            self.fill_rr(al_r, al_r.h * 0.5, WHITE, 0.10 * master);
        }
        self.draw_glass_text(
            glabel!(hotkey_label(HotkeyAction::AlwaysListen)),
            &self.glass_body,
            RectF {
                x: cap.x + pad,
                y: al_r.y,
                w: (al_r.x + al_r.w - cap.x - pad - 42.0).max(20.0),
                h: al_r.h,
            },
            INK_PRIMARY,
            INK_PRIMARY_ALPHA * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        self.paint_glass_toggle(
            RectF {
                x: al_r.x + al_r.w - 38.0,
                y: al_r.y,
                w: 36.0,
                h: al_r.h,
            },
            snap.always,
            master,
        );

        let key = RectF {
            x: cap.x + layout.always_key.x,
            y: cap.y + layout.always_key.y,
            ..layout.always_key
        };
        let key_hover = ctx.hovered == UpgradedHit::Hub(HubHit::Hotkey(HotkeyAction::AlwaysListen));
        let key_ok = snap.available[HotkeyAction::AlwaysListen as usize];
        if !key_ok {
            self.paint_liquid_pill(key, ACCENT_CORAL, 0.22, master);
        } else if key_hover {
            self.paint_liquid_pill(key, WHITE, 0.14, master);
        }
        self.draw_glass_text(
            self.key_plain(HotkeyAction::AlwaysListen, &snap.hotkeys.always_listen)
                .as_ref(),
            &self.glass_key,
            RectF {
                x: key.x,
                y: key.y,
                w: key.w.max(20.0),
                h: key.h,
            },
            if key_ok { INK_PRIMARY } else { ACCENT_CORAL },
            0.94 * master,
            DWRITE_TEXT_ALIGNMENT_TRAILING,
        );

        self.draw_glass_text(
            glabel!(lang::tr("Mouse guard", &[])),
            &self.glass_body,
            RectF {
                x: cap.x + pad,
                y: cap.y + layout.guard_segs[0].1.y,
                w: 94.0,
                h: 34.0,
            },
            INK_PRIMARY,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        for (mode, r_local) in layout.guard_segs {
            let r = RectF {
                x: cap.x + r_local.x + 1.0,
                y: cap.y + r_local.y + 1.0,
                w: r_local.w - 2.0,
                h: r_local.h - 2.0,
            };
            let selected = snap.mouse_guard == mode;
            self.paint_glass_segment_item(
                r,
                selected,
                ctx.hovered == UpgradedHit::Hub(HubHit::MouseGuard(mode)),
                master,
            );
            let mut cache = self.hub_text.guards[mode as usize].borrow_mut();
            let lbl = cache.get("", 100 + selected as usize, || mode.short_label());
            self.draw_glass_text(
                lbl,
                if selected {
                    &self.glass_label
                } else {
                    &self.glass_caption
                },
                r,
                INK_PRIMARY,
                (if selected { 0.98 } else { 0.72 }) * master,
                DWRITE_TEXT_ALIGNMENT_CENTER,
            );
        }

        let hint = layout.guard_hint;
        self.draw_glass_text(
            self.hub_text
                .hint
                .borrow_mut()
                .get("", snap.mouse_guard as usize, || guard_description(snap.mouse_guard)),
            &self.glass_caption,
            RectF {
                x: cap.x + pad,
                y: cap.y + hint.y,
                w: cap.w - pad * 2.0,
                h: hint.h,
            },
            INK_PRIMARY,
            0.76 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );

        self.draw_glass_text(
            glabel!(lang::tr("Global hotkeys", &[])),
            &self.glass_caption,
            RectF {
                x: cap.x + pad,
                y: cap.y + layout.hotkey_hint.y,
                w: cap.w - pad * 2.0,
                h: layout.hotkey_hint.h,
            },
            INK_PRIMARY,
            0.68 * master,
            DWRITE_TEXT_ALIGNMENT_LEADING,
        );
        for (act, r_local) in layout.hotkey_rows {
            let r = RectF {
                x: cap.x + r_local.x,
                y: cap.y + r_local.y,
                w: r_local.w,
                h: r_local.h,
            };
            let hovered = ctx.hovered == UpgradedHit::Hub(HubHit::Hotkey(act));
            let ok = snap.available[act as usize];
            if !ok {
                self.paint_liquid_pill(r, ACCENT_CORAL, 0.22, master);
            } else if hovered {
                self.paint_liquid_pill(r, WHITE, 0.12, master);
            }
            static NAMES: std::sync::OnceLock<[String; 5]> = std::sync::OnceLock::new();
            let name = &NAMES.get_or_init(|| HotkeyAction::ALL.map(hotkey_label))[act as usize];
            self.draw_glass_text(
                name,
                &self.glass_caption,
                RectF {
                    x: r.x,
                    y: r.y,
                    w: 66.0,
                    h: r.h,
                },
                INK_PRIMARY,
                0.80 * master,
                DWRITE_TEXT_ALIGNMENT_LEADING,
            );
            self.draw_glass_text(
                self.key_plain(act, snap.hotkeys.get(act)).as_ref(),
                &self.glass_key,
                RectF {
                    x: r.x + 66.0,
                    y: r.y,
                    w: (r.w - 66.0).max(20.0),
                    h: r.h,
                },
                if ok { INK_PRIMARY } else { ACCENT_CORAL },
                0.96 * master,
                DWRITE_TEXT_ALIGNMENT_TRAILING,
            );
        }

        let qr = RectF {
            x: cap.x + layout.quick_btn.x,
            y: cap.y + layout.quick_btn.y,
            w: layout.quick_btn.w,
            h: layout.quick_btn.h,
        };
        let qr_hover = ctx.hovered == UpgradedHit::Hub(HubHit::QuickInput);
        let qr_press = ctx.pressed == UpgradedHit::Hub(HubHit::QuickInput);
        if qr_hover || qr_press {
            self.paint_liquid_pill(qr, WHITE, if qr_press { 0.20 } else { 0.12 }, master);
        }
        self.draw_glass_text(
            glabel!(lang::tr("Quick text input", &[])),
            &self.glass_label,
            qr,
            INK_PRIMARY,
            0.98 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let pr = RectF {
            x: cap.x + layout.panel_btn.x,
            y: cap.y + layout.panel_btn.y,
            w: layout.panel_btn.w,
            h: layout.panel_btn.h,
        };
        let pr_hover = ctx.hovered == UpgradedHit::Hub(HubHit::TogglePanel);
        let pr_press = ctx.pressed == UpgradedHit::Hub(HubHit::TogglePanel);
        if snap.panel_shown {
            self.paint_liquid_pill(pr, ACCENT_BLUE, if pr_press { 0.30 } else { 0.20 }, master);
        } else if pr_hover || pr_press {
            self.paint_liquid_pill(pr, WHITE, if pr_press { 0.20 } else { 0.12 }, master);
        }
        self.draw_glass_text(
            if snap.panel_shown {
                glabel!(lang::tr("Hide the conversation", &[]))
            } else {
                glabel!(lang::tr("Show the conversation", &[]))
            },
            &self.glass_body,
            pr,
            INK_PRIMARY,
            (if pr_hover || snap.panel_shown { 0.98 } else { 0.84 }) * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        let qtr = RectF {
            x: cap.x + layout.quit_btn.x,
            y: cap.y + layout.quit_btn.y,
            w: layout.quit_btn.w,
            h: layout.quit_btn.h,
        };
        let qtr_hover = ctx.hovered == UpgradedHit::Hub(HubHit::Quit);
        let qtr_press = ctx.pressed == UpgradedHit::Hub(HubHit::Quit);
        if qtr_hover || qtr_press {
            self.paint_liquid_pill(qtr, ACCENT_CORAL, if qtr_press { 0.30 } else { 0.20 }, master);
        }
        self.draw_glass_text(
            glabel!(lang::tr("Quit", &[])),
            &self.glass_body,
            qtr,
            if qtr_hover { ACCENT_CORAL } else { INK_PRIMARY },
            0.96 * master,
            DWRITE_TEXT_ALIGNMENT_CENTER,
        );

        self.paint_glass_hint_bar(cap, layout.hint_bar, ctx, master);
    }
}

pub(super) fn aurora_group_index(palette: ShellPalette) -> usize {
    match palette_code(palette) {
        1 | 2 => 1,
        3 => 2,
        0 => 3,
        _ => 0,
    }
}

pub(super) fn aurora_preset_colors(group: usize) -> [Rgb; 3] {
    let p = match group {
        1 => AURORA_ACTIVE_EMERALD,
        2 => AURORA_WARNING_AMBER,
        3 => AURORA_SUBSTAGE_INDIGO,
        _ => AURORA_BRAND_BLUE,
    };
    [p.radial, p.stop0, p.stop1]
}
