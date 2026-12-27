//! Win11-hardened in-memory Z-Order occlusion engine in physical pixel space.
//!
//! Replaces hundreds of cross-thread `WindowFromPoint` syscalls per UIA scan with a single
//! top-down Z-Order snapshot in physical virtual-desktop pixels (`DWMWA_EXTENDED_FRAME_BOUNDS`),
//! eliminating mixed-DPI coordinate skew and handling Win11 pitfalls:
//!
//! - Skips `DWMWA_CLOAKED != 0` windows (suspended UWP apps, other virtual desktops);
//! - Skips click-through windows **only** when `(WS_EX_LAYERED && WS_EX_TRANSPARENT)` both hold
//!   or when `WS_EX_LAYERED` has `alpha == 0` (never skips bare `WS_EX_TRANSPARENT` alone);
//! - Skips own non-approval overlays while **explicitly preserving** own approval cards,
//!   system taskbar (`Shell_TrayWnd` / `Shell_SecondaryTrayWnd`), and non-click-through
//!   `WS_EX_TOOLWINDOW` windows as real occluders;
//! - Never masquerades an incomplete/cyclic/missing-target Z-Order walk as "no occlusion":
//!   returns [`OcclusionStatus::Uncertain`] so the caller re-probes instead of clicking blind;
//! - Flags `COMPLEXREGION` hollow/shaped overlays (e.g. screen-recorder frames) with
//!   `needs_exact_hit_test = true` so only the rare intersecting point falls back to exact hit testing.

use std::collections::HashSet;

/// Win32 extended window style flags relevant to occlusion filtering.
pub const WS_EX_TRANSPARENT: u32 = 0x0000_0020;
pub const WS_EX_TOOLWINDOW: u32 = 0x0000_0080;
pub const WS_EX_LAYERED: u32 = 0x0008_0000;
pub const WS_EX_NOACTIVATE: u32 = 0x0800_0000;

/// Default maximum Z-Order enumeration steps before declaring the snapshot uncertain.
pub const DEFAULT_MAX_ZORDER_STEPS: usize = 1024;

/// Axis-aligned rectangle in physical virtual-desktop pixels (`DWMWA_EXTENDED_FRAME_BOUNDS`).
///
/// Negative coordinates are valid (secondary monitors positioned left or above the primary monitor).
/// Containment uses half-open intervals `[left, right) x [top, bottom)`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RectPx {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl RectPx {
    pub const fn new(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self { left, top, right, bottom }
    }

    pub const fn from_xywh(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            left: x,
            top: y,
            right: x.saturating_add(width),
            bottom: y.saturating_add(height),
        }
    }

    #[inline]
    pub const fn width(&self) -> i64 {
        (self.right as i64) - (self.left as i64)
    }

    #[inline]
    pub const fn height(&self) -> i64 {
        (self.bottom as i64) - (self.top as i64)
    }

    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    #[inline]
    pub const fn contains_point(&self, px: i32, py: i32) -> bool {
        !self.is_empty() && px >= self.left && px < self.right && py >= self.top && py < self.bottom
    }

    #[inline]
    pub const fn intersects(&self, other: &RectPx) -> bool {
        !self.is_empty()
            && !other.is_empty()
            && self.left < other.right
            && other.left < self.right
            && self.top < other.bottom
            && other.top < self.bottom
    }

    /// Physical pixel center point (safe against `i32` overflow on negative/large virtual desktops).
    #[inline]
    pub const fn center(&self) -> (i32, i32) {
        let cx = (self.left as i64 + self.right as i64) / 2;
        let cy = (self.top as i64 + self.bottom as i64) / 2;
        (cx as i32, cy as i32)
    }
}

/// Window GDI region classification returned by `GetWindowRgnBox`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RegionKind {
    /// Standard rectangular window (no custom region or `SIMPLEREGION`).
    #[default]
    Simple,
    /// `NULLREGION`: empty region, cannot occlude anything.
    Null,
    /// `COMPLEXREGION`: non-rectangular or hollow frame (e.g. screen capture border).
    Complex,
}

