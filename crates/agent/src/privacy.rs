//! Pre-encode pixel-level privacy redaction engine.
//!
//! Matches sensitive windows (password managers, banking/payment apps, private/incognito browsers,
//! Windows Security prompts, and user-defined keywords) case-insensitively, and paints solid
//! charcoal-black blackout boxes with a subtle 1px border directly onto `Frame` BGRA/RGBA buffers
//! with zero heap allocations on the hot path.

use crate::frame::Frame;
use serde_json::{json, Value};

/// Default charcoal-black fill in RGBA byte order: `(16, 18, 22, 255)`.
pub const BLACKOUT_RGBA: [u8; 4] = [16, 18, 22, 255];
/// Default charcoal-black fill in BGRA byte order (`Frame` native pixel order).
pub const BLACKOUT_BGRA: [u8; 4] = [22, 18, 16, 255];
/// Soft 1px border color in RGBA byte order: `(48, 54, 66, 255)`.
pub const BORDER_RGBA: [u8; 4] = [48, 54, 66, 255];
/// Soft 1px border color in BGRA byte order (`Frame` native pixel order).
pub const BORDER_BGRA: [u8; 4] = [66, 54, 48, 255];

/// Built-in default sensitive window/process keywords (matched case-insensitively).
pub const DEFAULT_EXCLUSION_KEYWORDS: &[&str] = &[
    "1password",
    "bitwarden",
    "keepass",
    "keepassxc",
    "enpass",
    "lastpass",
    "dashlane",
    "credential",
    "windows security",
    "windows 安全",
    "支付宝",
    "网银",
    "银行",
    "inprivate",
    "incognito",
    "无痕",
    "隐私窗口",
    "隐私浏览",
];

/// Byte order of a 4-byte-per-pixel `Frame` buffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelOrder {
    /// Native `Frame` format on Windows/macOS capture (`[B, G, R, A]`).
    Bgra,
    /// Standard `[R, G, B, A]` format.
    Rgba,
}

/// Physical pixel rectangle for in-place redaction.
///
/// Supports negative coordinates and arbitrary sizes; out-of-bounds and non-positive extents
/// are clipped safely without panicking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RectPx {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl RectPx {
    pub const fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self { x, y, width, height }
    }

    /// Construct from half-open `[x0, x1) x [y0, y1)` corners.
    pub const fn from_xyxy(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self {
            x: x0,
            y: y0,
            width: x1.saturating_sub(x0),
            height: y1.saturating_sub(y0),
        }
    }

    /// Clip this rectangle to `[0, frame_w) x [0, frame_h)` in `usize` coordinates.
    /// Returns `None` when empty or completely outside the frame.
    #[inline]
    pub fn clip_to(&self, frame_w: usize, frame_h: usize) -> Option<(usize, usize, usize, usize)> {
        if self.width <= 0 || self.height <= 0 || frame_w == 0 || frame_h == 0 {
            return None;
        }
        let x0 = self.x as i64;
        let y0 = self.y as i64;
        let x1 = x0.saturating_add(self.width as i64);
        let y1 = y0.saturating_add(self.height as i64);
        let fw = frame_w as i64;
        let fh = frame_h as i64;
        let cx0 = x0.clamp(0, fw);
        let cy0 = y0.clamp(0, fh);
        let cx1 = x1.clamp(0, fw);
        let cy1 = y1.clamp(0, fh);
        if cx0 >= cx1 || cy0 >= cy1 {
            return None;
        }
        Some((cx0 as usize, cy0 as usize, cx1 as usize, cy1 as usize))
    }
}

/// Privacy redaction policy shared across agents and desktop capture pipelines.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrivacyPolicy {
    pub blackout_enabled: bool,
    pub redact_passwords: bool,
    pub no_shots: bool,
    pub custom_exclusions: Vec<String>,
}

impl Default for PrivacyPolicy {
    fn default() -> Self {
        Self {
            blackout_enabled: true,
            redact_passwords: true,
            no_shots: false,
            custom_exclusions: Vec::new(),
        }
    }
}

