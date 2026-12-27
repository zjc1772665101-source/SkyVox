//! Shared SkyVox surfaces, ink and signal colors, type families and geometry bounds.

use crate::canvas::Rgb;

/// RGBA color in 0.0..=1.0 float space for Direct2D brushes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RgbaF {
    pub r: f32,
    pub g: f32,
    pub b: f32,
    pub a: f32,
}

impl RgbaF {
    pub const fn from_rgb(rgb: Rgb, alpha: f32) -> Self {
        Self {
            r: rgb.0 as f32 / 255.0,
            g: rgb.1 as f32 / 255.0,
            b: rgb.2 as f32 / 255.0,
            a: alpha,
        }
    }

    pub const fn with_alpha(self, a: f32) -> Self {
        Self { a, ..self }
    }
}

pub const BG_OBSIDIAN: Rgb = (6, 6, 8);
pub const BG_OBSIDIAN_CARD: Rgb = (18, 18, 22);
/// Slightly lifted surface for hovered controls.
pub const BG_OBSIDIAN_RAISED: Rgb = (32, 32, 37);
pub const BG_ALPHA_ONLINE: f64 = 0.98;
pub const BG_ALPHA_OFFLINE: f64 = 0.97;
/// Translucent opacity when holding `Ctrl` for click-through inspection.
pub const CTRL_PASS_ALPHA: f64 = 0.28;

/// Neutral helpers and subtle surface layering.
pub const WHITE: Rgb = (255, 255, 255);
pub const BLACK: Rgb = (0, 0, 0);
pub const CARD_BG_ALPHA: f64 = 0.88;
pub const CARD_HOVER_ALPHA: f64 = 0.08;
pub const CARD_SELECTED_ALPHA: f64 = 0.14;
pub const TOP_GLOW_ALPHA: f64 = 0.055;
pub const BOTTOM_SHADE_ALPHA: f64 = 0.26;
pub const HAIRLINE_ALPHA: f64 = 0.16;

pub const ACCENT_NEBULA: Rgb = (126, 149, 166);
pub const ACCENT_NEBULA_SOFT: Rgb = (205, 220, 229);
pub const ACCENT_NEBULA_DEEP: Rgb = (74, 74, 84);

/// Fiery ember orange energy family (listening particle jet, active pulse, approval warning, Fast badge).
pub const ACCENT_EMBER: Rgb = (0xFF, 0x6B, 0x2B);       // #FF6B2B
pub const ACCENT_EMBER_GLOW: Rgb = (0xFF, 0x9E, 0x44);  // #FF9E44

pub const ACCENT_LISTEN: Rgb = (0x52, 0xE2, 0xB0);
pub const ACCENT_THINK: Rgb = (0x7A, 0xCC, 0xFF);
pub const ACCENT_SHIMMER: Rgb = (0x79, 0xE7, 0xF5);
pub const ACCENT_APPROVE: Rgb = ACCENT_EMBER_GLOW;  // #FF9E44 Fiery amber approval / Fast badge
pub const ACCENT_DANGER: Rgb = (0xFF, 0x5A, 0x52);  // #FF5A52 Coral red emergency stop

/// Ice-silver high-contrast typography ink scale.
pub const TEXT_PRIMARY: Rgb = WHITE;
pub const TEXT_SECONDARY: Rgb = (214, 214, 223);
pub const TEXT_MUTED: Rgb = (167, 171, 181);
pub const DOT_OFFLINE: Rgb = TEXT_MUTED;

/// Lower luminance for persistent reading surfaces. Transient signals use the vivid ink above.
pub mod reading {
    use super::Rgb;
    pub const BG_OBSIDIAN: Rgb = (13, 14, 18);
    pub const BG_OBSIDIAN_CARD: Rgb = (21, 23, 31);
    pub const BG_OBSIDIAN_RAISED: Rgb = (32, 35, 44);
    pub const TEXT_PRIMARY: Rgb = (232, 235, 242);
    pub const TEXT_SECONDARY: Rgb = (169, 177, 193);
    pub const TEXT_MUTED: Rgb = (154, 161, 178);
    pub const RULE: Rgb = (90, 97, 115);
    pub const ACCENT_SHIMMER: Rgb = (136, 174, 212);
    pub const ACCENT_LISTEN: Rgb = (107, 194, 155);
    pub const ACCENT_EMBER_GLOW: Rgb = (226, 156, 107);
    pub const ACCENT_DANGER: Rgb = (220, 120, 107);
}

// ------------------------------------------------------------------ 7-layer soft ambient shadow

/// `(y_offset_dp, spread_dp, alpha)` from outermost soft ambient penumbra to tight contact shadow.
pub const SHADOW_LAYERS: [(f64, f64, f64); 7] = [
    (5.0, 9.0, 0.012),
    (4.0, 7.0, 0.017),
    (3.0, 5.5, 0.023),
    (2.5, 4.0, 0.032),
    (2.0, 3.0, 0.046),
    (1.5, 2.0, 0.060),
    (0.8, 1.0, 0.090),
];

// ------------------------------------------------------------------ Typography