/// Metadata for a single top-level window collected in top-down Z-Order by the platform layer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TopWindowInfo {
    pub hwnd: u64,
    pub pid: u32,
    pub class_name: String,
    /// Physical bounding rectangle (`DWMWA_EXTENDED_FRAME_BOUNDS`, falling back to `GetWindowRect`).
    pub rect: RectPx,
    /// `IsWindowVisible(hwnd)`.
    pub visible: bool,
    /// `IsIconic(hwnd)`.
    pub minimized: bool,
    /// `DWMWA_CLOAKED` bitmask (0 = uncloaked; non-zero = cloaked by app/shell/inherited).
    pub cloaked: u32,
    /// `GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32`.
    pub ex_style: u32,
    /// `bAlpha` from `GetLayeredWindowAttributes` when `WS_EX_LAYERED` and `LWA_ALPHA` are active.
    pub layered_alpha: Option<u8>,
    /// `GetWindowRgnBox` classification.
    pub region: RegionKind,
    /// Whether this window belongs to SkyVox's own process (`pid == current_pid`).
    pub is_self_process: bool,
    /// Whether this window is SkyVox's own approval card / confirmation UI (MUST remain an occluder!).
    pub is_self_approval_ui: bool,
}

/// Pure classification of a top-level overlay window in Win11 Z-Order occlusion checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlayKind {
    SkipInvisible,
    SkipCloaked,
    SkipClickThrough,
    SkipNullRegion,
    SkipSystemBackdrop,
    SkipSelfNonApproval,
    Occluding,
    OccludingComplexRegion,
}

impl OverlayKind {
    #[inline]
    pub const fn is_occluding(self) -> bool {
        matches!(self, Self::Occluding | Self::OccludingComplexRegion)
    }
}

fn is_system_backdrop_class(class_name: &str) -> bool {
    matches!(
        class_name,
        "Progman" | "WorkerW" | "EdgeUiInputTopWndClass" | "DummyDWMListenerWindow"
    )
}

/// Pure, deterministic Win11 overlay classifier.
///
/// Key invariants:
/// 1. `cloaked != 0` (`DWMWA_CLOAKED`) is always skipped.
/// 2. Only `(WS_EX_LAYERED && WS_EX_TRANSPARENT)` together — or `WS_EX_LAYERED` with `alpha == 0` —
///    is skipped as click-through. Bare `WS_EX_TRANSPARENT` without `WS_EX_LAYERED` is **not** skipped!
/// 3. Own process non-approval overlays are skipped, while own approval cards (`is_self_approval_ui`),
///    system taskbar (`Shell_TrayWnd` / `Shell_SecondaryTrayWnd`), and non-click-through
///    `WS_EX_TOOLWINDOW` windows are explicitly preserved as occluders.
pub fn classify_overlay_window(info: &TopWindowInfo) -> OverlayKind {
    if !info.visible || info.minimized || info.rect.is_empty() {
        return OverlayKind::SkipInvisible;
    }
    if info.cloaked != 0 {
        return OverlayKind::SkipCloaked;
    }

    let is_layered = (info.ex_style & WS_EX_LAYERED) != 0;
    let is_transparent = (info.ex_style & WS_EX_TRANSPARENT) != 0;
    if is_layered && (is_transparent || info.layered_alpha == Some(0)) {
        return OverlayKind::SkipClickThrough;
    }

    if info.region == RegionKind::Null {
        return OverlayKind::SkipNullRegion;
    }

    if is_system_backdrop_class(&info.class_name) {
        return OverlayKind::SkipSystemBackdrop;
    }

    if info.is_self_process && !info.is_self_approval_ui {
        return OverlayKind::SkipSelfNonApproval;
    }

    if info.region == RegionKind::Complex {
        OverlayKind::OccludingComplexRegion
    } else {
        OverlayKind::Occluding
    }
}

/// Why a Z-Order occlusion snapshot cannot be trusted and must trigger a fallback re-probe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UncertainReason {
    InvalidTargetHwnd,
    EmptySnapshot,
    TargetNotFound,
    EnumerationLimitReached,
    CycleDetected,
}

/// Result of constructing an [`OcclusionMap`] from a top-down Z-Order walk.
///
/// Crucially, failure modes (`EnumerationLimitReached`, `CycleDetected`, `TargetNotFound`)
/// NEVER return an empty `OcclusionMap` masquerading as "unoccluded".
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OcclusionStatus {
    Resolved(OcclusionMap),
    Uncertain(UncertainReason),
}

impl OcclusionStatus {
    pub fn as_resolved(&self) -> Option<&OcclusionMap> {
        match self {
            Self::Resolved(map) => Some(map),
            Self::Uncertain(_) => None,
        }
    }

    pub fn is_uncertain(&self) -> bool {
        matches!(self, Self::Uncertain(_))
    }
}