impl PrivacyPolicy {
    /// Capture and redaction are independent of whether the client may save a frame.
    #[inline]
    pub fn allows_storage(&self) -> bool {
        !self.no_shots
    }

    /// Whether password input fields should be redacted.
    #[inline]
    pub fn should_redact_passwords(&self) -> bool {
        self.blackout_enabled && self.redact_passwords
    }

    /// Returns the first matched exclusion keyword (built-in or custom) if the window should be
    /// redacted, or `None` if it is allowed (or `blackout_enabled` is false).
    pub fn matched_exclusion<'a>(&'a self, process_or_app: &str, title: &str) -> Option<&'a str> {
        if !self.blackout_enabled {
            return None;
        }
        let app_lower = process_or_app.to_lowercase();
        let title_lower = title.to_lowercase();

        for &kw in DEFAULT_EXCLUSION_KEYWORDS {
            if app_lower.contains(kw) || title_lower.contains(kw) {
                return Some(kw);
            }
        }
        for kw in &self.custom_exclusions {
            let trimmed = kw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let kw_lower = trimmed.to_lowercase();
            if app_lower.contains(&kw_lower) || title_lower.contains(&kw_lower) {
                return Some(trimmed);
            }
        }
        None
    }

    /// Whether a window identified by its process/app name and title must be blacked out.
    #[inline]
    pub fn should_redact_window(&self, process_or_app: &str, title: &str) -> bool {
        self.matched_exclusion(process_or_app, title).is_some()
    }

    /// Serialize to a JSON value compatible with the agent protocol and settings files.
    pub fn to_json(&self) -> Value {
        json!({
            "blackout_enabled": self.blackout_enabled,
            "redact_passwords": self.redact_passwords,
            "no_shots": self.no_shots,
            "custom_exclusions": self.custom_exclusions,
        })
    }

    /// Deserialize from a JSON value, falling back to safe defaults for missing or invalid fields.
    pub fn from_json(value: &Value) -> Self {
        let mut policy = Self::default();
        let Some(obj) = value.as_object() else {
            return policy;
        };
        if let Some(v) = obj.get("blackout_enabled").and_then(Value::as_bool) {
            policy.blackout_enabled = v;
        }
        if let Some(v) = obj.get("redact_passwords").and_then(Value::as_bool) {
            policy.redact_passwords = v;
        }
        if let Some(v) = obj.get("no_shots").and_then(Value::as_bool) {
            policy.no_shots = v;
        }
        if let Some(arr) = obj.get("custom_exclusions").and_then(Value::as_array) {
            policy.custom_exclusions = arr
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        policy
    }

    pub fn to_json_string(&self) -> String {
        serde_json::to_string_pretty(&self.to_json()).unwrap_or_else(|_| "{}".to_string())
    }

    pub fn from_json_str(text: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("invalid privacy policy JSON: {e}"))?;
        if !v.is_object() {
            return Err("privacy policy JSON must be an object".to_string());
        }
        Ok(Self::from_json(&v))
    }
}

/// Paint solid charcoal-black privacy masks `(16, 18, 22, 255)` with a 1px soft border directly
/// onto a `Frame`'s native BGRA pixel buffer before JPEG/PNG encoding.
///
/// Strictly clips out-of-bounds, negative, and non-positive rectangles and never panics.
pub fn redact_frame(frame: &mut Frame, rects: &[RectPx]) {
    let _ = redact_frame_with_order(frame, rects, PixelOrder::Bgra);
}

/// Same as [`redact_frame`], returning how many rectangles intersected the frame and were painted.
pub fn redact_frame_counted(frame: &mut Frame, rects: &[RectPx]) -> usize {
    redact_frame_with_order(frame, rects, PixelOrder::Bgra)
}

