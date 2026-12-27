//! Multi-monitor mixed-DPI unified coordinate geometry and lossless native-pixel close-up crop.
//!
//! Handles arbitrary monitor arrangements including secondary monitors to the left or above the
//! primary monitor (negative coordinates) and mixed DPI scaling (100% / 125% / 150% / 200%),
//! exposes a topology fingerprint that invalidates stale action coordinates on display changes,
//! and crops lossless native-pixel close-ups directly from full-resolution `Frame` buffers with
//! exact `f64` coordinate reverse-mapping and strict half-open right/bottom boundary clamping.

use crate::frame::Frame;
use serde_json::{json, Value};
use std::collections::VecDeque;

/// Physical monitor descriptor in virtual desktop pixel coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorRect {
    pub id: String,
    pub origin_x: i32,
    pub origin_y: i32,
    pub width_px: u32,
    pub height_px: u32,
    pub scale: f64,
    pub primary: bool,
}

impl MonitorRect {
    pub fn new(
        id: impl Into<String>,
        origin_x: i32,
        origin_y: i32,
        width_px: u32,
        height_px: u32,
        scale: f64,
        primary: bool,
    ) -> Self {
        let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        Self {
            id: id.into(),
            origin_x,
            origin_y,
            width_px,
            height_px,
            scale: safe_scale,
            primary,
        }
    }

    #[inline]
    pub fn safe_scale(&self) -> f64 {
        if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        }
    }

    #[inline]
    pub fn right_px(&self) -> i64 {
        self.origin_x as i64 + self.width_px as i64
    }

    #[inline]
    pub fn bottom_px(&self) -> i64 {
        self.origin_y as i64 + self.height_px as i64
    }

    #[inline]
    pub fn logical_width(&self) -> f64 {
        self.width_px as f64 / self.safe_scale()
    }

    #[inline]
    pub fn logical_height(&self) -> f64 {
        self.height_px as f64 / self.safe_scale()
    }

    /// Half-open containment test in physical pixels: `[origin_x, right_px) x [origin_y, bottom_px)`.
    #[inline]
    pub fn contains_physical(&self, px: f64, py: f64) -> bool {
        if !px.is_finite() || !py.is_finite() || self.width_px == 0 || self.height_px == 0 {
            return false;
        }
        px >= self.origin_x as f64
            && px < self.right_px() as f64
            && py >= self.origin_y as f64
            && py < self.bottom_px() as f64
    }
}

/// Bounding box in physical virtual desktop pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundsPx {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
}

/// Bounding box in unified logical coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LogicalRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl LogicalRect {
    #[inline]
    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    #[inline]
    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }

    #[inline]
    pub fn contains(&self, lx: f64, ly: f64) -> bool {
        if !lx.is_finite() || !ly.is_finite() || self.width <= 0.0 || self.height <= 0.0 {
            return false;
        }
        lx >= self.x && lx < self.right() && ly >= self.y && ly < self.bottom()
    }
}

/// Unified multi-monitor virtual desktop supporting mixed DPI and negative origins.
///
/// Each monitor's logical origin is laid out seamlessly from the primary monitor (which starts at
/// `(0.0, 0.0)`) along adjacent physical edges, guaranteeing that:
/// - Monitors to the left or above the primary monitor map to negative logical coordinates;
/// - Adjacent monitors of different DPI scales never overlap in logical space;
/// - `logical_to_physical` and `physical_to_logical` are exact inverses within every monitor.
#[derive(Clone, Debug)]
pub struct VirtualDesktop {
    monitors: Vec<MonitorRect>,
    logical_rects: Vec<LogicalRect>,
    primary_index: usize,
}

impl VirtualDesktop {
    pub fn new(monitors: Vec<MonitorRect>) -> Self {
        if monitors.is_empty() {
            return Self {
                monitors,
                logical_rects: Vec::new(),
                primary_index: 0,
            };
        }

        let primary_index = monitors
            .iter()
            .position(|m| m.primary)
            .or_else(|| monitors.iter().position(|m| m.origin_x == 0 && m.origin_y == 0))
            .unwrap_or(0);

        let logical_rects = compute_logical_layout(&monitors, primary_index);
        Self {
            monitors,
            logical_rects,
            primary_index,
        }
    }