pub const FONT_LATIN: &str = "Segoe UI Variable Text";
pub const FONT_CJK: &str = "Microsoft YaHei UI";
pub const FONT_MONO: &str = "Cascadia Mono";
pub const FONT_MONO_FALLBACK: &str = "Consolas";
pub const FONT_ICONS: &str = "Segoe Fluent Icons";
pub const FONT_ICONS_FALLBACK: &str = "Segoe MDL2 Assets";

// ------------------------------------------------------------------ Geometry & cadence

/// Fixed transparent layered-window stage size in logical dp (fits Hub 460×560 + shadow margin).
pub const STAGE_WIDTH: f64 = 540.0;
pub const STAGE_HEIGHT: f64 = 620.0;
/// Top padding inside the fixed stage so shadows and subtle upward spring bounce never clip.
pub const STAGE_PAD_TOP: f64 = 12.0;

/// Safe capsule size bounds inside the fixed stage so all 7 shadow layers never clip at edges.
/// Horizontal margin keeps >= 22dp on both sides (`540 - 44 = 496`), vertical keeps >= 30dp below (`620 - 12 - 30 = 578`).
pub const SAFE_MIN_CAPSULE_WIDTH: f64 = 48.0;
pub const SAFE_MAX_CAPSULE_WIDTH: f64 = STAGE_WIDTH - 44.0;
pub const SAFE_MIN_CAPSULE_HEIGHT: f64 = 6.0;
pub const SAFE_MAX_CAPSULE_HEIGHT: f64 = STAGE_HEIGHT - STAGE_PAD_TOP - 30.0;

/// Dormant minimal bar size after `DORMANT_IDLE_SECS` seconds of idle standby.
pub const DORMANT_SIZE: (f64, f64) = (72.0, 8.0);
pub const DORMANT_IDLE_SECS: f64 = 8.0;
/// Pointer proximity radius (in logical dp) around the dormant bar that wakes it back to `IDLE_SIZE`.
pub const DORMANT_WAKE_MARGIN: f64 = 28.0;

/// Emergency stop button: 28dp visual circle, 36dp forgiving hit area.
pub const STOP_VISUAL_SIZE: f64 = 28.0;
pub const STOP_HIT_SIZE: f64 = 36.0;

/// Approval card bounds in logical dp.
pub const APPROVAL_WIDTH: f64 = 400.0;
pub const APPROVAL_MIN_HEIGHT: f64 = 144.0;
pub const APPROVAL_MAX_HEIGHT: f64 = 200.0;

/// Expanded Control Hub bounds in logical dp.
pub const HUB_WIDTH: f64 = 460.0;
pub const HUB_MAX_HEIGHT: f64 = 560.0;

/// Expanded Reply card bounds in logical dp (4 preview lines up to scrollable expanded height).
pub const REPLY_CARD_WIDTH: (f64, f64) = (360.0, 480.0);
pub const REPLY_CARD_HEIGHT: (f64, f64) = (64.0, 280.0);

/// High-refresh cap: 120 FPS (8.33ms minimum frame spacing on 240Hz displays).
pub const MAX_FPS: f64 = 120.0;
pub const MIN_FRAME_INTERVAL: f64 = 1.0 / MAX_FPS;

/// Continuous corner radius `min(height / 2, 30)` so compact pills stay full-round while cards open into generous 30dp corners.
pub fn capsule_radius(height: f64) -> f64 {
    (height * 0.5).min(30.0).max(2.0)
}

/// Converged design tokens for the Liquid Glass skin, adapted from Duoasa's
/// `Liquid-Glass-Design-Spec` (`tokens.json`, `liquid-glass.md`, `components.md`).
pub mod glass {
    use super::Rgb;

    // Luminous Pastels semantic palette for dark glass surfaces (no harsh neon, no AI-slop purple).
    pub const ACCENT_BLUE: Rgb = (0x5C, 0x94, 0xFA);      // #5C94FA
    pub const ACCENT_EMERALD: Rgb = (0x4C, 0xDB, 0x90);   // #4CDB90
    pub const ACCENT_EMERALD_SOLID: Rgb = (0x29, 0xB8, 0x6B); // #29B86B
    pub const ACCENT_AMBER: Rgb = (0xFA, 0xBE, 0x52);     // #FABE52
    pub const ACCENT_VIOLET: Rgb = (0xAD, 0x8F, 0xFF);    // #AD8FFF
    pub const ACCENT_CYAN: Rgb = (0x52, 0xD1, 0xEB);      // #52D1EB
    pub const ACCENT_CORAL: Rgb = (0xFF, 0x7A, 0x75);     // #FF7A75

    // Dark glass ink scale (`tokens.json` darkInk.*).
    pub const INK_PRIMARY: Rgb = (255, 255, 255);
    pub const INK_PRIMARY_ALPHA: f64 = 0.96;
    pub const INK_SECONDARY_ALPHA: f64 = 0.66;
    pub const INK_TERTIARY_ALPHA: f64 = 0.48;
    pub const INK_ON_PRIMARY_BTN: Rgb = (0x0F, 0x0F, 0x0F);
    pub const INK_ON_PRIMARY_BTN_DISABLED: Rgb = (0x42, 0x42, 0x42);

