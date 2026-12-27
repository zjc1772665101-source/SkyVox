//! SkyVox session log.

use crate::canvas::{circle, fill, line, stroke, tint, Rgb};
use crate::island::tokens::glass::{
    ACCENT_AMBER as G_AMBER, ACCENT_BLUE as G_BLUE, ACCENT_CORAL as G_CORAL,
    ACCENT_CYAN as G_CYAN, ACCENT_EMERALD as G_EMERALD, RADIUS_2XL,
};
use crate::island::tokens::reading::{
    ACCENT_DANGER, ACCENT_EMBER_GLOW, ACCENT_LISTEN, ACCENT_SHIMMER, BG_OBSIDIAN,
    BG_OBSIDIAN_CARD, RULE, TEXT_MUTED, TEXT_PRIMARY, TEXT_SECONDARY,
};
use crate::lang;
use crate::mark::Shape;
use crate::settings::UiSkin;
use crate::transcript::Line;

pub trait Letters {
    fn wrapped(&self, text: &str, px: i32, width: i32, bold: bool) -> Option<Shape>;
    fn mono(&self, text: &str, px: i32) -> Option<Shape>;
}

pub const HEADER: f64 = 46.0;
const EDGE: f64 = 15.0;
const GAP: f64 = 15.0;
const SHELL_RADIUS: f64 = 18.0;
const GRIP: Rgb = TEXT_MUTED;

enum Piece {
    Box { x: i32, y: i32, w: i32, h: i32, radius: i32, color: Rgb, alpha: f64 },
    Dot { cx: f64, cy: f64, r: f64, color: Rgb, alpha: f64 },
    Words { l: Shape, x: i32, y: i32, color: Rgb },
}

struct Block {
    pieces: Vec<Piece>,
    height: i32,
}

fn role(line: &Line) -> (&'static str, Rgb) {
    match line.who.as_str() {
        "user" => ("[ YOU ]", ACCENT_SHIMMER),
        "assistant" => ("[ SKYVOX ]", ACCENT_LISTEN),
        "tool" => ("[ TOOL ]", ACCENT_EMBER_GLOW),
        "step" => ("[ STEP ]", ACCENT_EMBER_GLOW),
        "guard" => ("[ ! GUARD ]", ACCENT_DANGER),
        _ => match line.tone.as_str() {
            "error" => ("[ ! ERROR ]", ACCENT_DANGER),
            "ok" => ("[ OK ]", ACCENT_LISTEN),
            "wait" => ("[ WAIT ]", ACCENT_EMBER_GLOW),
            "tip" => ("[ TIP ]", ACCENT_SHIMMER),
            _ => ("[ SYS ]", TEXT_SECONDARY),
        },
    }
}

fn glass_role(line: &Line) -> (&'static str, Rgb) {
    let zh = lang::code() == "zh";
    match line.who.as_str() {
        "user" => (if zh { "你" } else { "You" }, G_CYAN),
        "assistant" => ("SkyVox", G_EMERALD),
        "tool" => (if zh { "工具" } else { "Tool" }, G_AMBER),
        "step" => (if zh { "步骤" } else { "Step" }, G_AMBER),
        "guard" => (if zh { "审批" } else { "Guard" }, G_CORAL),
        _ => match line.tone.as_str() {
            "error" => (if zh { "错误" } else { "Error" }, G_CORAL),
            "ok" => (if zh { "就绪" } else { "Ready" }, G_EMERALD),
            "wait" => (if zh { "提示" } else { "Notice" }, G_AMBER),
            "tip" => (if zh { "提示" } else { "Tip" }, G_BLUE),
            _ => (if zh { "系统" } else { "System" }, (192, 198, 212)),
        },
    }
}

pub struct Chat<'a> {
    letters: &'a dyn Letters,
    scale: f64,
    skin: UiSkin,
    glass_ocean: bool,
}

impl<'a> Chat<'a> {
    pub fn new(letters: &'a dyn Letters, scale: f64) -> Self {
        Self { letters, scale, skin: UiSkin::Ascii, glass_ocean: false }
    }

