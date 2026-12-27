//! Read-only visual guidance ("Guide / 只教不点") overlay protocol structures.
//!
//! Designed around fixed-capacity `Copy` value types so downstream 120fps Direct2D renderers
//! (such as `client/win`) can consume and swap `GuideOverlay` slots with zero heap allocations
//! on the render hot path.

use serde_json::{json, Value};

/// Maximum number of visual primitives in a single [`GuideOverlay`] frame.
pub const MAX_GUIDE_ITEMS: usize = 32;
/// Default overlay auto-expiration TTL (milliseconds).
pub const DEFAULT_GUIDE_TTL_MS: u64 = 5_000;

/// Compact 2D point in logical screen units (`Copy`, 8 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct PointF {
    pub x: f32,
    pub y: f32,
}

impl PointF {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Compact rectangle in logical screen units (`Copy`, 16 bytes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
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
}

/// Compact 32-bit RGBA color (`Copy`, 4 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ColorRgba {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl ColorRgba {
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    pub const ACCENT: Self = Self::new(56, 189, 248, 255);
    pub const BADGE_BG: Self = Self::new(24, 30, 40, 235);
    pub const BADGE_FG: Self = Self::new(248, 250, 252, 255);

    pub fn to_json(self) -> Value {
        json!([self.r, self.g, self.b, self.a])
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let arr = v.as_array()?;
        if arr.len() < 3 {
            return None;
        }
        let c = |idx: usize, def: u8| {
            arr.get(idx)
                .and_then(Value::as_u64)
                .map(|n| n.min(255) as u8)
                .unwrap_or(def)
        };
        Some(Self::new(c(0, 0), c(1, 0), c(2, 0), c(3, 255)))
    }
}

/// Stack-allocated UTF-8 text buffer (`Copy`, zero heap allocation).
///
/// Always maintains valid UTF-8 by truncating cleanly on a character boundary if the input
/// exceeds `N` bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct InlineText<const N: usize> {
    bytes: [u8; N],
    len: u16,
}

impl<const N: usize> Default for InlineText<N> {
    fn default() -> Self {
        Self::empty()
    }
}

impl<const N: usize> std::fmt::Debug for InlineText<N> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("InlineText").field(&self.as_str()).finish()
    }
}

impl<const N: usize> InlineText<N> {
    pub const fn empty() -> Self {
        Self {
            bytes: [0u8; N],
            len: 0,
        }
    }

    /// Construct from `&str`, truncating cleanly at a UTF-8 char boundary if longer than `N` bytes.
    pub fn from_str_trunc(s: &str) -> Self {
        let mut out = Self::empty();
        out.set(s);
        out
    }

    /// Replace buffer contents in place with zero heap allocation.
    pub fn set(&mut self, s: &str) {
        let mut end = s.len().min(N);
        while end > 0 && !s.is_char_boundary(end) {
            end -= 1;
        }
        self.bytes[..end].copy_from_slice(&s.as_bytes()[..end]);
        self.len = end as u16;
    }

    #[inline]
    pub fn as_str(&self) -> &str {
        let len = (self.len as usize).min(N);
        std::str::from_utf8(&self.bytes[..len]).unwrap_or("")
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len as usize
    }
}

/// Highlighted bounding box drawn around a UI target in Guide mode.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HighlightBox {
    pub rect: RectF,
    pub color: ColorRgba,
    pub stroke_width: f32,
    pub corner_radius: f32,
    pub label: InlineText<64>,
}

impl HighlightBox {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self {
            rect: RectF::new(x, y, w, h),
            color: ColorRgba::ACCENT,
            stroke_width: 2.0,
            corner_radius: 6.0,
            label: InlineText::empty(),
        }
    }

    pub fn with_label(mut self, label: &str) -> Self {
        self.label.set(label);
        self
    }

    pub fn to_json(&self) -> Value {
        json!({
            "kind": "highlight",
            "rect": [self.rect.x, self.rect.y, self.rect.w, self.rect.h],
            "color": self.color.to_json(),
            "stroke_width": self.stroke_width,
            "corner_radius": self.corner_radius,
            "label": self.label.as_str(),
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let rect = v.get("rect")?.as_array()?;
        if rect.len() < 4 {
            return None;
        }
        let mut h = Self::new(
            rect[0].as_f64()? as f32,
            rect[1].as_f64()? as f32,
            rect[2].as_f64()? as f32,
            rect[3].as_f64()? as f32,
        );
        if let Some(c) = v.get("color").and_then(ColorRgba::from_json) {
            h.color = c;
        }
        if let Some(sw) = v.get("stroke_width").and_then(Value::as_f64) {
            h.stroke_width = sw as f32;
        }
        if let Some(cr) = v.get("corner_radius").and_then(Value::as_f64) {
            h.corner_radius = cr as f32;
        }
        if let Some(lbl) = v.get("label").and_then(Value::as_str) {
            h.label.set(lbl);
        }
        Some(h)
    }
}

/// Directional pointer arrow guiding the user's attention to a control.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Arrow {
    pub from: PointF,
    pub to: PointF,
    pub color: ColorRgba,
    pub stroke_width: f32,
    pub head_size: f32,
}

