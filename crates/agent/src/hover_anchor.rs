//! Hover-grounded deictic reference resolution ("point-and-act").
//!
//! Captures a short-lived anchor around the user's mouse cursor (`HoverAnchor`) with a default
//! `384x384` physical-pixel ROI crop that feeds directly into [`crate::geometry::CloseupCrop`],
//! eliminating 75%+ vision tokens compared to full-screen 1080p/2K/4K captures.
//!
//! Strict staleness validation rejects anchors after window switches, timeouts (default 4s),
//! clock skew, or cursor drift beyond `max_drift_px` so stale pointers never click the wrong spot.

use crate::frame::Frame;
use crate::geometry::{CloseupCrop, MonitorRect, VirtualDesktop};
use crate::privacy::RectPx;
use serde_json::{json, Value};

/// Default square ROI width & height around the hovered cursor in physical pixels (`384x384`).
pub const DEFAULT_ROI_SIZE_PX: i32 = 384;
/// Default maximum lifetime of a hover anchor before it expires (4 seconds).
pub const DEFAULT_MAX_AGE_MS: u64 = 4_000;
/// Default maximum Euclidean cursor drift in physical pixels before invalidation.
pub const DEFAULT_MAX_DRIFT_PX: i32 = 48;

/// Deictic user intent referencing the hovered screen location ("here / this").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeicticKind {
    /// Generic deictic reference to the cursor spot ("这里 / right here / under the cursor").
    PointHere,
    /// Explain, inspect, read, or translate what is under the cursor ("解释一下这里 / what is this").
    ExplainHere,
    /// Copy the text/object at the cursor ("复制这段 / copy this").
    CopyHere,
    /// Click, open, toggle, or select the control at the cursor ("点这里 / 打开这个 / click here").
    ClickHere,
    /// Edit, rewrite, replace, or type at the cursor ("编辑这里 / 在这里输入 / edit this").
    EditHere,
}

impl DeicticKind {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::PointHere => "point_here",
            Self::ExplainHere => "explain_here",
            Self::CopyHere => "copy_here",
            Self::ClickHere => "click_here",
            Self::EditHere => "edit_here",
        }
    }
}

/// Detailed match returned by [`detect_deictic_match`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeicticMatch {
    pub kind: DeicticKind,
    pub matched_phrase: &'static str,
}

/// Specific reason a [`HoverAnchor`] failed validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InvalidationReason {
    /// Active foreground window changed or window id is empty.
    WindowChanged {
        expected: String,
        actual: String,
    },
    /// Monotonic timestamp moved backwards relative to `captured_at_ms`.
    ClockSkew {
        captured_at_ms: u64,
        now_ms: u64,
    },
    /// Anchor age exceeded `max_age_ms`.
    Expired {
        age_ms: u64,
        max_age_ms: u64,
    },
    /// Cursor drifted further than `max_drift_px` physical pixels.
    CursorDrifted {
        drift_px: u32,
        max_drift_px: i32,
    },
}

/// Snapshot of the mouse hover target and local ROI crop captured when speech begins or triggers.
#[derive(Clone, Debug, PartialEq)]
pub struct HoverAnchor {
    pub captured_at_ms: u64,
    pub cursor_phys: (i32, i32),
    pub cursor_logical: (f64, f64),
    pub window_id: String,
    pub control_role: Option<String>,
    pub control_label: Option<String>,
    pub control_rect_phys: Option<RectPx>,
    pub roi_crop_rect_phys: RectPx,
}

impl HoverAnchor {
    /// Compute a physical-pixel ROI rectangle centered at `cursor_phys`.
    pub const fn centered_roi(cursor_phys: (i32, i32), width_px: i32, height_px: i32) -> RectPx {
        let w = if width_px > 0 { width_px } else { DEFAULT_ROI_SIZE_PX };
        let h = if height_px > 0 { height_px } else { DEFAULT_ROI_SIZE_PX };
        RectPx::new(
            cursor_phys.0.saturating_sub(w / 2),
            cursor_phys.1.saturating_sub(h / 2),
            w,
            h,
        )
    }