    pub fn with_skin(letters: &'a dyn Letters, scale: f64, skin: UiSkin) -> Self {
        Self {
            letters,
            scale,
            skin,
            glass_ocean: skin == UiSkin::LiquidGlass && crate::settings::glass_ocean_enabled(),
        }
    }

    pub fn with_skin_ocean(letters: &'a dyn Letters, scale: f64, skin: UiSkin, glass_ocean: bool) -> Self {
        Self { letters, scale, skin, glass_ocean }
    }

    fn k(&self, v: f64) -> i32 {
        (v * self.scale).round() as i32
    }

    fn block(&self, line: &Line, width: i32, number: usize) -> Option<Block> {
        let (tag, ink) = role(line);
        let main = matches!(line.who.as_str(), "user" | "assistant");
        let card_pad_x = if main { self.k(10.0) } else { 0 };
        let card_pad_y = if main { self.k(9.0) } else { 0 };
        let inner_w = (width - card_pad_x * 2).max(self.k(80.0));
        let indent = self.k(16.0);
        let room = (inner_w - indent - self.k(4.0)).max(self.k(48.0));
        let body = self.letters.wrapped(&line.text, self.k(if main { 15.0 } else { 14.0 }), room, false)?;
        let mut pieces = Vec::with_capacity(14);
        let head = self.k(22.0);
        let at = card_pad_y + head + self.k(7.0);
        let mut bottom = at + body.h;

        // Pre-calculate detail layout so the rounded card backdrop wraps the entire message cleanly.
        let detail_shape = self.letters.wrapped(&line.detail, self.k(13.0), (room - self.k(56.0)).max(self.k(32.0)), false);
        let detail_y = bottom + self.k(6.0);
        if let Some(ref l) = detail_shape {
            bottom = detail_y + l.h;
        }
        let thin = self.k(1.0).max(1);
        let block_h = bottom + thin + card_pad_y;

        if main {
            pieces.push(Piece::Box {
                x: 0,
                y: 0,
                w: width,
                h: block_h,
                radius: self.k(12.0),
                color: BG_OBSIDIAN_CARD,
                alpha: 0.78,
            });
        }

        if let Some(l) = self.letters.mono(tag, self.k(12.5)) {
            let pad = self.k(7.0);
            let bw = l.w + pad * 2;
            pieces.push(Piece::Box {
                x: card_pad_x,
                y: card_pad_y,
                w: bw,
                h: head,
                radius: head / 2,
                color: ink,
                alpha: if main { 0.14 } else { 0.10 },
            });
            pieces.push(Piece::Words { x: card_pad_x + pad, y: card_pad_y + (head - l.h) / 2, l, color: ink });
            if let Some(id) = self.letters.mono(&format!("#{number:03}"), self.k(12.0)) {
                let end = card_pad_x + inner_w - id.w;
                if end > card_pad_x + bw + pad {
                    let pitch = self.k(7.0).max(2);
                    for x in ((card_pad_x + bw + pitch * 2)..(end - pitch)).step_by(pitch as usize) {
                        pieces.push(Piece::Box {
                            x,
                            y: card_pad_y + head / 2,
                            w: self.k(1.5),
                            h: self.k(1.5),
                            radius: 0,
                            color: RULE,
                            alpha: 0.56,
                        });
                    }
                    pieces.push(Piece::Words { x: end, y: card_pad_y + (head - id.h) / 2, l: id, color: TEXT_MUTED });
                }
            }
        }
        pieces.push(Piece::Words {
            l: body,
            x: card_pad_x + indent,
            y: at,
            color: if main { TEXT_PRIMARY } else { TEXT_SECONDARY },
        });
        if let Some(l) = detail_shape {
            if let Some(step) = self.letters.mono("[STEP]", self.k(12.0)) {
                pieces.push(Piece::Words { l: step, x: card_pad_x + indent, y: detail_y + self.k(1.0), color: ACCENT_EMBER_GLOW });
            }
            pieces.push(Piece::Words { l, x: card_pad_x + indent + self.k(56.0), y: detail_y, color: TEXT_SECONDARY });
        }
        // Vertical guide follows the wrapped text height, including multi-line tool details.
        let guide_x = card_pad_x + self.k(6.0);
        let guide_top = card_pad_y + head + self.k(2.0);
        if bottom > guide_top {
            pieces.push(Piece::Box { x: guide_x, y: guide_top, w: thin, h: bottom - guide_top, radius: 0, color: RULE, alpha: 0.68 });
        }
        pieces.push(Piece::Box { x: guide_x, y: bottom, w: self.k(7.0), h: thin, radius: 0, color: ink, alpha: 0.64 });
        Some(Block { pieces, height: block_h })
    }