impl Arrow {
    pub fn new(from: PointF, to: PointF) -> Self {
        Self {
            from,
            to,
            color: ColorRgba::ACCENT,
            stroke_width: 2.5,
            head_size: 10.0,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "kind": "arrow",
            "from": [self.from.x, self.from.y],
            "to": [self.to.x, self.to.y],
            "color": self.color.to_json(),
            "stroke_width": self.stroke_width,
            "head_size": self.head_size,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let from = v.get("from")?.as_array()?;
        let to = v.get("to")?.as_array()?;
        if from.len() < 2 || to.len() < 2 {
            return None;
        }
        let mut a = Self::new(
            PointF::new(from[0].as_f64()? as f32, from[1].as_f64()? as f32),
            PointF::new(to[0].as_f64()? as f32, to[1].as_f64()? as f32),
        );
        if let Some(c) = v.get("color").and_then(ColorRgba::from_json) {
            a.color = c;
        }
        if let Some(sw) = v.get("stroke_width").and_then(Value::as_f64) {
            a.stroke_width = sw as f32;
        }
        if let Some(hs) = v.get("head_size").and_then(Value::as_f64) {
            a.head_size = hs as f32;
        }
        Some(a)
    }
}

/// Numbered Set-of-Mark badge (e.g., "1", "2", "3" for voice disambiguation like "点 2 号").
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberBadge {
    pub number: u16,
    pub anchor: PointF,
    pub radius: f32,
    pub bg: ColorRgba,
    pub fg: ColorRgba,
    pub label: InlineText<48>,
}

impl NumberBadge {
    pub fn new(number: u16, anchor: PointF) -> Self {
        Self {
            number,
            anchor,
            radius: 12.0,
            bg: ColorRgba::BADGE_BG,
            fg: ColorRgba::BADGE_FG,
            label: InlineText::empty(),
        }
    }

    pub fn with_label(mut self, label: &str) -> Self {
        self.label.set(label);
        self
    }

    pub fn to_json(&self) -> Value {
        json!({
            "kind": "badge",
            "number": self.number,
            "anchor": [self.anchor.x, self.anchor.y],
            "radius": self.radius,
            "bg": self.bg.to_json(),
            "fg": self.fg.to_json(),
            "label": self.label.as_str(),
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let number = v.get("number")?.as_u64()?.min(u16::MAX as u64) as u16;
        let anchor = v.get("anchor")?.as_array()?;
        if anchor.len() < 2 {
            return None;
        }
        let mut b = Self::new(
            number,
            PointF::new(anchor[0].as_f64()? as f32, anchor[1].as_f64()? as f32),
        );
        if let Some(r) = v.get("radius").and_then(Value::as_f64) {
            b.radius = r as f32;
        }
        if let Some(bg) = v.get("bg").and_then(ColorRgba::from_json) {
            b.bg = bg;
        }
        if let Some(fg) = v.get("fg").and_then(ColorRgba::from_json) {
            b.fg = fg;
        }
        if let Some(lbl) = v.get("label").and_then(Value::as_str) {
            b.label.set(lbl);
        }
        Some(b)
    }
}

/// One visual guide primitive (`Copy`, zero heap allocation).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum GuideItem {
    Highlight(HighlightBox),
    Arrow(Arrow),
    Badge(NumberBadge),
}

impl GuideItem {
    pub fn to_json(&self) -> Value {
        match self {
            GuideItem::Highlight(h) => h.to_json(),
            GuideItem::Arrow(a) => a.to_json(),
            GuideItem::Badge(b) => b.to_json(),
        }
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        match v.get("kind")?.as_str()? {
            "highlight" => HighlightBox::from_json(v).map(GuideItem::Highlight),
            "arrow" => Arrow::from_json(v).map(GuideItem::Arrow),
            "badge" => NumberBadge::from_json(v).map(GuideItem::Badge),
            _ => None,
        }
    }
}

/// Read-only visual guidance frame with snapshot generation binding, target window identity,
/// short hint text, and auto-expiring TTL.
///
/// Entirely `Copy` and fixed-size so rendering code can double-buffer or preallocate it with
/// zero heap allocation per frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct GuideOverlay {
    pub snapshot_gen: u64,
    pub target_window_id: InlineText<64>,
    pub hint: InlineText<160>,
    pub created_at_ms: u64,
    pub ttl_ms: u64,
    items: [Option<GuideItem>; MAX_GUIDE_ITEMS],
    len: u8,
}

impl Default for GuideOverlay {
    fn default() -> Self {
        Self::new(0, "", 0, DEFAULT_GUIDE_TTL_MS)
    }
}

impl GuideOverlay {
    pub fn new(snapshot_gen: u64, target_window_id: &str, created_at_ms: u64, ttl_ms: u64) -> Self {
        Self {
            snapshot_gen,
            target_window_id: InlineText::from_str_trunc(target_window_id),
            hint: InlineText::empty(),
            created_at_ms,
            ttl_ms,
            items: [None; MAX_GUIDE_ITEMS],
            len: 0,
        }
    }