/// In-place redaction with explicit pixel byte order (`Bgra` or `Rgba`), returning painted count.
pub fn redact_frame_with_order(frame: &mut Frame, rects: &[RectPx], order: PixelOrder) -> usize {
    let expected_bytes = match frame.width.checked_mul(frame.height).and_then(|n| n.checked_mul(4)) {
        Some(n) if frame.pixels.len() >= n => n,
        _ => return 0,
    };
    if expected_bytes == 0 || rects.is_empty() {
        return 0;
    }

    let (fill, border) = match order {
        PixelOrder::Bgra => (BLACKOUT_BGRA, BORDER_BGRA),
        PixelOrder::Rgba => (BLACKOUT_RGBA, BORDER_RGBA),
    };

    let row_stride = frame.width * 4;
    let mut painted = 0usize;

    for rect in rects {
        let Some((x0, y0, x1, y1)) = rect.clip_to(frame.width, frame.height) else {
            continue;
        };
        painted += 1;

        for y in y0..y1 {
            let row_start = y * row_stride;
            let span = &mut frame.pixels[row_start + x0 * 4..row_start + x1 * 4];
            let is_top_or_bottom = y == y0 || y + 1 == y1;
            if is_top_or_bottom {
                for px in span.chunks_exact_mut(4) {
                    px.copy_from_slice(&border);
                }
            } else {
                let count = x1 - x0;
                if count == 1 {
                    span[0..4].copy_from_slice(&border);
                } else {
                    span[0..4].copy_from_slice(&border);
                    let last = (count - 1) * 4;
                    span[last..last + 4].copy_from_slice(&border);
                    for px in span[4..last].chunks_exact_mut(4) {
                        px.copy_from_slice(&fill);
                    }
                }
            }
        }
    }

    painted
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_frame(w: usize, h: usize, px: [u8; 4]) -> Frame {
        let mut pixels = Vec::with_capacity(w * h * 4);
        for _ in 0..(w * h) {
            pixels.extend_from_slice(&px);
        }
        Frame::new(w, h, pixels).unwrap()
    }

    fn pixel_at(frame: &Frame, x: usize, y: usize) -> [u8; 4] {
        let i = (y * frame.width + x) * 4;
        [
            frame.pixels[i],
            frame.pixels[i + 1],
            frame.pixels[i + 2],
            frame.pixels[i + 3],
        ]
    }

    #[test]
    fn default_policy_matches_builtin_sensitive_apps_and_titles() {
        let policy = PrivacyPolicy::default();
        assert!(policy.blackout_enabled);
        assert!(policy.redact_passwords);
        assert!(!policy.no_shots);
        assert!(policy.allows_storage());

        assert!(policy.should_redact_window("1Password.exe", "Vault"));
        assert!(policy.should_redact_window("BITWARDEN.EXE", ""));
        assert!(policy.should_redact_window("KeePassXC.exe", "db.kdbx"));
        assert!(policy.should_redact_window("chrome.exe", "New Incognito Tab"));
        assert!(policy.should_redact_window("msedge.exe", "InPrivate - Microsoft Edge"));
        assert!(policy.should_redact_window("msedge.exe", "招商银行个人网银"));
        assert!(policy.should_redact_window("chrome.exe", "支付宝 - 收银台"));
        assert!(policy.should_redact_window("CredentialUIBroker.exe", "Windows Security"));
        assert!(policy.should_redact_window("firefox.exe", "隐私窗口 - Firefox"));
        assert!(policy.should_redact_window("chrome.exe", "无痕浏览"));
        assert!(policy.should_redact_window("Enpass.exe", ""));
        assert!(policy.should_redact_window("LastPass.exe", ""));

        assert!(!policy.should_redact_window("Code.exe", "kalino - Visual Studio Code"));
        assert!(!policy.should_redact_window("notepad.exe", "notes.txt"));
    }

    #[test]
    fn custom_exclusions_and_toggle_work_as_expected() {
        let mut policy = PrivacyPolicy::default();
        policy.custom_exclusions.push("  SecretCRM  ".to_string());
        policy.custom_exclusions.push("   ".to_string()); // blank keyword ignored

        assert!(policy.should_redact_window("chrome.exe", "Dashboard - secretcrm"));
        assert!(!policy.should_redact_window("chrome.exe", "Public Docs"));

        policy.blackout_enabled = false;
        assert!(!policy.should_redact_window("1Password.exe", "Vault"));
        assert!(!policy.should_redact_window("chrome.exe", "SecretCRM"));
        assert!(!policy.should_redact_passwords());
    }

    #[test]
    fn policy_json_roundtrip_and_missing_field_defaults() {
        let policy = PrivacyPolicy {
            blackout_enabled: true,
            redact_passwords: false,
            no_shots: true,
            custom_exclusions: vec!["CorpVault".into(), "财务系统".into()],
        };
        let raw = policy.to_json_string();
        let decoded = PrivacyPolicy::from_json_str(&raw).unwrap();
        assert_eq!(decoded, policy);

        let partial = PrivacyPolicy::from_json(&json!({"no_shots": true}));
        assert!(partial.blackout_enabled);
        assert!(partial.redact_passwords);
        assert!(partial.no_shots);
        assert!(partial.custom_exclusions.is_empty());
    }

    #[test]
    fn redact_frame_paints_fill_and_border_in_place() {
        let bg = [200, 210, 220, 255];
        let mut frame = solid_frame(20, 20, bg);
        redact_frame(&mut frame, &[RectPx::new(4, 5, 6, 4)]);

        // Outside remains untouched.
        assert_eq!(pixel_at(&frame, 3, 5), bg);
        assert_eq!(pixel_at(&frame, 10, 5), bg);
        assert_eq!(pixel_at(&frame, 5, 4), bg);
        assert_eq!(pixel_at(&frame, 5, 9), bg);

        // 1px soft border around edges.
        assert_eq!(pixel_at(&frame, 4, 5), BORDER_BGRA);
        assert_eq!(pixel_at(&frame, 9, 5), BORDER_BGRA);
        assert_eq!(pixel_at(&frame, 4, 8), BORDER_BGRA);
        assert_eq!(pixel_at(&frame, 9, 8), BORDER_BGRA);
        assert_eq!(pixel_at(&frame, 4, 6), BORDER_BGRA);
        assert_eq!(pixel_at(&frame, 9, 7), BORDER_BGRA);

        // Interior filled with charcoal-black.
        for y in 6..8 {
            for x in 5..9 {
                assert_eq!(pixel_at(&frame, x, y), BLACKOUT_BGRA);
            }
        }
    }

    #[test]
    fn redact_frame_handles_rgba_order_and_extreme_bounds_without_panicking() {
        let bg = [100, 100, 100, 255];
        let mut frame = solid_frame(10, 10, bg);
        let rects = [
            RectPx::new(-5, -5, 8, 8),               // overlaps [0..3, 0..3]
            RectPx::new(8, 8, 10, 10),               // overlaps [8..10, 8..10]
            RectPx::new(-100, -100, 20, 20),         // completely off-screen
            RectPx::new(20, 20, 5, 5),               // completely off-screen
            RectPx::new(3, 3, 0, 5),                 // zero width
            RectPx::new(3, 3, 5, -4),                // negative height
            RectPx::new(i32::MAX - 2, i32::MAX - 2, i32::MAX, i32::MAX), // overflow guard
            RectPx::new(5, 5, 1, 3),                 // 1px wide strip
        ];
        let count = redact_frame_with_order(&mut frame, &rects, PixelOrder::Rgba);
        assert_eq!(count, 3);

        // [0..3, 0..3]: border at 0 and 2, interior at (1, 1)
        assert_eq!(pixel_at(&frame, 0, 0), BORDER_RGBA);
        assert_eq!(pixel_at(&frame, 1, 1), BLACKOUT_RGBA);
        assert_eq!(pixel_at(&frame, 2, 2), BORDER_RGBA);
        assert_eq!(pixel_at(&frame, 3, 3), bg);

        // 1px strip at x=5, y=5..8 painted cleanly with border.
        assert_eq!(pixel_at(&frame, 5, 5), BORDER_RGBA);
        assert_eq!(pixel_at(&frame, 5, 6), BORDER_RGBA);
        assert_eq!(pixel_at(&frame, 5, 7), BORDER_RGBA);
        assert_eq!(pixel_at(&frame, 6, 6), bg);
    }
}