    fn header(&self, px: &mut [u8], w: i32, h: i32) {
        let header = self.k(HEADER);
        fill(px, w, h, (0, 0, w, header), 0, BG_OBSIDIAN_CARD, 1.0);
        let btn_w = self.k(28.0);
        let btn_h = self.k(24.0);
        let btn_y = (header - btn_h) / 2;
        fill(px, w, h, (self.k(10.0), btn_y, btn_w, btn_h), self.k(10.0), BG_OBSIDIAN, 0.72);
        fill(px, w, h, (w - self.k(10.0) - btn_w, btn_y, btn_w, btn_h), self.k(10.0), BG_OBSIDIAN, 0.72);
        let title = "[ SKYVOX // LOG ]";
        for (label, cx, color) in [
            ("[≡]", self.k(10.0) + btn_w / 2, ACCENT_SHIMMER),
            (title, w / 2, TEXT_SECONDARY),
            ("[×]", w - self.k(10.0) - btn_w / 2, TEXT_SECONDARY),
        ] {
            if let Some(l) = self.letters.mono(label, self.k(13.5)) {
                tint(px, w, h, &l, cx - l.w / 2, (header - l.h) / 2, color);
            }
        }
        fill(px, w, h, (self.k(14.0), header - 1, (w - self.k(28.0)).max(0), 1), 0, RULE, 0.50);
    }

    fn block_glass(&self, line: &Line, width: i32) -> Option<Block> {
        let (tag, ink) = glass_role(line);
        let main = matches!(line.who.as_str(), "user" | "assistant");
        let pad_x = self.k(4.0);
        let pad_y = self.k(3.0);
        let inner_w = (width - pad_x * 2).max(self.k(80.0));
        let body = self.letters.wrapped(&line.text, self.k(if main { 15.5 } else { 14.0 }), inner_w, false)?;
        let mut pieces = Vec::with_capacity(12);
        let head = self.k(20.0);
        let at = pad_y + head + self.k(7.0);
        let mut bottom = at + body.h;

        let detail_shape = self.letters.wrapped(&line.detail, self.k(12.5), inner_w, false);
        let detail_y = bottom + self.k(5.0);
        if let Some(ref l) = detail_shape {
            bottom = detail_y + l.h;
        }
        let block_h = bottom + pad_y;

        // Completely flattened on the single clear glass pane (NO nested message boxes!)
        let dot_cx = (pad_x + self.k(4.0)) as f64;
        let dot_cy = (pad_y + head / 2) as f64;
        pieces.push(Piece::Dot { cx: dot_cx, cy: dot_cy, r: 4.2 * self.scale, color: ink, alpha: 0.26 });
        pieces.push(Piece::Dot { cx: dot_cx, cy: dot_cy, r: 2.5 * self.scale, color: ink, alpha: 0.98 });
        if let Some(l) = self.letters.wrapped(tag, self.k(12.5), (inner_w - self.k(54.0)).max(self.k(24.0)), true) {
            pieces.push(Piece::Words {
                x: pad_x + self.k(13.0),
                y: pad_y + (head - l.h) / 2,
                l,
                color: ink,
            });
        }
        pieces.push(Piece::Words {
            l: body,
            x: pad_x,
            y: at,
            color: if main { (252, 253, 255) } else { (226, 232, 242) },
        });
        if let Some(l) = detail_shape {
            pieces.push(Piece::Words {
                l,
                x: pad_x,
                y: detail_y,
                color: (212, 220, 234),
            });
        }
        Some(Block { pieces, height: block_h })
    }