    /// Create a new hover anchor with the default `384x384` centered ROI crop.
    pub fn new(
        captured_at_ms: u64,
        cursor_phys: (i32, i32),
        cursor_logical: (f64, f64),
        window_id: impl Into<String>,
    ) -> Self {
        Self {
            captured_at_ms,
            cursor_phys,
            cursor_logical,
            window_id: window_id.into(),
            control_role: None,
            control_label: None,
            control_rect_phys: None,
            roi_crop_rect_phys: Self::centered_roi(
                cursor_phys,
                DEFAULT_ROI_SIZE_PX,
                DEFAULT_ROI_SIZE_PX,
            ),
        }
    }

    /// Attach UIA / accessibility metadata for the control directly beneath the cursor.
    pub fn with_control(
        mut self,
        role: Option<String>,
        label: Option<String>,
        rect_phys: Option<RectPx>,
    ) -> Self {
        self.control_role = role;
        self.control_label = label;
        self.control_rect_phys = rect_phys;
        self
    }

    /// Override the centered ROI dimensions in physical pixels.
    pub fn with_roi_size(mut self, width_px: i32, height_px: i32) -> Self {
        self.roi_crop_rect_phys = Self::centered_roi(self.cursor_phys, width_px, height_px);
        self
    }

    /// Strictly validate this anchor against current time, active window, and live cursor position.
    pub fn validate(
        &self,
        now_ms: u64,
        active_window_id: &str,
        current_cursor_phys: (i32, i32),
        max_age_ms: u64,
        max_drift_px: i32,
    ) -> Result<(), InvalidationReason> {
        if self.window_id.is_empty()
            || active_window_id.is_empty()
            || self.window_id != active_window_id
        {
            return Err(InvalidationReason::WindowChanged {
                expected: self.window_id.clone(),
                actual: active_window_id.to_string(),
            });
        }
        if now_ms < self.captured_at_ms {
            return Err(InvalidationReason::ClockSkew {
                captured_at_ms: self.captured_at_ms,
                now_ms,
            });
        }
        let age_ms = now_ms - self.captured_at_ms;
        if age_ms > max_age_ms {
            return Err(InvalidationReason::Expired { age_ms, max_age_ms });
        }
        let dx = (current_cursor_phys.0 as i64) - (self.cursor_phys.0 as i64);
        let dy = (current_cursor_phys.1 as i64) - (self.cursor_phys.1 as i64);
        let dist_sq = dx.saturating_mul(dx).saturating_add(dy.saturating_mul(dy));
        let drift_px = ((dist_sq as f64).sqrt().ceil()) as u32;
        if max_drift_px < 0 {
            return Err(InvalidationReason::CursorDrifted {
                drift_px,
                max_drift_px,
            });
        }
        let limit_sq = (max_drift_px as i64).saturating_mul(max_drift_px as i64);
        if dist_sq > limit_sq {
            return Err(InvalidationReason::CursorDrifted {
                drift_px,
                max_drift_px,
            });
        }
        Ok(())
    }

    /// Validate with the default 4-second freshness window (`DEFAULT_MAX_AGE_MS`).
    pub fn is_valid_for(
        &self,
        now_ms: u64,
        active_window_id: &str,
        current_cursor_phys: (i32, i32),
        max_drift_px: i32,
    ) -> bool {
        self.validate(
            now_ms,
            active_window_id,
            current_cursor_phys,
            DEFAULT_MAX_AGE_MS,
            max_drift_px,
        )
        .is_ok()
    }

    /// Validate with an explicit age limit `max_age_ms` and drift threshold `max_drift_px`.
    pub fn is_valid_within(
        &self,
        now_ms: u64,
        active_window_id: &str,
        current_cursor_phys: (i32, i32),
        max_age_ms: u64,
        max_drift_px: i32,
    ) -> bool {
        self.validate(
            now_ms,
            active_window_id,
            current_cursor_phys,
            max_age_ms,
            max_drift_px,
        )
        .is_ok()
    }