    pub fn monitors(&self) -> &[MonitorRect] {
        &self.monitors
    }

    pub fn primary(&self) -> Option<&MonitorRect> {
        self.monitors.get(self.primary_index)
    }

    pub fn logical_rect_of(&self, id: &str) -> Option<LogicalRect> {
        self.monitors
            .iter()
            .position(|m| m.id == id)
            .map(|i| self.logical_rects[i])
    }

    /// Physical bounding box covering every monitor in the virtual desktop.
    pub fn physical_bounds(&self) -> Option<BoundsPx> {
        if self.monitors.is_empty() {
            return None;
        }
        let min_x = self.monitors.iter().map(|m| m.origin_x as i64).min()?;
        let min_y = self.monitors.iter().map(|m| m.origin_y as i64).min()?;
        let max_x = self.monitors.iter().map(MonitorRect::right_px).max()?;
        let max_y = self.monitors.iter().map(MonitorRect::bottom_px).max()?;
        Some(BoundsPx {
            origin_x: min_x as i32,
            origin_y: min_y as i32,
            width: (max_x - min_x).max(0) as u32,
            height: (max_y - min_y).max(0) as u32,
        })
    }

    /// Unified logical bounding box covering every monitor.
    pub fn logical_bounds(&self) -> Option<LogicalRect> {
        if self.logical_rects.is_empty() {
            return None;
        }
        let min_x = self.logical_rects.iter().map(|r| r.x).fold(f64::INFINITY, f64::min);
        let min_y = self.logical_rects.iter().map(|r| r.y).fold(f64::INFINITY, f64::min);
        let max_x = self
            .logical_rects
            .iter()
            .map(LogicalRect::right)
            .fold(f64::NEG_INFINITY, f64::max);
        let max_y = self
            .logical_rects
            .iter()
            .map(LogicalRect::bottom)
            .fold(f64::NEG_INFINITY, f64::max);
        Some(LogicalRect {
            x: min_x,
            y: min_y,
            width: (max_x - min_x).max(0.0),
            height: (max_y - min_y).max(0.0),
        })
    }

    /// Locate the monitor containing physical pixel coordinate `(px, py)` (half-open bounds).
    pub fn monitor_at_point(&self, px: f64, py: f64) -> Option<&MonitorRect> {
        self.monitors.iter().find(|m| m.contains_physical(px, py))
    }

    /// Locate the monitor containing logical coordinate `(lx, ly)` (half-open bounds).
    pub fn monitor_at_logical_point(&self, lx: f64, ly: f64) -> Option<&MonitorRect> {
        self.logical_rects
            .iter()
            .position(|r| r.contains(lx, ly))
            .map(|i| &self.monitors[i])
    }

    /// Convert a unified logical coordinate `(lx, ly)` to physical virtual desktop pixels.
    ///
    /// Uses the containing monitor's exact DPI scale; for boundary/out-of-bounds points,
    /// falls back to the nearest monitor so edge hits remain continuous.
    pub fn logical_to_physical(&self, lx: f64, ly: f64) -> Option<(f64, f64)> {
        if self.monitors.is_empty() || !lx.is_finite() || !ly.is_finite() {
            return None;
        }
        let idx = self
            .logical_rects
            .iter()
            .position(|r| r.contains(lx, ly))
            .unwrap_or_else(|| self.nearest_logical_monitor(lx, ly));
        let m = &self.monitors[idx];
        let lr = self.logical_rects[idx];
        let scale = m.safe_scale();
        let px = m.origin_x as f64 + (lx - lr.x) * scale;
        let py = m.origin_y as f64 + (ly - lr.y) * scale;
        Some((px, py))
    }

    /// Convert a physical virtual desktop pixel coordinate `(px, py)` to unified logical units.
    pub fn physical_to_logical(&self, px: f64, py: f64) -> Option<(f64, f64)> {
        if self.monitors.is_empty() || !px.is_finite() || !py.is_finite() {
            return None;
        }
        let idx = self
            .monitors
            .iter()
            .position(|m| m.contains_physical(px, py))
            .unwrap_or_else(|| self.nearest_physical_monitor(px, py));
        let m = &self.monitors[idx];
        let lr = self.logical_rects[idx];
        let scale = m.safe_scale();
        let lx = lr.x + (px - m.origin_x as f64) / scale;
        let ly = lr.y + (py - m.origin_y as f64) / scale;
        Some((lx, ly))
    }