    fn header_glass(&self, px: &mut [u8], w: i32, h: i32) {
        let header = self.k(HEADER);
        let btn_d = self.k(26.0);
        // Completely borderless minimalist header controls (zero circular borders!)
        if let Some(l) = self.letters.wrapped("SkyVox", self.k(17.0), w / 2, true) {
            tint(px, w, h, &l, (w - l.w) / 2, (header - l.h) / 2, (250, 252, 255));
        }
        let (x, y) = (self.k(14.0) as f64 + btn_d as f64 / 2.0, header as f64 / 2.0);
        let ink = (230, 236, 246);
        let d = 5.0 * self.scale;
        for dy in [-d, d] {
            line(px, w, h, (w as f64 - x - d, y - dy), (w as f64 - x + d, y + dy), self.scale * 1.6, ink);
        }
        for dy in [-d * 0.86, 0.0, d * 0.86] {
            line(px, w, h, (x - d * 1.3, y + dy), (x + d * 1.3, y + dy), self.scale * 1.6, ink);
        }
    }

    /// The conversation drawn `w` by `h` pixels, scrolled `back` pixels from its end; how far back that is once kept to
    /// the lines there are.
    pub fn draw(&self, px: &mut [u8], w: i32, h: i32, lines: &[Line], back: i32) -> i32 {
        self.draw_with_ocean(px, w, h, lines, back, None)
    }

    /// Same as [`Self::draw`], optionally reusing a persistent `OceanEngine` for smooth animation in the panel window.
    pub fn draw_with_ocean(
        &self,
        px: &mut [u8],
        w: i32,
        h: i32,
        lines: &[Line],
        back: i32,
        ocean: Option<&mut crate::island::ocean::OceanEngine>,
    ) -> i32 {
        if self.skin == UiSkin::LiquidGlass {
            return self.draw_glass(px, w, h, lines, back, ocean);
        }
        px.fill(0);
        let shell_r = self.k(SHELL_RADIUS);
        fill(px, w, h, (0, 0, w, h), shell_r, BG_OBSIDIAN, 0.98);
        let (header, edge, gap, foot) = (self.k(HEADER), self.k(EDGE), self.k(GAP), self.k(14.0));
        let mut blocks = Vec::new();
        let mut room = h * 3 + back;                    // enough lines to fill it, scrolled back
        for (index, l) in lines.iter().enumerate().rev() {
            if room <= 0 {
                break;
            }
            if let Some(b) = self.block(l, w - edge * 2, index + 1) {
                room -= b.height + gap;
                blocks.push(b);
            }
        }
        let total: i32 = blocks.iter().map(|b| b.height + gap).sum::<i32>() + foot;
        let back = back.clamp(0, (total - (h - header - foot)).max(0));
        let (body, bh) = (&mut px[(header.min(h) * w * 4) as usize..], (h - header).max(0));    // lines scrolled up
        let mut bottom = bh - foot + back;                                                      // stop at the top bar
        for b in &blocks {
            let top = bottom - b.height;
            if top < bh && bottom > 0 {
                paint(body, w, bh, &b.pieces, edge, top);
            }
            bottom = top - gap;
        }
        self.header(px, w, h);
        for reach in [4.0, 8.0] {                       // subtle corner resize grip inset comfortably inside the 18dp corner
            let (at, low) = (self.scale * 9.0, h as f64 - self.scale * 9.0);
            line(px, w, h, (at, low - reach * self.scale), (at + reach * self.scale, low), 1.1 * self.scale, GRIP);
        }
        clip_rounded_corners(px, w, h, shell_r);
        stroke(px, w, h, (0, 0, w, h), shell_r, 1.0 * self.scale, RULE, 0.42);
        back
    }