    /// Cut a lossless native-pixel local ROI close-up directly via [`CloseupCrop::from_physical`].
    pub fn crop_closeup(
        &self,
        source: &Frame,
        frame_desktop_origin: (i32, i32),
        scale: f64,
    ) -> Result<CloseupCrop, String> {
        CloseupCrop::from_physical(
            source,
            frame_desktop_origin,
            self.roi_crop_rect_phys.x as f64,
            self.roi_crop_rect_phys.y as f64,
            self.roi_crop_rect_phys.width as f64,
            self.roi_crop_rect_phys.height as f64,
            scale,
            None,
        )
    }

    /// Cut a lossless native-pixel local ROI close-up on a multi-monitor mixed-DPI [`VirtualDesktop`].
    pub fn crop_closeup_on_desktop(
        &self,
        source: &Frame,
        desktop: &VirtualDesktop,
    ) -> Result<CloseupCrop, String> {
        let bounds = desktop
            .physical_bounds()
            .ok_or_else(|| "virtual desktop has no monitors".to_string())?;
        let scale = desktop
            .monitor_at_point(self.cursor_phys.0 as f64, self.cursor_phys.1 as f64)
            .or_else(|| desktop.primary())
            .map(MonitorRect::safe_scale)
            .unwrap_or(1.0);
        let crop = self.crop_closeup(source, (bounds.origin_x, bounds.origin_y), scale)?;
        let logical_origin = desktop
            .physical_to_logical(crop.origin_px_x, crop.origin_px_y)
            .unwrap_or((crop.origin_px_x / scale, crop.origin_px_y / scale));
        Ok(CloseupCrop {
            origin_logical_x: logical_origin.0,
            origin_logical_y: logical_origin.1,
            ..crop
        })
    }

    /// Estimate the fraction of visual patch tokens saved (`0.0..=1.0`) by sending `roi_crop_rect_phys`
    /// instead of a full `full_width_px x full_height_px` screenshot.
    pub fn estimated_token_savings_ratio(&self, full_width_px: u32, full_height_px: u32) -> f64 {
        let full_area = (full_width_px as f64) * (full_height_px as f64);
        if full_area <= 0.0 {
            return 0.0;
        }
        let roi_w = self.roi_crop_rect_phys.width.max(0) as f64;
        let roi_h = self.roi_crop_rect_phys.height.max(0) as f64;
        let roi_area = (roi_w * roi_h).min(full_area);
        (1.0 - roi_area / full_area).clamp(0.0, 1.0)
    }