/// A real top-level occluding window strictly above `target_hwnd` in physical pixel coordinates.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Occluder {
    pub hwnd: u64,
    pub rect: RectPx,
    pub is_complex_rgn: bool,
    pub is_self_approval_ui: bool,
}

/// Result of testing a physical pixel point or rectangle against [`OcclusionMap`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OcclusionCheck {
    /// Definitely covered by a solid rectangular occluder.
    pub occluded: bool,
    /// Intersects a `COMPLEXREGION` (hollow/shaped) window without a solid occluder covering it;
    /// caller must run a single exact hit test (`PtInRegion` / `WindowFromPoint`) before trusting clear.
    pub needs_exact_hit_test: bool,
    /// Topmost matching occluder HWND, if any.
    pub occluder_hwnd: Option<u64>,
}

impl OcclusionCheck {
    pub const CLEAR: Self = Self {
        occluded: false,
        needs_exact_hit_test: false,
        occluder_hwnd: None,
    };

    /// Strictly clear without needing an exact fallback hit test.
    #[inline]
    pub const fn is_definitely_clear(self) -> bool {
        !self.occluded && !self.needs_exact_hit_test
    }
}

/// Verified physical-pixel occlusion map for one target window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OcclusionMap {
    target_hwnd: u64,
    occluders: Vec<Occluder>,
}

impl OcclusionMap {
    /// Build an [`OcclusionStatus`] from a top-down Z-Order snapshot (`GetTopWindow` -> `GW_HWNDNEXT`).
    ///
    /// - `ignore_hwnds`: sibling target windows (e.g. target app's own popups in the same scan group).
    ///   Note that `is_self_approval_ui == true` is NEVER ignored unless it is `target_hwnd` itself.
    /// - `self_pid`: SkyVox's own process ID (also honored alongside `info.is_self_process`).
    /// - `max_steps`: hard step cap (typically [`DEFAULT_MAX_ZORDER_STEPS`]); hitting it before reaching
    ///   `target_hwnd` returns [`OcclusionStatus::Uncertain(UncertainReason::EnumerationLimitReached)`].
    pub fn from_z_order(
        target_hwnd: u64,
        ignore_hwnds: &[u64],
        self_pid: u32,
        max_steps: usize,
        snapshot: &[TopWindowInfo],
    ) -> OcclusionStatus {
        Self::from_z_order_checked(target_hwnd, ignore_hwnds, self_pid, max_steps, snapshot, false)
    }

    /// Like [`Self::from_z_order`], additionally accepting `enumeration_truncated` when the Win32
    /// walker itself stopped early before reaching the end of the Z-Order chain.
    pub fn from_z_order_checked(
        target_hwnd: u64,
        ignore_hwnds: &[u64],
        self_pid: u32,
        max_steps: usize,
        snapshot: &[TopWindowInfo],
        enumeration_truncated: bool,
    ) -> OcclusionStatus {
        if target_hwnd == 0 {
            return OcclusionStatus::Uncertain(UncertainReason::InvalidTargetHwnd);
        }
        if snapshot.is_empty() {
            return OcclusionStatus::Uncertain(if enumeration_truncated {
                UncertainReason::EnumerationLimitReached
            } else {
                UncertainReason::EmptySnapshot
            });
        }

        let mut occluders = Vec::with_capacity(16);
        let mut seen = HashSet::with_capacity(snapshot.len().min(max_steps.max(16)));
        let mut steps = 0usize;

        for win in snapshot {
            if steps >= max_steps {
                return OcclusionStatus::Uncertain(UncertainReason::EnumerationLimitReached);
            }
            steps += 1;

            if win.hwnd == target_hwnd {
                return OcclusionStatus::Resolved(Self {
                    target_hwnd,
                    occluders,
                });
            }

            if !seen.insert(win.hwnd) {
                return OcclusionStatus::Uncertain(UncertainReason::CycleDetected);
            }

            // Never silently ignore our own approval card even if caller passed our own HWNDs in ignore_hwnds.
            if !win.is_self_approval_ui && ignore_hwnds.contains(&win.hwnd) {
                continue;
            }

            let effective = if !win.is_self_process && self_pid != 0 && win.pid == self_pid {
                let mut cloned = win.clone();
                cloned.is_self_process = true;
                classify_overlay_window(&cloned)
            } else {
                classify_overlay_window(win)
            };

            match effective {
                OverlayKind::Occluding => {
                    occluders.push(Occluder {
                        hwnd: win.hwnd,
                        rect: win.rect,
                        is_complex_rgn: false,
                        is_self_approval_ui: win.is_self_approval_ui,
                    });
                }
                OverlayKind::OccludingComplexRegion => {
                    occluders.push(Occluder {
                        hwnd: win.hwnd,
                        rect: win.rect,
                        is_complex_rgn: true,
                        is_self_approval_ui: win.is_self_approval_ui,
                    });
                }
                _ => {}
            }
        }

        if enumeration_truncated {
            OcclusionStatus::Uncertain(UncertainReason::EnumerationLimitReached)
        } else {
            OcclusionStatus::Uncertain(UncertainReason::TargetNotFound)
        }
    }