    fn draw_glass(
        &self,
        px: &mut [u8],
        w: i32,
        h: i32,
        lines: &[Line],
        back: i32,
        ocean: Option<&mut crate::island::ocean::OceanEngine>,
    ) -> i32 {
        px.fill(0);
        let shell_r = self.k(RADIUS_2XL + 8.0);
        fill_feathered_glass(px, w, h, 0.98, 0.54);
        if self.glass_ocean {
            let lw = w as f64 / self.scale.max(0.5);
            let lh = h as f64 / self.scale.max(0.5);
            let cap = crate::island::RectF { x: 0.0, y: 0.0, w: lw, h: lh };
            let rad = RADIUS_2XL + 8.0;
            if let Some(eng) = ocean {
                paint_ocean_into_bgra(px, w, h, self.scale, cap, rad, eng);
            } else {
                let mut temp = crate::island::ocean::OceanEngine::new(0x51A4_2B90);
                if temp.prepare_dt(lw, lh, 0.0) {
                    paint_ocean_into_bgra(px, w, h, self.scale, cap, rad, &temp);
                }
            }
        }

        let (header, edge, gap, foot) = (self.k(HEADER), self.k(20.0), self.k(18.0), self.k(22.0));
        let mut blocks = Vec::new();
        let mut room = h * 3 + back;
        for l in lines.iter().rev() {
            if room <= 0 {
                break;
            }
            if let Some(b) = self.block_glass(l, w - edge * 2) {
                room -= b.height + gap;
                blocks.push(b);
            }
        }
        let total: i32 = blocks.iter().map(|b| b.height + gap).sum::<i32>() + foot;
        let back = back.clamp(0, (total - (h - header - foot)).max(0));
        let (body, bh) = (&mut px[(header.min(h) * w * 4) as usize..], (h - header).max(0));
        let mut bottom = bh - foot + back;
        for b in &blocks {
            let top = bottom - b.height;
            if top < bh && bottom > 0 {
                paint(body, w, bh, &b.pieces, edge, top);
            }
            bottom = top - gap;
        }
        self.header_glass(px, w, h);
        for reach in [4.0, 8.0] {
            let (at, low) = (self.scale * 11.0, h as f64 - self.scale * 11.0);
            line(px, w, h, (at, low - reach * self.scale), (at + reach * self.scale, low), 1.0 * self.scale, (150, 160, 178));
        }
        clip_superellipse_corners(px, w, h, shell_r);
        // Optical top-lit superellipse rim
        stroke_superellipse_rim(px, w, h, shell_r, (1.1 * self.scale).max(1.0));
        back
    }
}

/// Evaluates normalized corner distance `d` for a continuous-curvature superellipse (`n = 2.65`).
/// `d <= 1.0` is inside the squircle; `d > 1.0` is outside.
fn squircle_corner_dist(x: f64, y: f64, w: f64, h: f64, ext: f64) -> f64 {
    let dx = (ext - x).max(x - (w - ext)).max(0.0) / ext.max(1.0);
    let dy = (ext - y).max(y - (h - ext)).max(0.0) / ext.max(1.0);
    if dx <= 0.0 && dy <= 0.0 {
        return 0.0;
    }
    const N: f64 = crate::island::tokens::glass::PANEL_EXPONENT;
    (dx.powf(N) + dy.powf(N)).powf(1.0 / N)
}

/// Applies smooth anti-aliased superellipse (squircle) corner masking matching Apple's continuous corners.
fn clip_superellipse_corners(px: &mut [u8], w: i32, h: i32, radius: i32) {
    if w <= 0 || h <= 0 || radius <= 1 {
        return;
    }
    let wf = w as f64;
    let hf = h as f64;
    let ext = (radius as f64).min(wf * 0.5).min(hf * 0.5);
    let band = (ext.ceil() as i32 + 2).min(w).min(h);
    for yr in [0..band, (h - band).max(band)..h] {
        for py in yr {
            let fy = py as f64 + 0.5;
            for xr in [0..band, (w - band).max(band)..w] {
                for px_i in xr {
                    let fx = px_i as f64 + 0.5;
                    let d = squircle_corner_dist(fx, fy, wf, hf, ext);
                    if d <= 0.0 {
                        continue;
                    }
                    // Signed pixel distance from boundary (approx)
                    let sd = (d - 1.0) * ext;
                    if sd > -1.0 {
                        let cov = (0.5 - sd).clamp(0.0, 1.0);
                        let o = ((py * w + px_i) * 4) as usize;
                        for ch in &mut px[o..o + 4] {
                            *ch = (*ch as f64 * cov).round() as u8;
                        }
                    }
                }
            }
        }
    }
}