    pub fn to_json(&self) -> Value {
        json!({
            "captured_at_ms": self.captured_at_ms,
            "cursor_phys": [self.cursor_phys.0, self.cursor_phys.1],
            "cursor_logical": [self.cursor_logical.0, self.cursor_logical.1],
            "window_id": self.window_id,
            "control_role": self.control_role,
            "control_label": self.control_label,
            "control_rect_phys": self.control_rect_phys.map(|r| json!({
                "x": r.x, "y": r.y, "width": r.width, "height": r.height
            })),
            "roi_crop_rect_phys": {
                "x": self.roi_crop_rect_phys.x,
                "y": self.roi_crop_rect_phys.y,
                "width": self.roi_crop_rect_phys.width,
                "height": self.roi_crop_rect_phys.height,
            },
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let captured_at_ms = obj.get("captured_at_ms")?.as_u64()?;
        let cp = obj.get("cursor_phys")?.as_array()?;
        let cl = obj.get("cursor_logical")?.as_array()?;
        if cp.len() != 2 || cl.len() != 2 {
            return None;
        }
        let cursor_phys = (cp[0].as_i64()? as i32, cp[1].as_i64()? as i32);
        let cursor_logical = (cl[0].as_f64()?, cl[1].as_f64()?);
        let window_id = obj.get("window_id")?.as_str()?.to_string();
        let control_role = obj
            .get("control_role")
            .and_then(Value::as_str)
            .map(String::from);
        let control_label = obj
            .get("control_label")
            .and_then(Value::as_str)
            .map(String::from);
        let control_rect_phys = obj.get("control_rect_phys").and_then(parse_rect_px);
        let roi_crop_rect_phys = obj
            .get("roi_crop_rect_phys")
            .and_then(parse_rect_px)
            .unwrap_or_else(|| {
                Self::centered_roi(cursor_phys, DEFAULT_ROI_SIZE_PX, DEFAULT_ROI_SIZE_PX)
            });

        Some(Self {
            captured_at_ms,
            cursor_phys,
            cursor_logical,
            window_id,
            control_role,
            control_label,
            control_rect_phys,
            roi_crop_rect_phys,
        })
    }
}

fn parse_rect_px(v: &Value) -> Option<RectPx> {
    let obj = v.as_object()?;
    Some(RectPx::new(
        obj.get("x")?.as_i64()? as i32,
        obj.get("y")?.as_i64()? as i32,
        obj.get("width")?.as_i64()? as i32,
        obj.get("height")?.as_i64()? as i32,
    ))
}

/// Detect whether a Chinese or English utterance expresses a cursor-grounded deictic intent.
pub fn detect_deictic_intent(text: &str) -> Option<DeicticKind> {
    detect_deictic_match(text).map(|m| m.kind)
}

/// Detect a cursor-grounded deictic intent along with the matched phrase.
pub fn detect_deictic_match(text: &str) -> Option<DeicticMatch> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_lowercase();

    // Ordered from most specific action intent to generic spatial reference.
    const GROUPS: &[(DeicticKind, &[&str])] = &[
        (
            DeicticKind::CopyHere,
            &[
                "复制一下这里",
                "复制一下这段",
                "复制一下这个",
                "复制这里",
                "复制这段",
                "复制这句",
                "复制这行",
                "复制这个",
                "拷贝这里",
                "拷贝这段",
                "拷贝这个",
                "copy this text",
                "copy this line",
                "copy this",
                "copy here",
                "copy that",
            ],
        ),
        (
            DeicticKind::ExplainHere,
            &[
                "解释一下这里",
                "解释一下这个",
                "解释一下这段",
                "解释这里",
                "解释这个",
                "解释这段",
                "这里是什么",
                "这是什么",
                "这是啥",
                "这啥",
                "看看这里",
                "读一下这里",
                "翻译一下这里",
                "翻译这里",
                "翻译这段",
                "explain this",
                "explain here",
                "what is this",
                "what's this",
                "what does this mean",
                "translate this",
                "describe this",
            ],
        ),
        (
            DeicticKind::EditHere,
            &[
                "编辑这里",
                "编辑这段",
                "编辑这个",
                "修改这里",
                "修改这段",
                "改一下这里",
                "改这里",
                "润色这段",
                "重写这段",
                "在这里输入",
                "在这输入",
                "填这里",
                "写这里",
                "edit this",
                "edit here",
                "modify this",
                "change this",
                "rewrite this",
                "type here",
                "write here",
            ],
        ),
        (
            DeicticKind::ClickHere,
            &[
                "点一下这里",
                "点击这里",
                "点这里",
                "点这儿",
                "点击这个",
                "点这个",
                "按一下这里",
                "按这里",
                "按这个",
                "打开这里",
                "打开这个",
                "选中这个",
                "选这个",
                "勾选这个",
                "勾上这个",
                "click here",
                "click this",
                "tap here",
                "tap this",
                "press here",
                "press this",
                "open this",
                "select this",
            ],
        ),
        (
            DeicticKind::PointHere,
            &[
                "鼠标指的",
                "光标这里",
                "鼠标这里",
                "这个位置",
                "这儿",
                "这里",
                "under the cursor",
                "at the cursor",
                "right here",
                "over here",
                "this spot",
                "this one",
            ],
        ),
    ];

    for &(kind, phrases) in GROUPS {
        for &phrase in phrases {
            if matches_phrase(&lower, phrase) {
                return Some(DeicticMatch {
                    kind,
                    matched_phrase: phrase,
                });
            }
        }
    }

    None
}

fn matches_phrase(lower_text: &str, phrase: &str) -> bool {
    if !phrase.is_ascii() {
        return lower_text.contains(phrase);
    }
    let tb = lower_text.as_bytes();
    let pb = phrase.as_bytes();
    if tb.len() < pb.len() {
        return false;
    }
    let mut i = 0usize;
    while i + pb.len() <= tb.len() {
        if lower_text.is_char_boundary(i)
            && lower_text.is_char_boundary(i + pb.len())
            && &tb[i..i + pb.len()] == pb
        {
            let left_ok = i == 0 || !tb[i - 1].is_ascii_alphanumeric();
            let right_ok =
                i + pb.len() == tb.len() || !tb[i + pb.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                return true;
            }
        }
        let ch = lower_text[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_frame(w: usize, h: usize) -> Frame {
        let mut pixels = vec![0u8; w * h * 4];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 4;
                pixels[i] = (x % 256) as u8;
                pixels[i + 1] = (y % 256) as u8;
                pixels[i + 2] = 128;
                pixels[i + 3] = 255;
            }
        }
        Frame::new(w, h, pixels).unwrap()
    }

    #[test]
    fn deictic_intent_detection_covers_zh_and_en_and_avoids_false_positives() {
        assert_eq!(detect_deictic_intent("点这里"), Some(DeicticKind::ClickHere));
        assert_eq!(detect_deictic_intent("帮我打开这个"), Some(DeicticKind::ClickHere));
        assert_eq!(detect_deictic_intent("please click here"), Some(DeicticKind::ClickHere));
        assert_eq!(detect_deictic_intent("open this button"), Some(DeicticKind::ClickHere));

        assert_eq!(detect_deictic_intent("解释一下这里"), Some(DeicticKind::ExplainHere));
        assert_eq!(detect_deictic_intent("这是什么意思"), Some(DeicticKind::ExplainHere));
        assert_eq!(detect_deictic_intent("what is this?"), Some(DeicticKind::ExplainHere));

        assert_eq!(detect_deictic_intent("复制这段"), Some(DeicticKind::CopyHere));
        assert_eq!(detect_deictic_intent("copy this please"), Some(DeicticKind::CopyHere));

        assert_eq!(detect_deictic_intent("在这里输入 hello"), Some(DeicticKind::EditHere));
        assert_eq!(detect_deictic_intent("edit this field"), Some(DeicticKind::EditHere));

        assert_eq!(detect_deictic_intent("看下光标这里"), Some(DeicticKind::PointHere));
        assert_eq!(detect_deictic_intent("look under the cursor"), Some(DeicticKind::PointHere));

        // Non-deictic utterances must return None.
        assert_eq!(detect_deictic_intent("打开微信"), None);
        assert_eq!(detect_deictic_intent("解释一下量子力学"), None);
        assert_eq!(detect_deictic_intent("therefore we should proceed"), None);
        assert_eq!(detect_deictic_intent(""), None);
    }

    #[test]
    fn anchor_validation_rejects_window_switch_timeout_clock_skew_and_drift() {
        let anchor = HoverAnchor::new(10_000, (800, 600), (400.0, 300.0), "HWND:0x1234")
            .with_control(
                Some("push button".into()),
                Some("Submit".into()),
                Some(RectPx::new(760, 580, 80, 40)),
            );

        // Fresh, same window, within drift threshold (30px <= 48px).
        assert!(anchor.is_valid_for(12_500, "HWND:0x1234", (824, 618), 48));
        // Exact boundary: 4000ms age and 48px drift still valid.
        assert!(anchor.is_valid_for(14_000, "HWND:0x1234", (848, 600), 48));

        // Timeout (> 4000ms) -> invalid.
        assert!(!anchor.is_valid_for(14_001, "HWND:0x1234", (800, 600), 48));
        assert_eq!(
            anchor.validate(14_500, "HWND:0x1234", (800, 600), DEFAULT_MAX_AGE_MS, 48),
            Err(InvalidationReason::Expired {
                age_ms: 4_500,
                max_age_ms: 4_000
            })
        );

        // Window switch -> invalid immediately.
        assert!(!anchor.is_valid_for(10_100, "HWND:0x9999", (800, 600), 48));
        assert!(!anchor.is_valid_for(10_100, "", (800, 600), 48));

        // Cursor drift beyond threshold -> invalid immediately.
        assert!(!anchor.is_valid_for(10_100, "HWND:0x1234", (850, 600), 48));
        assert!(matches!(
            anchor.validate(10_100, "HWND:0x1234", (850, 600), DEFAULT_MAX_AGE_MS, 48),
            Err(InvalidationReason::CursorDrifted { .. })
        ));

        // Clock skew -> invalid.
        assert_eq!(
            anchor.validate(9_999, "HWND:0x1234", (800, 600), DEFAULT_MAX_AGE_MS, 48),
            Err(InvalidationReason::ClockSkew {
                captured_at_ms: 10_000,
                now_ms: 9_999
            })
        );
    }

    #[test]
    fn hover_anchor_crops_384x384_closeup_and_saves_over_75_percent_tokens() {
        let frame = test_frame(1920, 1080);
        let anchor = HoverAnchor::new(1_000, (960, 540), (640.0, 360.0), "win-main");
        assert_eq!(anchor.roi_crop_rect_phys, RectPx::new(768, 348, 384, 384));

        let crop = anchor.crop_closeup(&frame, (0, 0), 1.5).unwrap();
        assert_eq!(crop.frame.width, 384);
        assert_eq!(crop.frame.height, 384);
        assert_eq!(crop.origin_px_x, 768.0);
        assert_eq!(crop.origin_px_y, 348.0);

        // Center of crop reverse-maps back to exact cursor physical pixel (960, 540).
        let (px, py) = crop.map_crop_point_to_physical(192.0, 192.0);
        assert!((px - 960.0).abs() < 1e-9);
        assert!((py - 540.0).abs() < 1e-9);

        // Savings ratio on 1080p and 2K screens exceeds 75% (actually ~92.9% and ~96.0%).
        assert!(anchor.estimated_token_savings_ratio(1920, 1080) > 0.90);
        assert!(anchor.estimated_token_savings_ratio(2560, 1440) > 0.95);
    }

    #[test]
    fn hover_anchor_multi_monitor_negative_origin_and_json_roundtrip() {
        let desktop = VirtualDesktop::new(vec![
            MonitorRect::new("LEFT", -1920, 0, 1920, 1080, 1.0, false),
            MonitorRect::new("MAIN", 0, 0, 1920, 1080, 1.5, true),
        ]);
        let frame = test_frame(3840, 1080);
        let anchor = HoverAnchor::new(500, (-500, 400), (-500.0, 400.0), "left-win")
            .with_control(Some("link".into()), Some("Docs".into()), Some(RectPx::new(-520, 390, 60, 24)));

        let crop = anchor.crop_closeup_on_desktop(&frame, &desktop).unwrap();
        assert_eq!(crop.frame.width, 384);
        assert_eq!(crop.frame.height, 384);
        assert_eq!(crop.origin_px_x, -692.0);
        assert_eq!(crop.origin_logical_x, -692.0);

        let decoded = HoverAnchor::from_json(&anchor.to_json()).unwrap();
        assert_eq!(decoded, anchor);
    }
}