    pub fn with_hint(mut self, hint: &str) -> Self {
        self.hint.set(hint);
        self
    }

    /// Clear all items and hint text in place without reallocating.
    pub fn clear(&mut self) {
        for slot in &mut self.items[..self.len as usize] {
            *slot = None;
        }
        self.len = 0;
        self.hint.set("");
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.len as usize
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len == 0 && self.hint.is_empty()
    }

    /// Append a visual item; returns `false` if [`MAX_GUIDE_ITEMS`] capacity is reached.
    pub fn push(&mut self, item: GuideItem) -> bool {
        let idx = self.len as usize;
        if idx >= MAX_GUIDE_ITEMS {
            return false;
        }
        self.items[idx] = Some(item);
        self.len += 1;
        true
    }

    pub fn push_highlight(&mut self, highlight: HighlightBox) -> bool {
        self.push(GuideItem::Highlight(highlight))
    }

    pub fn push_arrow(&mut self, arrow: Arrow) -> bool {
        self.push(GuideItem::Arrow(arrow))
    }

    pub fn push_badge(&mut self, badge: NumberBadge) -> bool {
        self.push(GuideItem::Badge(badge))
    }

    /// Zero-allocation iterator over active guide primitives.
    pub fn items(&self) -> impl Iterator<Item = &GuideItem> {
        self.items[..self.len as usize].iter().filter_map(Option::as_ref)
    }

    /// Remaining milliseconds before auto-expiration (`0` when expired).
    #[inline]
    pub fn remaining_ms(&self, now_ms: u64) -> u64 {
        let expires_at = self.created_at_ms.saturating_add(self.ttl_ms);
        expires_at.saturating_sub(now_ms)
    }

    /// Whether the overlay's TTL has elapsed at `now_ms`.
    #[inline]
    pub fn is_expired(&self, now_ms: u64) -> bool {
        if self.ttl_ms == 0 {
            return true;
        }
        now_ms >= self.created_at_ms.saturating_add(self.ttl_ms)
    }

    /// Validate that this overlay is still fresh and bound to the live snapshot and focused window.
    ///
    /// If `target_window_id` is non-empty, `active_window_id` must match exactly.
    /// If `snapshot_gen` is non-zero, `current_snapshot_gen` must match exactly.
    pub fn is_valid_for(&self, now_ms: u64, current_snapshot_gen: u64, active_window_id: &str) -> bool {
        if self.is_expired(now_ms) {
            return false;
        }
        if self.snapshot_gen != 0 && self.snapshot_gen != current_snapshot_gen {
            return false;
        }
        if !self.target_window_id.is_empty() && self.target_window_id.as_str() != active_window_id {
            return false;
        }
        true
    }

    /// Lookup a [`NumberBadge`] by its spoken Set-of-Mark number (e.g., "点 2 号").
    pub fn find_badge(&self, number: u16) -> Option<&NumberBadge> {
        self.items().find_map(|item| match item {
            GuideItem::Badge(b) if b.number == number => Some(b),
            _ => None,
        })
    }