/// Draws a diagonal Fresnel specular superellipse rim (top-left bright catchlight, transparent sides, bottom-right caustic).
fn stroke_superellipse_rim(px: &mut [u8], w: i32, h: i32, radius: i32, width: f64) {
    if w <= 2 || h <= 2 {
        return;
    }
    let wf = w as f64;
    let hf = h as f64;
    let ext = (radius as f64).min(wf * 0.5).min(hf * 0.5);
    let half_w = (width * 0.60).max(0.65);
    for py in 0..h {
        let fy = py as f64 + 0.5;
        let row = (py * w) as usize;
        for px_i in 0..w {
            let fx = px_i as f64 + 0.5;
            let in_x_band = fx < ext || fx > wf - ext;
            let in_y_band = fy < ext || fy > hf - ext;
            let edge_dist = if in_x_band && in_y_band {
                let d = squircle_corner_dist(fx, fy, wf, hf, ext);
                (1.0 - d) * ext
            } else {
                fx.min(wf - fx).min(fy).min(hf - fy)
            };
            if edge_dist >= -0.4 && edge_dist <= half_w + 1.4 {
                let diag = (fx / wf + fy / hf) * 0.5;
                // Diagonal Fresnel specular: strong top-left & bottom-right catchlights, nearly invisible middle
                let fresnel = if diag < 0.35 {
                    0.72 * (1.0 - diag / 0.35).powf(1.4) + 0.05
                } else if diag > 0.65 {
                    0.62 * ((diag - 0.65) / 0.35).powf(1.4) + 0.05
                } else {
                    0.05
                };
                let cov = (1.0 - ((edge_dist - half_w).abs() / (half_w + 0.6))).clamp(0.0, 1.0);
                let a = fresnel * cov;
                if a > 0.004 {
                    let o = (row + px_i as usize) * 4;
                    let dst_a = px[o + 3] as f64 / 255.0;
                    let inv = 1.0 - a;
                    for c in 0..3 {
                        px[o + c] = (255.0 * a + px[o + c] as f64 * inv).clamp(0.0, 255.0).round() as u8;
                    }
                    px[o + 3] = ((a + dst_a * inv) * 255.0).clamp(0.0, 255.0).round() as u8;
                }
            }
        }
    }
}

/// Fills the panel with a smooth top-down feathered dark glass tint (`liquid-glass.md` §2.4):
/// Keep the reading column dark up to the bottom margin.
fn fill_feathered_glass(px: &mut [u8], w: i32, h: i32, top_a: f64, floor_a: f64) {
    if w <= 0 || h <= 0 {
        return;
    }
    let hf = h.max(1) as f64;
    for py in 0..h {
        let y = py as f64 / hf;
        let t = ((y - 0.12) / 0.64).clamp(0.0, 1.0);
        let smooth = t * t * (3.0 - 2.0 * t);
        let lip = ((y - 0.97) / 0.03).clamp(0.0, 1.0);
        let a = top_a + (floor_a - top_a) * smooth - 0.36 * lip * lip;
        let alpha_u8 = (a * 255.0).clamp(0.0, 255.0).round() as u8;
        let b = (10.0 * smooth * a).round() as u8;
        let g = (7.0 * smooth * a).round() as u8;
        let r = (4.0 * smooth * a).round() as u8;
        let row = (py * w) as usize;
        for px_i in 0..w as usize {
            let o = (row + px_i) * 4;
            px[o] = b;
            px[o + 1] = g;
            px[o + 2] = r;
            px[o + 3] = alpha_u8;
        }
    }
}

/// Applies smooth anti-aliased rounded-corner masking so scrolled body and header pixels never bleed past `radius`.
fn clip_rounded_corners(px: &mut [u8], w: i32, h: i32, radius: i32) {
    if w <= 0 || h <= 0 || radius <= 1 {
        return;
    }
    let rad = (radius as f64).min(w as f64 * 0.5).min(h as f64 * 0.5);
    let band = (rad.ceil() as i32 + 1).min(w).min(h);
    let y_ranges = [0..band, (h - band).max(band)..h];
    for yr in y_ranges {
        for py in yr {
            let dy = (rad - py as f64 - 0.5).max(py as f64 + 0.5 - (h as f64 - rad)).max(0.0);
            if dy <= 0.0 {
                continue;
            }
            for xr in [0..band, (w - band).max(band)..w] {
                for px_i in xr {
                    let dx = (rad - px_i as f64 - 0.5).max(px_i as f64 + 0.5 - (w as f64 - rad)).max(0.0);
                    if dx <= 0.0 {
                        continue;
                    }
                    let cov = (rad + 0.5 - (dx * dx + dy * dy).sqrt()).clamp(0.0, 1.0);
                    if cov < 1.0 {
                        let o = ((py * w + px_i) * 4) as usize;
                        for ch in &mut px[o..o + 4] {
                            *ch = (*ch as f64 * cov).round() as u8;
                        }
                    }
                }
            }
        }
    }
}