    pub fn target_hwnd(&self) -> u64 {
        self.target_hwnd
    }

    pub fn occluders(&self) -> &[Occluder] {
        &self.occluders
    }

    /// Microsecond in-memory physical-pixel point check.
    ///
    /// If a point falls inside a `COMPLEXREGION` bounding box and no solid occluder below it
    /// covers the point, returns `needs_exact_hit_test = true` so the caller performs an exact
    /// region/point verification rather than blindly assuming clear or occluded.
    pub fn check_point(&self, px: i32, py: i32) -> OcclusionCheck {
        let mut first_complex: Option<u64> = None;
        for occ in &self.occluders {
            if occ.rect.contains_point(px, py) {
                if !occ.is_complex_rgn {
                    return OcclusionCheck {
                        occluded: true,
                        needs_exact_hit_test: false,
                        occluder_hwnd: Some(occ.hwnd),
                    };
                }
                if first_complex.is_none() {
                    first_complex = Some(occ.hwnd);
                }
            }
        }
        match first_complex {
            Some(hwnd) => OcclusionCheck {
                occluded: false,
                needs_exact_hit_test: true,
                occluder_hwnd: Some(hwnd),
            },
            None => OcclusionCheck::CLEAR,
        }
    }

    /// Check whether a physical pixel point is definitely clear (no solid occluder and no complex-region ambiguity).
    #[inline]
    pub fn is_point_clear(&self, px: i32, py: i32) -> bool {
        self.check_point(px, py).is_definitely_clear()
    }

    /// Check the physical center point of `rect`.
    #[inline]
    pub fn check_rect_center(&self, rect: &RectPx) -> OcclusionCheck {
        if rect.is_empty() {
            return OcclusionCheck {
                occluded: true,
                needs_exact_hit_test: false,
                occluder_hwnd: None,
            };
        }
        let (cx, cy) = rect.center();
        self.check_point(cx, cy)
    }

    /// Fast visibility predicate matching center-point clearance.
    #[inline]
    pub fn is_rect_clear(&self, rect: &RectPx) -> bool {
        self.check_rect_center(rect).is_definitely_clear()
    }