    /// Deterministic 64-bit topology fingerprint (FNV-1a over sorted monitor descriptors).
    ///
    /// Changes immediately whenever monitors are added/removed, moved, resized, rescaled,
    /// or when the primary flag changes.
    pub fn topology_hash(&self) -> u64 {
        let mut order: Vec<usize> = (0..self.monitors.len()).collect();
        order.sort_by(|&a, &b| {
            let (ma, mb) = (&self.monitors[a], &self.monitors[b]);
            (ma.origin_x, ma.origin_y, ma.width_px, ma.height_px, &ma.id)
                .cmp(&(mb.origin_x, mb.origin_y, mb.width_px, mb.height_px, &mb.id))
        });

        let mut h: u64 = 0xcbf29ce484222325;
        let mix = |hash: &mut u64, bytes: &[u8]| {
            for &b in bytes {
                *hash ^= b as u64;
                *hash = hash.wrapping_mul(0x100000001b3);
            }
        };

        mix(&mut h, &(self.monitors.len() as u64).to_le_bytes());
        for idx in order {
            let m = &self.monitors[idx];
            mix(&mut h, &(m.id.len() as u64).to_le_bytes());
            mix(&mut h, m.id.as_bytes());
            mix(&mut h, &m.origin_x.to_le_bytes());
            mix(&mut h, &m.origin_y.to_le_bytes());
            mix(&mut h, &m.width_px.to_le_bytes());
            mix(&mut h, &m.height_px.to_le_bytes());
            mix(&mut h, &m.safe_scale().to_bits().to_le_bytes());
            mix(&mut h, &[u8::from(m.primary)]);
        }
        h
    }

    fn nearest_logical_monitor(&self, lx: f64, ly: f64) -> usize {
        let mut best = self.primary_index;
        let mut best_dist = f64::INFINITY;
        for (i, r) in self.logical_rects.iter().enumerate() {
            let dx = if lx < r.x {
                r.x - lx
            } else if lx > r.right() {
                lx - r.right()
            } else {
                0.0
            };
            let dy = if ly < r.y {
                r.y - ly
            } else if ly > r.bottom() {
                ly - r.bottom()
            } else {
                0.0
            };
            let d2 = dx * dx + dy * dy;
            if d2 < best_dist {
                best_dist = d2;
                best = i;
            }
        }
        best
    }

    fn nearest_physical_monitor(&self, px: f64, py: f64) -> usize {
        let mut best = self.primary_index;
        let mut best_dist = f64::INFINITY;
        for (i, m) in self.monitors.iter().enumerate() {
            let x0 = m.origin_x as f64;
            let y0 = m.origin_y as f64;
            let x1 = m.right_px() as f64;
            let y1 = m.bottom_px() as f64;
            let dx = if px < x0 {
                x0 - px
            } else if px > x1 {
                px - x1
            } else {
                0.0
            };
            let dy = if py < y0 {
                y0 - py
            } else if py > y1 {
                py - y1
            } else {
                0.0
            };
            let d2 = dx * dx + dy * dy;
            if d2 < best_dist {
                best_dist = d2;
                best = i;
            }
        }
        best
    }
}

fn spans_overlap(a0: i64, a1: i64, b0: i64, b1: i64) -> bool {
    a0 < b1 && b0 < a1
}