fn paint(canvas: &mut [u8], cw: i32, ch: i32, pieces: &[Piece], left: i32, top: i32) {
    for m in pieces {
        match m {
            Piece::Box { x, y, w, h, radius, color, alpha } =>
                fill(canvas, cw, ch, (left + x, top + y, *w, *h), *radius, *color, *alpha),
            Piece::Dot { cx, cy, r, color, alpha } =>
                circle(canvas, cw, ch, left as f64 + *cx, top as f64 + *cy, *r, *color, *alpha),
            Piece::Words { l, x, y, color } => tint(canvas, cw, ch, l, left + x, top + y, *color),
        }
    }
}

#[inline]
fn blend_premul_px(px: &mut [u8], w: i32, h: i32, x: i32, y: i32, rgb: Rgb, alpha: f64) {
    if x < 0 || y < 0 || x >= w || y >= h || alpha <= 0.002 {
        return;
    }
    let a = alpha.clamp(0.0, 1.0);
    let inv = 1.0 - a;
    let o = ((y * w + x) * 4) as usize;
    let dst_a = px[o + 3] as f64 / 255.0;
    px[o] = (rgb.2 as f64 * a + px[o] as f64 * inv).clamp(0.0, 255.0).round() as u8;
    px[o + 1] = (rgb.1 as f64 * a + px[o + 1] as f64 * inv).clamp(0.0, 255.0).round() as u8;
    px[o + 2] = (rgb.0 as f64 * a + px[o + 2] as f64 * inv).clamp(0.0, 255.0).round() as u8;
    px[o + 3] = ((a + dst_a * inv) * 255.0).clamp(0.0, 255.0).round() as u8;
}

/// Composites `OceanEngine` dot-matrix primitives directly into the premultiplied BGRA chat panel buffer.
fn paint_ocean_into_bgra(
    px: &mut [u8],
    w: i32,
    h: i32,
    scale: f64,
    cap: crate::island::RectF,
    rad: f64,
    eng: &crate::island::ocean::OceanEngine,
) {
    eng.visit(cap, rad, 1.0, |item| match item {
        crate::island::ocean::OceanDraw::Rect { rect: r, rgb, alpha: a } => {
            let x0 = (r.x * scale).floor().max(0.0) as i32;
            let y0 = (r.y * scale).floor().max(0.0) as i32;
            let x1 = ((r.x + r.w) * scale).ceil().min(w as f64) as i32;
            let y1 = ((r.y + r.h) * scale).ceil().min(h as f64) as i32;
            for py in y0..y1 {
                for px_i in x0..x1 {
                    blend_premul_px(px, w, h, px_i, py, rgb, a);
                }
            }
        }
        crate::island::ocean::OceanDraw::Glyph { ch, rect: r, rgb, alpha: a } => {
            let bits = crate::island::ocean::glyph_5x7(ch);
            let px_step = (scale * 0.95).round().max(1.0) as i32;
            let gw = 5 * px_step;
            let gh = 7 * px_step;
            let ox = ((r.x + r.w * 0.5) * scale).round() as i32 - gw / 2;
            let oy = ((r.y + r.h * 0.5) * scale).round() as i32 - gh / 2;
            for (row, &mask) in bits.iter().enumerate() {
                if mask == 0 {
                    continue;
                }
                for col in 0..5 {
                    if (mask & (1 << (4 - col))) != 0 {
                        let bx = ox + col * px_step;
                        let by = oy + row as i32 * px_step;
                        for dy in 0..px_step {
                            for dx in 0..px_step {
                                blend_premul_px(px, w, h, bx + dx, by + dy, rgb, a);
                            }
                        }
                    }
                }
            }
        }
    });
}