    /// Multi-point occlusion check (center + 4 inset corners) useful for large controls.
    ///
    /// Returns definitely clear only if every sampled point is clear; if any point is solidly
    /// occluded returns occluded; otherwise surfaces `needs_exact_hit_test` if any point hits a complex region.
    pub fn check_rect_sampled(&self, rect: &RectPx) -> OcclusionCheck {
        if rect.is_empty() {
            return OcclusionCheck {
                occluded: true,
                needs_exact_hit_test: false,
                occluder_hwnd: None,
            };
        }
        let (cx, cy) = rect.center();
        let w = rect.width();
        let h = rect.height();
        if w < 12 || h < 12 {
            return self.check_point(cx, cy);
        }
        let ix = (w / 4).max(1) as i32;
        let iy = (h / 4).max(1) as i32;
        let samples = [
            (cx, cy),
            (rect.left + ix, rect.top + iy),
            (rect.right - ix - 1, rect.top + iy),
            (rect.left + ix, rect.bottom - iy - 1),
            (rect.right - ix - 1, rect.bottom - iy - 1),
        ];
        let mut complex_hit: Option<OcclusionCheck> = None;
        for (px, py) in samples {
            let check = self.check_point(px, py);
            if check.occluded {
                return check;
            }
            if check.needs_exact_hit_test && complex_hit.is_none() {
                complex_hit = Some(check);
            }
        }
        complex_hit.unwrap_or(OcclusionCheck::CLEAR)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SELF_PID: u32 = 9001;
    const TARGET_HWND: u64 = 0x1000;

    fn base_win(hwnd: u64, rect: RectPx) -> TopWindowInfo {
        TopWindowInfo {
            hwnd,
            pid: 2000,
            class_name: "NormalAppClass".to_string(),
            rect,
            visible: true,
            minimized: false,
            cloaked: 0,
            ex_style: 0,
            layered_alpha: None,
            region: RegionKind::Simple,
            is_self_process: false,
            is_self_approval_ui: false,
        }
    }

    #[test]
    fn classify_handles_cloaked_transparent_alpha_taskbar_toolwindow_and_approval_ui() {
        let r = RectPx::new(0, 0, 800, 600);

        // 1. DWMWA_CLOAKED != 0 -> always skipped (suspended UWP / other virtual desktop).
        let mut cloaked = base_win(1, r);
        cloaked.cloaked = 0x02; // DWM_CLOAKED_SHELL
        assert_eq!(classify_overlay_window(&cloaked), OverlayKind::SkipCloaked);

        // 2. WS_EX_LAYERED && WS_EX_TRANSPARENT -> skipped as click-through.
        let mut click_through = base_win(2, r);
        click_through.ex_style = WS_EX_LAYERED | WS_EX_TRANSPARENT;
        assert_eq!(classify_overlay_window(&click_through), OverlayKind::SkipClickThrough);

        // 3. Bare WS_EX_TRANSPARENT WITHOUT WS_EX_LAYERED -> MUST NOT be skipped!
        let mut bare_transparent = base_win(3, r);
        bare_transparent.ex_style = WS_EX_TRANSPARENT;
        assert_eq!(classify_overlay_window(&bare_transparent), OverlayKind::Occluding);

        // 4. WS_EX_LAYERED with alpha == 0 -> skipped; alpha > 0 -> occluding.
        let mut zero_alpha = base_win(4, r);
        zero_alpha.ex_style = WS_EX_LAYERED;
        zero_alpha.layered_alpha = Some(0);
        assert_eq!(classify_overlay_window(&zero_alpha), OverlayKind::SkipClickThrough);

        let mut visible_alpha = base_win(5, r);
        visible_alpha.ex_style = WS_EX_LAYERED;
        visible_alpha.layered_alpha = Some(180);
        assert_eq!(classify_overlay_window(&visible_alpha), OverlayKind::Occluding);

        // 5. Own non-approval overlay skipped, but own approval card MUST occlude!
        let mut self_island = base_win(6, r);
        self_island.pid = SELF_PID;
        self_island.is_self_process = true;
        self_island.is_self_approval_ui = false;
        assert_eq!(classify_overlay_window(&self_island), OverlayKind::SkipSelfNonApproval);

        let mut self_approval = base_win(7, r);
        self_approval.pid = SELF_PID;
        self_approval.is_self_process = true;
        self_approval.is_self_approval_ui = true;
        assert_eq!(classify_overlay_window(&self_approval), OverlayKind::Occluding);

        // 6. Taskbar (Shell_TrayWnd) and non-click-through ToolWindow MUST occlude!
        let mut taskbar = base_win(8, RectPx::new(0, 1032, 1920, 1080));
        taskbar.class_name = "Shell_TrayWnd".to_string();
        assert_eq!(classify_overlay_window(&taskbar), OverlayKind::Occluding);

        let mut tool = base_win(9, RectPx::new(100, 100, 400, 300));
        tool.ex_style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        assert_eq!(classify_overlay_window(&tool), OverlayKind::Occluding);

        // 7. System desktop backdrop & NULLREGION skipped; COMPLEXREGION flagged.
        let mut progman = base_win(10, r);
        progman.class_name = "Progman".to_string();
        assert_eq!(classify_overlay_window(&progman), OverlayKind::SkipSystemBackdrop);

        let mut null_rgn = base_win(11, r);
        null_rgn.region = RegionKind::Null;
        assert_eq!(classify_overlay_window(&null_rgn), OverlayKind::SkipNullRegion);

        let mut complex = base_win(12, r);
        complex.region = RegionKind::Complex;
        assert_eq!(classify_overlay_window(&complex), OverlayKind::OccludingComplexRegion);
    }

    #[test]
    fn incomplete_cyclic_or_missing_target_returns_uncertain_never_empty_map() {
        let r = RectPx::new(0, 0, 1920, 1080);

        // 1. Invalid target HWND (0).
        assert_eq!(
            OcclusionMap::from_z_order(0, &[], SELF_PID, 100, &[base_win(1, r)]),
            OcclusionStatus::Uncertain(UncertainReason::InvalidTargetHwnd)
        );

        // 2. Empty snapshot.
        assert_eq!(
            OcclusionMap::from_z_order(TARGET_HWND, &[], SELF_PID, 100, &[]),
            OcclusionStatus::Uncertain(UncertainReason::EmptySnapshot)
        );

        // 3. Target not found in snapshot -> Uncertain(TargetNotFound), NEVER Resolved(empty)!
        let no_target = vec![base_win(10, r), base_win(20, r)];
        assert_eq!(
            OcclusionMap::from_z_order(TARGET_HWND, &[], SELF_PID, 100, &no_target),
            OcclusionStatus::Uncertain(UncertainReason::TargetNotFound)
        );

        // 4. Enumeration limit reached before target -> Uncertain(EnumerationLimitReached).
        let many = vec![base_win(10, r), base_win(20, r), base_win(TARGET_HWND, r)];
        assert_eq!(
            OcclusionMap::from_z_order(TARGET_HWND, &[], SELF_PID, 2, &many),
            OcclusionStatus::Uncertain(UncertainReason::EnumerationLimitReached)
        );

        // 5. Explicit truncation flag from platform walker -> Uncertain(EnumerationLimitReached).
        assert_eq!(
            OcclusionMap::from_z_order_checked(TARGET_HWND, &[], SELF_PID, 100, &no_target, true),
            OcclusionStatus::Uncertain(UncertainReason::EnumerationLimitReached)
        );

        // 6. Z-Order cycle before reaching target -> Uncertain(CycleDetected).
        let cyclic = vec![base_win(10, r), base_win(20, r), base_win(10, r), base_win(TARGET_HWND, r)];
        assert_eq!(
            OcclusionMap::from_z_order(TARGET_HWND, &[], SELF_PID, 100, &cyclic),
            OcclusionStatus::Uncertain(UncertainReason::CycleDetected)
        );
    }

    #[test]
    fn physical_rect_occlusion_handles_negative_multimonitor_complex_rgn_and_below_target() {
        // Secondary left monitor has negative X coordinates [-1920, 0).
        let mut approval_card = base_win(0xA0, RectPx::new(-500, 100, -200, 300));
        approval_card.pid = SELF_PID;
        approval_card.is_self_approval_ui = true;

        let mut recorder_frame = base_win(0xB0, RectPx::new(-1800, 0, -600, 900));
        recorder_frame.region = RegionKind::Complex;

        let mut taskbar = base_win(0xC0, RectPx::new(-1920, 1032, 0, 1080));
        taskbar.class_name = "Shell_TrayWnd".to_string();

        // Window BELOW target must never be counted as occluding target.
        let below_target = base_win(0xD0, RectPx::new(-1920, 0, 0, 1080));

        let target = base_win(TARGET_HWND, RectPx::new(-1920, 0, 0, 1080));

        // Even if caller passes approval_card's hwnd in ignore_hwnds, approval UI must remain an occluder.
        let status = OcclusionMap::from_z_order(
            TARGET_HWND,
            &[approval_card.hwnd],
            SELF_PID,
            DEFAULT_MAX_ZORDER_STEPS,
            &[approval_card, recorder_frame, taskbar, target, below_target],
        );

        let map = match status {
            OcclusionStatus::Resolved(m) => m,
            other => panic!("expected Resolved, got {other:?}"),
        };
        assert_eq!(map.occluders().len(), 3);

        // Control under approval card -> solidly occluded.
        let under_approval = map.check_rect_center(&RectPx::new(-450, 150, -350, 200));
        assert!(under_approval.occluded);
        assert!(!under_approval.needs_exact_hit_test);
        assert_eq!(under_approval.occluder_hwnd, Some(0xA0));
        assert!(!map.is_rect_clear(&RectPx::new(-450, 150, -350, 200)));

        // Control inside hollow recorder complex region -> flagged needs_exact_hit_test, NOT blindly clear.
        let under_complex = map.check_point(-1000, 400);
        assert!(!under_complex.occluded);
        assert!(under_complex.needs_exact_hit_test);
        assert_eq!(under_complex.occluder_hwnd, Some(0xB0));
        assert!(!map.is_point_clear(-1000, 400));

        // Control covered by taskbar -> occluded.
        assert!(map.check_point(-100, 1050).occluded);

        // Control on uncovered area (only below_target sits beneath target) -> definitely clear.
        let clear_rect = RectPx::new(-150, 500, -50, 560);
        assert_eq!(map.check_rect_center(&clear_rect), OcclusionCheck::CLEAR);
        assert!(map.is_rect_clear(&clear_rect));
        assert_eq!(map.check_rect_sampled(&clear_rect), OcclusionCheck::CLEAR);
    }
}