/// Lay out monitors in unified logical space starting from `primary_index` at `(0.0, 0.0)`.
fn compute_logical_layout(monitors: &[MonitorRect], primary_index: usize) -> Vec<LogicalRect> {
    let n = monitors.len();
    let mut placed = vec![false; n];
    let mut rects = vec![
        LogicalRect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        };
        n
    ];

    let primary = &monitors[primary_index];
    rects[primary_index] = LogicalRect {
        x: 0.0,
        y: 0.0,
        width: primary.logical_width(),
        height: primary.logical_height(),
    };
    placed[primary_index] = true;

    let mut queue = VecDeque::new();
    queue.push_back(primary_index);

    while let Some(i) = queue.pop_front() {
        let a = &monitors[i];
        let ar = rects[i];
        let a_scale = a.safe_scale();

        for j in 0..n {
            if placed[j] {
                continue;
            }
            let b = &monitors[j];
            let bw = b.logical_width();
            let bh = b.logical_height();

            let horizontal_adj = spans_overlap(a.origin_y as i64, a.bottom_px(), b.origin_y as i64, b.bottom_px());
            let vertical_adj = spans_overlap(a.origin_x as i64, a.right_px(), b.origin_x as i64, b.right_px());

            if horizontal_adj && b.origin_x as i64 == a.right_px() {
                rects[j] = LogicalRect {
                    x: ar.right(),
                    y: ar.y + (b.origin_y as i64 - a.origin_y as i64) as f64 / a_scale,
                    width: bw,
                    height: bh,
                };
                placed[j] = true;
                queue.push_back(j);
            } else if horizontal_adj && b.right_px() == a.origin_x as i64 {
                rects[j] = LogicalRect {
                    x: ar.x - bw,
                    y: ar.y + (b.origin_y as i64 - a.origin_y as i64) as f64 / a_scale,
                    width: bw,
                    height: bh,
                };
                placed[j] = true;
                queue.push_back(j);
            } else if vertical_adj && b.origin_y as i64 == a.bottom_px() {
                rects[j] = LogicalRect {
                    x: ar.x + (b.origin_x as i64 - a.origin_x as i64) as f64 / a_scale,
                    y: ar.bottom(),
                    width: bw,
                    height: bh,
                };
                placed[j] = true;
                queue.push_back(j);
            } else if vertical_adj && b.bottom_px() == a.origin_y as i64 {
                rects[j] = LogicalRect {
                    x: ar.x + (b.origin_x as i64 - a.origin_x as i64) as f64 / a_scale,
                    y: ar.y - bh,
                    width: bw,
                    height: bh,
                };
                placed[j] = true;
                queue.push_back(j);
            }
        }
    }

    // Fallback for any disconnected/gapped monitors: project relative to primary using primary scale.
    let base_scale = primary.safe_scale();
    for j in 0..n {
        if !placed[j] {
            let b = &monitors[j];
            rects[j] = LogicalRect {
                x: (b.origin_x as i64 - primary.origin_x as i64) as f64 / base_scale,
                y: (b.origin_y as i64 - primary.origin_y as i64) as f64 / base_scale,
                width: b.logical_width(),
                height: b.logical_height(),
            };
            placed[j] = true;
        }
    }

    rects
}

/// Largest finite `f64` strictly less than `x` (handles positive, zero, and negative values).
#[inline]
fn next_down_f64(x: f64) -> f64 {
    if x.is_nan() || x == f64::NEG_INFINITY {
        return x;
    }
    if x == 0.0 {
        return -f64::from_bits(1);
    }
    let bits = x.to_bits();
    if x > 0.0 {
        f64::from_bits(bits - 1)
    } else {
        f64::from_bits(bits + 1)
    }
}

/// Clamp `origin + delta` strictly inside the half-open interval `[origin, origin + span)`.
#[inline]
fn clamp_half_open_in_range(origin: f64, delta: f64, span: f64) -> f64 {
    if !delta.is_finite() || delta <= 0.0 || !span.is_finite() || span <= 0.0 {
        return origin;
    }
    let upper = origin + span;
    let candidate = origin + delta;
    if candidate < upper {
        candidate
    } else {
        let below = next_down_f64(upper);
        if below >= origin && below < upper {
            below
        } else {
            origin
        }
    }
}