    /// Serialize to JSON for protocol transport (`POST /show` or IPC).
    pub fn to_json(&self) -> Value {
        let items: Vec<Value> = self.items().map(GuideItem::to_json).collect();
        json!({
            "snapshot_gen": self.snapshot_gen,
            "target_window_id": self.target_window_id.as_str(),
            "hint": self.hint.as_str(),
            "created_at_ms": self.created_at_ms,
            "ttl_ms": self.ttl_ms,
            "items": items,
        })
    }

    /// Deserialize from protocol JSON.
    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let snapshot_gen = obj.get("snapshot_gen").and_then(Value::as_u64).unwrap_or(0);
        let target_window_id = obj.get("target_window_id").and_then(Value::as_str).unwrap_or("");
        let created_at_ms = obj.get("created_at_ms").and_then(Value::as_u64).unwrap_or(0);
        let ttl_ms = obj
            .get("ttl_ms")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_GUIDE_TTL_MS);
        let mut overlay = Self::new(snapshot_gen, target_window_id, created_at_ms, ttl_ms);
        if let Some(hint) = obj.get("hint").and_then(Value::as_str) {
            overlay.hint.set(hint);
        }
        if let Some(arr) = obj.get("items").and_then(Value::as_array) {
            for item_val in arr {
                if let Some(item) = GuideItem::from_json(item_val) {
                    if !overlay.push(item) {
                        break;
                    }
                }
            }
        }
        Some(overlay)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_text_truncates_utf8_cleanly() {
        let t: InlineText<7> = InlineText::from_str_trunc("你好世界");
        // Each Chinese char is 3 bytes -> 2 chars fit in 7 bytes (6 bytes).
        assert_eq!(t.as_str(), "你好");
        assert_eq!(t.len(), 6);
    }

    #[test]
    fn guide_overlay_is_copy_and_roundtrips_json() {
        let mut overlay = GuideOverlay::new(42, "0x00010203", 1_000, 4_000).with_hint("请点击 2 号按钮完成保存");
        assert!(overlay.push_highlight(HighlightBox::new(100.0, 200.0, 80.0, 32.0).with_label("保存")));
        assert!(overlay.push_arrow(Arrow::new(PointF::new(50.0, 180.0), PointF::new(100.0, 216.0))));
        assert!(overlay.push_badge(NumberBadge::new(2, PointF::new(100.0, 200.0)).with_label("保存")));

        // Copy semantics ensure zero heap allocation on render slot swaps.
        let copy_slot = overlay;
        assert_eq!(copy_slot.len(), 3);
        assert_eq!(copy_slot.find_badge(2).unwrap().label.as_str(), "保存");
        assert!(copy_slot.find_badge(9).is_none());

        let json_val = overlay.to_json();
        let parsed = GuideOverlay::from_json(&json_val).unwrap();
        assert_eq!(parsed, overlay);
    }

    #[test]
    fn guide_overlay_enforces_ttl_snapshot_gen_and_window_binding() {
        let overlay = GuideOverlay::new(7, "0x00000001", 10_000, 3_000);
        assert!(!overlay.is_expired(12_999));
        assert!(overlay.is_expired(13_000));
        assert_eq!(overlay.remaining_ms(12_250), 750);
        assert_eq!(overlay.remaining_ms(15_000), 0);

        assert!(overlay.is_valid_for(11_000, 7, "0x00000001"));
        assert!(!overlay.is_valid_for(13_000, 7, "0x00000001")); // expired
        assert!(!overlay.is_valid_for(11_000, 8, "0x00000001")); // stale generation
        assert!(!overlay.is_valid_for(11_000, 7, "0x00000002")); // switched window
    }

    #[test]
    fn guide_overlay_caps_items_at_fixed_capacity() {
        let mut overlay = GuideOverlay::default();
        for i in 0..MAX_GUIDE_ITEMS {
            assert!(overlay.push_badge(NumberBadge::new(i as u16 + 1, PointF::new(i as f32, 0.0))));
        }
        assert!(!overlay.push_badge(NumberBadge::new(99, PointF::new(0.0, 0.0))));
        assert_eq!(overlay.len(), MAX_GUIDE_ITEMS);

        overlay.clear();
        assert!(overlay.is_empty());
        assert_eq!(overlay.len(), 0);
    }
}