    // Dark tinted optical glass shell & single-layer inset surfaces (No glass-on-glass).
    pub const SHELL_BASE: Rgb = (10, 12, 16);
    pub const SHELL_TOP_TINT: Rgb = (6, 8, 12);
    pub const SHELL_BOTTOM_TINT: Rgb = (14, 18, 24);
    // Keep the last row legible and ease into a clear lower edge.
    pub const PANEL_TINT: [(f64, Rgb, f64); 9] = [
        (0.00, (0, 0, 0), 0.99),
        (0.14, (2, 4, 7), 0.96),
        (0.32, (3, 6, 10), 0.76),
        (0.55, (3, 8, 13), 0.57),
        (0.80, (3, 7, 13), 0.52),
        (0.91, (3, 7, 12), 0.51),
        (0.95, (3, 7, 12), 0.45),
        (0.985, (3, 8, 15), 0.19),
        (1.00, (3, 8, 15), 0.09),
    ];
    pub const PILL_TINT: [(f64, Rgb, f64); 4] = [
        (0.00, (0, 0, 0), 0.91),
        (0.45, (3, 6, 10), 0.70),
        (0.72, (4, 7, 12), 0.56),
        (1.00, (5, 9, 15), 0.23),
    ];
    pub const INSET_CARD_FILL: Rgb = (0, 0, 0);
    pub const INSET_CARD_ALPHA: f64 = 0.24;
    pub const STATUS_PILL_ALPHA: f64 = 0.26;
    pub const SEGMENT_TRACK_ALPHA: f64 = 0.28;
    pub const INPUT_FIELD_ALPHA: f64 = 0.36;

    // Hairline & top-lit optical borders.
    pub const BORDER_SUBTLE_ALPHA: f64 = 0.08;
    pub const HAIRLINE_DIVIDER_ALPHA: f64 = 0.08;
    pub const FOCUS_RING_ALPHA: f64 = 0.38;
    pub const TEXT_SHADOW_DARK_ALPHA: f64 = 0.34;

    // Clear glass bead button tints (`tokens.json` glass.*).
    pub const PRIMARY_BTN_REST: f64 = 0.92;
    pub const PRIMARY_BTN_HOVER: f64 = 0.98;
    pub const PRIMARY_BTN_PRESS: f64 = 0.80;
    pub const SECONDARY_BTN_REST: f64 = 0.07;
    pub const SECONDARY_BTN_HOVER: f64 = 0.14;
    pub const SECONDARY_BTN_PRESS: f64 = 0.20;

    // Converged radius scale (`tokens.json` radius.*).
    pub const RADIUS_XS: f64 = 8.0;
    pub const RADIUS_SM: f64 = 10.0;
    pub const RADIUS_MD: f64 = 12.0;
    pub const RADIUS_LG: f64 = 14.0;
    pub const RADIUS_XL: f64 = 16.0;
    pub const RADIUS_2XL: f64 = 22.0;
    pub const RADIUS_4XL: f64 = 26.0;

    /// Dark micro-aurora refraction presets (`tokens.json` auroraPresets.*).
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub struct AuroraPreset {
        pub stop0: Rgb,
        pub stop1: Rgb,
        pub stop2: Rgb,
        pub radial: Rgb,
    }

    pub const AURORA_BRAND_BLUE: AuroraPreset = AuroraPreset {
        stop0: (38, 99, 235),
        stop1: (56, 189, 247),
        stop2: (79, 69, 230),
        radial: ACCENT_BLUE,
    };
    pub const AURORA_SUBSTAGE_INDIGO: AuroraPreset = AuroraPreset {
        stop0: (66, 56, 201),
        stop1: (130, 140, 247),
        stop2: (110, 41, 217),
        radial: ACCENT_CYAN,
    };
    pub const AURORA_ACTIVE_EMERALD: AuroraPreset = AuroraPreset {
        stop0: (5, 150, 105),
        stop1: (51, 212, 153),
        stop2: (3, 133, 199),
        radial: ACCENT_EMERALD,
    };
    pub const AURORA_WARNING_AMBER: AuroraPreset = AuroraPreset {
        stop0: (194, 64, 13),
        stop1: (250, 145, 61),
        stop2: (191, 23, 92),
        radial: ACCENT_AMBER,
    };

    pub const PANEL_EXPONENT: f64 = 2.65;
    pub const PILL_EXPONENT: f64 = 2.15;

    pub fn corner_exponent(radius: f64, limit: f64) -> f64 {
        if radius >= limit - 0.5 { PILL_EXPONENT } else { PANEL_EXPONENT }
    }

    /// Follow the animated height without a jump when crossing the card threshold.
    pub fn capsule_radius(height: f64) -> f64 {
        (height * 0.5).clamp(0.0, 30.0)
    }

    /// Strict concentric corner formula: `R_inner = max(0, R_outer - inset)`.
    pub fn concentric_radius(outer: f64, inset: f64) -> f64 {
        (outer - inset).max(0.0)
    }
}