/// Lossless native-pixel close-up crop cut directly from a full-resolution `Frame`.
///
/// Preserves exact `f64` physical and logical origins and DPI scale so clicks predicted inside the
/// close-up image reverse-map back to exact screen coordinates without compounding rounding errors.
#[derive(Clone)]
pub struct CloseupCrop {
    pub frame: Frame,
    /// Physical virtual desktop pixel origin of crop pixel `(0, 0)` (may be negative on left/top monitors).
    pub origin_px_x: f64,
    pub origin_px_y: f64,
    /// Pixel origin of the crop inside the source `Frame` buffer.
    pub frame_origin_x: usize,
    pub frame_origin_y: usize,
    /// Unified logical screen coordinate of crop pixel `(0, 0)`.
    pub origin_logical_x: f64,
    pub origin_logical_y: f64,
    /// DPI scale (physical pixels per logical unit) of the cropped region.
    pub scale: f64,
    /// Ratio of crop pixels to source physical pixels (always `1.0` for lossless native crops).
    pub crop_scale_x: f64,
    pub crop_scale_y: f64,
}

impl CloseupCrop {
    /// Cut a lossless native-pixel close-up using a physical virtual-desktop rectangle.
    ///
    /// `frame_desktop_origin` is the physical virtual-desktop pixel coordinate of `source` pixel `(0, 0)`
    /// (for a single primary screen this is `(0, 0)`; for a virtual desktop with a left/top monitor it is
    /// `(bounds.origin_x, bounds.origin_y)`).
    pub fn from_physical(
        source: &Frame,
        frame_desktop_origin: (i32, i32),
        req_px_x: f64,
        req_px_y: f64,
        req_px_w: f64,
        req_px_h: f64,
        scale: f64,
        origin_logical_override: Option<(f64, f64)>,
    ) -> Result<Self, String> {
        if !req_px_x.is_finite()
            || !req_px_y.is_finite()
            || !req_px_w.is_finite()
            || !req_px_h.is_finite()
            || req_px_w <= 0.0
            || req_px_h <= 0.0
        {
            return Err("close-up request must have finite positive width and height".to_string());
        }
        let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };

        let rel_x0 = req_px_x - frame_desktop_origin.0 as f64;
        let rel_y0 = req_px_y - frame_desktop_origin.1 as f64;
        let rel_x1 = rel_x0 + req_px_w;
        let rel_y1 = rel_y0 + req_px_h;

        let fw = source.width as f64;
        let fh = source.height as f64;
        let x0 = rel_x0.floor().clamp(0.0, fw) as usize;
        let y0 = rel_y0.floor().clamp(0.0, fh) as usize;
        let x1 = rel_x1.ceil().clamp(0.0, fw) as usize;
        let y1 = rel_y1.ceil().clamp(0.0, fh) as usize;

        if x0 >= x1 || y0 >= y1 {
            return Err("close-up region does not intersect the captured frame".to_string());
        }

        let crop_w = x1 - x0;
        let crop_h = y1 - y0;
        let mut pixels = vec![0u8; crop_w * crop_h * 4];
        let src_stride = source.width * 4;
        let dst_stride = crop_w * 4;
        for row in 0..crop_h {
            let s = (y0 + row) * src_stride + x0 * 4;
            let d = row * dst_stride;
            pixels[d..d + dst_stride].copy_from_slice(&source.pixels[s..s + dst_stride]);
        }

        let origin_px_x = frame_desktop_origin.0 as f64 + x0 as f64;
        let origin_px_y = frame_desktop_origin.1 as f64 + y0 as f64;
        let (origin_logical_x, origin_logical_y) = origin_logical_override.unwrap_or((
            origin_px_x / safe_scale,
            origin_px_y / safe_scale,
        ));

        let frame = Frame::new(crop_w, crop_h, pixels)?;
        Ok(Self {
            frame,
            origin_px_x,
            origin_px_y,
            frame_origin_x: x0,
            frame_origin_y: y0,
            origin_logical_x,
            origin_logical_y,
            scale: safe_scale,
            crop_scale_x: 1.0,
            crop_scale_y: 1.0,
        })
    }

    /// Cut a lossless native-pixel close-up from a full-resolution virtual desktop `Frame`
    /// given a unified logical rectangle `(lx, ly, lw, lh)`.
    pub fn from_logical(
        source: &Frame,
        desktop: &VirtualDesktop,
        lx: f64,
        ly: f64,
        lw: f64,
        lh: f64,
    ) -> Result<Self, String> {
        if !lx.is_finite() || !ly.is_finite() || !lw.is_finite() || !lh.is_finite() || lw <= 0.0 || lh <= 0.0 {
            return Err("close-up logical region must have finite positive width and height".to_string());
        }
        let bounds = desktop
            .physical_bounds()
            .ok_or_else(|| "virtual desktop has no monitors".to_string())?;
        let center_x = lx + lw * 0.5;
        let center_y = ly + lh * 0.5;
        let (px0, py0) = desktop
            .logical_to_physical(lx, ly)
            .ok_or_else(|| "failed to map close-up origin to physical space".to_string())?;
        let (px1, py1) = desktop
            .logical_to_physical(lx + lw, ly + lh)
            .ok_or_else(|| "failed to map close-up extent to physical space".to_string())?;

        let scale = desktop
            .monitor_at_logical_point(center_x, center_y)
            .or_else(|| desktop.monitor_at_logical_point(lx, ly))
            .or_else(|| desktop.primary())
            .map(MonitorRect::safe_scale)
            .unwrap_or(1.0);

        let crop = Self::from_physical(
            source,
            (bounds.origin_x, bounds.origin_y),
            px0.min(px1),
            py0.min(py1),
            (px1 - px0).abs(),
            (py1 - py0).abs(),
            scale,
            None,
        )?;
        let logical_origin = desktop
            .physical_to_logical(crop.origin_px_x, crop.origin_px_y)
            .unwrap_or((crop.origin_px_x / scale, crop.origin_px_y / scale));
        Ok(Self {
            origin_logical_x: logical_origin.0,
            origin_logical_y: logical_origin.1,
            ..crop
        })
    }

    /// Convenience helper for a single-screen frame whose top-left is `(0, 0)` at `scale`.
    pub fn from_single_screen_logical(
        source: &Frame,
        lx: f64,
        ly: f64,
        lw: f64,
        lh: f64,
        scale: f64,
    ) -> Result<Self, String> {
        let safe_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        Self::from_physical(
            source,
            (0, 0),
            lx * safe_scale,
            ly * safe_scale,
            lw * safe_scale,
            lh * safe_scale,
            safe_scale,
            None,
        )
    }

    /// Map a point `(crop_x, crop_y)` inside the close-up image back to exact physical screen pixels.
    ///
    /// Keeps full `f64` precision and enforces the half-open right/bottom boundary `[0, width) x [0, height)`.
    pub fn map_crop_point_to_physical(&self, crop_x: f64, crop_y: f64) -> (f64, f64) {
        let sx = if self.crop_scale_x > 0.0 { self.crop_scale_x } else { 1.0 };
        let sy = if self.crop_scale_y > 0.0 { self.crop_scale_y } else { 1.0 };
        let span_x = self.frame.width as f64 / sx;
        let span_y = self.frame.height as f64 / sy;
        let dx = if crop_x.is_finite() { crop_x / sx } else { 0.0 };
        let dy = if crop_y.is_finite() { crop_y / sy } else { 0.0 };
        (
            clamp_half_open_in_range(self.origin_px_x, dx, span_x),
            clamp_half_open_in_range(self.origin_px_y, dy, span_y),
        )
    }

    /// Map a point `(crop_x, crop_y)` inside the close-up image back to unified logical screen coordinates.
    ///
    /// Keeps full `f64` precision throughout and clamps right/bottom hits strictly inside the
    /// half-open crop extent so points on the far right/bottom edge never spill outside the crop.
    pub fn map_crop_point_to_screen(&self, crop_x: f64, crop_y: f64) -> (f64, f64) {
        let sx = if self.crop_scale_x > 0.0 { self.crop_scale_x } else { 1.0 };
        let sy = if self.crop_scale_y > 0.0 { self.crop_scale_y } else { 1.0 };
        let scale = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        let span_x = (self.frame.width as f64 / sx) / scale;
        let span_y = (self.frame.height as f64 / sy) / scale;
        let dx = if crop_x.is_finite() { (crop_x / sx) / scale } else { 0.0 };
        let dy = if crop_y.is_finite() { (crop_y / sy) / scale } else { 0.0 };
        (
            clamp_half_open_in_range(self.origin_logical_x, dx, span_x),
            clamp_half_open_in_range(self.origin_logical_y, dy, span_y),
        )
    }

    /// JSON metadata block returned alongside the encoded close-up image by `GET /closeup`.
    pub fn metadata_json(&self) -> Value {
        json!({
            "width": self.frame.width,
            "height": self.frame.height,
            "origin_px": [self.origin_px_x, self.origin_px_y],
            "origin_logical": [self.origin_logical_x, self.origin_logical_y],
            "scale": self.scale,
            "crop_scale": [self.crop_scale_x, self.crop_scale_y],
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient_frame(w: usize, h: usize) -> Frame {
        let mut pixels = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                pixels[i] = (x % 256) as u8;
                pixels[i + 1] = (y % 256) as u8;
                pixels[i + 2] = ((x + y) % 256) as u8;
                pixels[i + 3] = 255;
            }
        }
        Frame::new(w, h, pixels).unwrap()
    }

    fn mixed_dpi_three_monitors() -> VirtualDesktop {
        // Left secondary (100% DPI, negative X), Primary (150% DPI), Top secondary (125% DPI, negative Y),
        // Right secondary (200% DPI).
        VirtualDesktop::new(vec![
            MonitorRect::new("LEFT", -1920, 0, 1920, 1080, 1.0, false),
            MonitorRect::new("MAIN", 0, 0, 2560, 1440, 1.5, true),
            MonitorRect::new("TOP", 0, -1080, 1920, 1080, 1.25, false),
            MonitorRect::new("RIGHT", 2560, 0, 3840, 2160, 2.0, false),
        ])
    }

    #[test]
    fn mixed_dpi_negative_coordinates_roundtrip_precisely() {
        let vd = mixed_dpi_three_monitors();

        // Check bounds include negative X and negative Y.
        let pb = vd.physical_bounds().unwrap();
        assert_eq!(pb.origin_x, -1920);
        assert_eq!(pb.origin_y, -1080);
        assert_eq!(pb.width, 1920 + 2560 + 3840);
        assert_eq!(pb.height, 1080 + 2160);

        let samples = [
            (-960.5, 540.25, "LEFT"),
            (1200.75, 720.5, "MAIN"),
            (800.25, -500.5, "TOP"),
            (4000.5, 1000.25, "RIGHT"),
        ];

        for (px, py, expected_id) in samples {
            let m = vd.monitor_at_point(px, py).expect("monitor found");
            assert_eq!(m.id, expected_id);

            let (lx, ly) = vd.physical_to_logical(px, py).unwrap();
            let lm = vd.monitor_at_logical_point(lx, ly).expect("logical monitor found");
            assert_eq!(lm.id, expected_id);

            let (px2, py2) = vd.logical_to_physical(lx, ly).unwrap();
            assert!((px2 - px).abs() < 1e-9, "x mismatch on {expected_id}: {px2} vs {px}");
            assert!((py2 - py).abs() < 1e-9, "y mismatch on {expected_id}: {py2} vs {py}");
        }

        // Left & top monitors must produce strictly negative logical coords.
        let (lx_left, _) = vd.physical_to_logical(-500.0, 200.0).unwrap();
        assert!(lx_left < 0.0);
        let (_, ly_top) = vd.physical_to_logical(400.0, -300.0).unwrap();
        assert!(ly_top < 0.0);
    }

    #[test]
    fn topology_hash_changes_on_any_display_change_and_is_order_independent() {
        let m1 = MonitorRect::new("A", 0, 0, 2560, 1440, 1.5, true);
        let m2 = MonitorRect::new("B", -1920, 0, 1920, 1080, 1.0, false);

        let vd_ab = VirtualDesktop::new(vec![m1.clone(), m2.clone()]);
        let vd_ba = VirtualDesktop::new(vec![m2.clone(), m1.clone()]);
        assert_eq!(vd_ab.topology_hash(), vd_ba.topology_hash());

        // DPI change
        let mut m1_dpi = m1.clone();
        m1_dpi.scale = 1.25;
        assert_ne!(vd_ab.topology_hash(), VirtualDesktop::new(vec![m1_dpi, m2.clone()]).topology_hash());

        // Resolution change
        let mut m2_res = m2.clone();
        m2_res.width_px = 2560;
        assert_ne!(vd_ab.topology_hash(), VirtualDesktop::new(vec![m1.clone(), m2_res]).topology_hash());

        // Monitor removed
        assert_ne!(vd_ab.topology_hash(), VirtualDesktop::new(vec![m1]).topology_hash());
    }

    #[test]
    fn closeup_crop_is_lossless_and_reverse_maps_fractional_and_edge_points() {
        let vd = VirtualDesktop::new(vec![
            MonitorRect::new("LEFT", -100, 0, 100, 100, 1.0, false),
            MonitorRect::new("MAIN", 0, 0, 300, 200, 1.5, true),
        ]);
        // Full virtual desktop frame: width = 400 (x in [-100, 300)), height = 200 (y in [0, 200)).
        let full = gradient_frame(400, 200);

        // Request logical box on MAIN: x=20..60, y=10..50 at scale 1.5 -> physical [30..90, 15..75]
        // Inside frame (origin -100, 0): frame_x = 130..190, frame_y = 15..75.
        let crop = CloseupCrop::from_logical(&full, &vd, 20.0, 10.0, 40.0, 40.0).unwrap();
        assert_eq!(crop.frame.width, 60);
        assert_eq!(crop.frame.height, 60);
        assert_eq!(crop.frame_origin_x, 130);
        assert_eq!(crop.frame_origin_y, 15);
        assert_eq!(crop.origin_px_x, 30.0);
        assert_eq!(crop.origin_px_y, 15.0);

        // Verify lossless pixel fidelity at arbitrary interior pixel.
        let src_i = (15 + 7) * full.width * 4 + (130 + 11) * 4;
        let dst_i = 7 * crop.frame.width * 4 + 11 * 4;
        assert_eq!(&crop.frame.pixels[dst_i..dst_i + 4], &full.pixels[src_i..src_i + 4]);

        // Fractional interior point keeps f64 precision.
        let (sx, sy) = crop.map_crop_point_to_screen(15.75, 22.5);
        assert!((sx - (20.0 + 15.75 / 1.5)).abs() < 1e-12);
        assert!((sy - (10.0 + 22.5 / 1.5)).abs() < 1e-12);

        // Right/bottom open-interval boundary clamp: requesting exactly (width, height) stays strictly inside.
        let (edge_px_x, edge_px_y) = crop.map_crop_point_to_physical(60.0, 60.0);
        assert!(edge_px_x < 90.0 && edge_px_x > 89.999999);
        assert!(edge_px_y < 75.0 && edge_px_y > 74.999999);

        let (edge_sx, edge_sy) = crop.map_crop_point_to_screen(999.0, 999.0);
        assert!(edge_sx < 60.0 && edge_sx > 59.999999);
        assert!(edge_sy < 50.0 && edge_sy > 49.999999);

        // Negative or NaN crop coordinates clamp cleanly to origin.
        assert_eq!(crop.map_crop_point_to_screen(-5.0, f64::NAN), (20.0, 10.0));
    }

    #[test]
    fn closeup_crop_on_negative_left_monitor() {
        let vd = VirtualDesktop::new(vec![
            MonitorRect::new("LEFT", -200, 0, 200, 120, 1.0, false),
            MonitorRect::new("MAIN", 0, 0, 200, 120, 2.0, true),
        ]);
        let full = gradient_frame(400, 120);
        let crop = CloseupCrop::from_logical(&full, &vd, -80.0, 20.0, 40.0, 30.0).unwrap();
        assert_eq!(crop.origin_px_x, -80.0);
        assert_eq!(crop.origin_px_y, 20.0);
        assert_eq!(crop.frame_origin_x, 120);
        assert_eq!(crop.frame_origin_y, 20);
        let (sx, sy) = crop.map_crop_point_to_screen(10.5, 5.25);
        assert!((sx - (-69.5)).abs() < 1e-12);
        assert!((sy - 25.25).abs() < 1e-12);

        // Half-open right/bottom boundary on negative coordinates stays strictly inside [-80, -40) x [20, 50).
        let (ex, ey) = crop.map_crop_point_to_screen(40.0, 30.0);
        assert!(ex < -40.0 && ex > -40.000001);
        assert!(ey < 50.0 && ey > 49.999999);
    }
}
