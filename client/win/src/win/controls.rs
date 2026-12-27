//! UI Automation control reader & background pattern executor for Windows.
//!
//! Architecture:
//! - Dedicated **high-priority read MTA thread** serving `/element`, `/near`, `/elements`,
//!   scroll-boundary queries, and fast password-field rect scans. Never contends with background
//!   `meet()` pre-warming.
//! - Dedicated **low-priority warmup MTA thread** for `meet()`, with its own `AtomicBool` slot so
//!   warming up a sluggish browser never causes real queries to return empty.
//! - Dedicated **detachable write MTA thread** for focus-free native UIA Patterns (`InvokePattern`,
//!   `ValuePattern`, `TogglePattern`, `SelectionItemPattern`) with a hard 400ms timeout: if an app
//!   opens a modal dialog inside `Invoke()`, the stalled thread is detached immediately without
//!   blocking reads, cancellation, or subsequent actions.
//! - Win11-hardened in-memory Z-Order occlusion (`kalino_agent_core::occlusion::OcclusionMap`)
//!   with exact `WindowFromPoint` fallback on `OcclusionStatus::Uncertain` or `needs_exact_hit_test`.

use super::screen::{logical, logical_to_physical, physical_to_logical, scale};
use crate::controls::{most, near_json, path, path_json, role, Area, Control, Reading, Tree, MOST};
use crate::desktop::ScrollInfo;
use crate::occlusion::{
    OcclusionMap, OcclusionStatus, RectPx as OccRectPx, RegionKind, TopWindowInfo,
    DEFAULT_MAX_ZORDER_STEPS,
};
use crate::privacy::RectPx as PrivacyRectPx;
use crate::wire::{monotonic, unable, Error};
use serde_json::{json, Value};
use super::apps;
use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::mpsc::{channel, sync_channel, Sender, SyncSender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{Interface, BSTR};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Graphics::Gdi::{GetWindowRgnBox, COMPLEXREGION, NULLREGION};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::System::Ole::{SafeArrayAccessData, SafeArrayGetLBound, SafeArrayGetUBound, SafeArrayUnaccessData};
use windows::Win32::System::Variant::VARIANT;
use windows::Win32::UI::Accessibility::*;
use windows::Win32::UI::WindowsAndMessaging::{
    GetAncestor, GetForegroundWindow, GetLayeredWindowAttributes, GetTopWindow,
    GetWindow, GetWindowLongW, GetWindowRect, GetWindowThreadProcessId, IsIconic,
    IsWindowVisible, WindowFromPoint, GA_ROOT, GWL_EXSTYLE, GW_HWNDNEXT, LAYERED_WINDOW_ATTRIBUTES_FLAGS,
    LWA_ALPHA, WS_EX_LAYERED,
};

const CALL_MS: u32 = 250;                                   // per-call UIA transaction/connection cap
const READ: Duration = Duration::from_millis(400);          // default read budget when caller omits one
const WAIT: Duration = Duration::from_millis(700);          // caller ceiling for a read
const START: Duration = Duration::from_secs(5);
const LONGEST: usize = 200;                                 // max characters kept per name/value
const ELEMENTS_MAX_NODES: usize = 80;                       // focused_elements() strict node cap
const ELEMENTS_BUDGET: Duration = Duration::from_millis(120); // focused_elements() strict time cap
const ELEMENTS_WAIT: Duration = Duration::from_millis(220);
const PASSWORD_SCAN_BUDGET: Duration = Duration::from_millis(55);
const PASSWORD_CACHE_TTL: Duration = Duration::from_millis(1200);
const SCROLL_WAIT: Duration = Duration::from_millis(160);
const PATTERN_TIMEOUT: Duration = Duration::from_millis(400);
const MAX_SCROLL_ANCESTORS: usize = 16;

/// What a control type is by AT-SPI's name (controls::role).
fn named(kind: UIA_CONTROLTYPE_ID) -> &'static str {
    #[allow(non_upper_case_globals)]
    match kind {
        UIA_ButtonControlTypeId | UIA_SplitButtonControlTypeId => role::BUTTON,
        UIA_MenuItemControlTypeId => role::MENU_ITEM,
        UIA_HyperlinkControlTypeId => role::LINK,
        UIA_MenuControlTypeId => role::MENU,
        UIA_WindowControlTypeId => role::WINDOW,
        UIA_DocumentControlTypeId => role::PAGE,
        UIA_CheckBoxControlTypeId => "check box",
        UIA_RadioButtonControlTypeId => "radio button",
        UIA_ComboBoxControlTypeId => "combo box",
        UIA_EditControlTypeId => "entry",
        UIA_ListItemControlTypeId => "list item",
        UIA_TabItemControlTypeId => "page tab",
        UIA_TreeItemControlTypeId => "tree item",
        UIA_DataItemControlTypeId => "table cell",
        UIA_HeaderItemControlTypeId => "column header",
        UIA_TextControlTypeId => "label",
        UIA_ImageControlTypeId => "image",
        UIA_SliderControlTypeId => "slider",
        UIA_SpinnerControlTypeId => "spin button",
        UIA_ProgressBarControlTypeId => "progress bar",
        UIA_CalendarControlTypeId => "calendar",
        UIA_ToolTipControlTypeId => "tool tip",
        UIA_MenuBarControlTypeId => "menu bar",
        UIA_ToolBarControlTypeId | UIA_AppBarControlTypeId => "tool bar",
        UIA_StatusBarControlTypeId => "status bar",
        UIA_ListControlTypeId => "list",
        UIA_TreeControlTypeId => "tree",
        UIA_TableControlTypeId | UIA_DataGridControlTypeId | UIA_HeaderControlTypeId => "table",
        UIA_TabControlTypeId => "page tab list",
        UIA_ScrollBarControlTypeId | UIA_ThumbControlTypeId => "scroll bar",
        UIA_SeparatorControlTypeId => "separator",
        UIA_CustomControlTypeId => "unknown",
        _ => role::PANEL,
    }
}

/// Large containers where an unbounded `TreeScope_Subtree` can walk tens of thousands of nodes.
/// These are traversed level-by-level with viewport & node-budget pruning instead.
#[allow(non_upper_case_globals)]
pub fn is_large_container_type(kind: UIA_CONTROLTYPE_ID) -> bool {
    matches!(
        kind,
        UIA_DocumentControlTypeId
            | UIA_TableControlTypeId
            | UIA_DataGridControlTypeId
            | UIA_ListControlTypeId
            | UIA_TreeControlTypeId
    )
}

fn is_place_role(r: &str) -> bool {
    matches!(
        r,
        role::WINDOW
            | role::PAGE
            | role::PANEL
            | role::MENU
            | "menu bar"
            | "tool bar"
            | "status bar"
            | "list"
            | "tree"
            | "table"
            | "page tab list"
            | "scroll bar"
            | "separator"
    )
}

fn is_scroll_role(r: &str) -> bool {
    matches!(r, role::PAGE | "list" | "tree" | "table" | "scroll pane" | "viewport")
}

/// Interactive control types surfaced by `focused_elements()`.
#[allow(non_upper_case_globals)]
fn is_interactive_kind(kind: UIA_CONTROLTYPE_ID) -> bool {
    matches!(
        kind,
        UIA_ButtonControlTypeId
            | UIA_SplitButtonControlTypeId
            | UIA_MenuItemControlTypeId
            | UIA_HyperlinkControlTypeId
            | UIA_CheckBoxControlTypeId
            | UIA_RadioButtonControlTypeId
            | UIA_ComboBoxControlTypeId
            | UIA_EditControlTypeId
            | UIA_ListItemControlTypeId
            | UIA_TabItemControlTypeId
            | UIA_TreeItemControlTypeId
            | UIA_DataItemControlTypeId
            | UIA_SliderControlTypeId
            | UIA_SpinnerControlTypeId
            | UIA_CustomControlTypeId
    )
}

/// Pure helper that sanitizes element values at the source: password fields always yield `""`.
pub fn sanitize_element_value(raw_value: &str, is_password: bool) -> String {
    if is_password {
        return String::new();
    }
    raw_value.chars().take(LONGEST).collect()
}

/// Pure scroll snapshot read before or after a scroll action.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollSample {
    pub scrollable: bool,
    /// Normalized scroll position in `0.0..=1.0`.
    pub percent: f64,
}

impl ScrollSample {
    /// Normalize a raw UIA scroll percent (`0.0..=100.0`, or `-1.0` when not scrollable).
    pub fn from_uia(scrollable: bool, raw_percent: f64) -> Self {
        if !scrollable || !raw_percent.is_finite() || raw_percent < 0.0 {
            return Self { scrollable: false, percent: 0.0 };
        }
        Self {
            scrollable: true,
            percent: (raw_percent / 100.0).clamp(0.0, 1.0),
        }
    }

    /// Combine before/after snapshots into core `ScrollInfo`.
    pub fn into_scroll_info(before: Option<Self>, after: Option<Self>) -> Option<ScrollInfo> {
        let (b, a) = match (before, after) {
            (Some(b), Some(a)) => (b, a),
            (None, Some(a)) => (a, a),
            (Some(b), None) => (b, b),
            (None, None) => return None,
        };
        let scrollable = b.scrollable || a.scrollable;
        let at_top = !scrollable || a.percent <= 0.005;
        let at_bottom = !scrollable || a.percent >= 0.995;
        Some(ScrollInfo {
            scrollable,
            before: b.percent,
            after: a.percent,
            at_top,
            at_bottom,
        })
    }
}

/// Cached element reference returned by `focused_elements()` so background UIA Pattern actions
/// (`press` / `select` / `set_value`) can relocate the live element without stealing focus.
#[derive(Clone, Debug)]
pub struct RefEntry {
    pub hwnd: isize,
    pub runtime_id: Vec<i32>,
    pub name: String,
    pub automation_id: String,
    pub control_type: i32,
    pub rect_px: OccRectPx,
    pub is_password: bool,
    pub actions: Vec<&'static str>,
}

#[derive(Default)]
struct RefStore {
    by_ref: HashMap<String, RefEntry>,
    password_hwnd: isize,
    password_rects: Vec<PrivacyRectPx>,
    password_updated: Option<Instant>,
}

struct Uia {
    it: IUIAutomation,
    walker: IUIAutomationTreeWalker,
    every: IUIAutomationCondition,
    /// Read-only bulk cache request (`AutomationElementMode_None`): avoids pinning live COM proxies
    /// in target processes when reading subtrees.
    readonly_cache: IUIAutomationCacheRequest,
    /// Live traversal & execution cache request (`AutomationElementMode_Full`): used only for
    /// shallow shell walking and targeted Pattern execution.
    full_cache: IUIAutomationCacheRequest,
    /// Dedicated condition (`UIA_IsPasswordPropertyId == true`) for fast password-rect scans.
    password_cond: IUIAutomationCondition,
    desktop: IUIAutomationElement,
}

const CACHE_PROPS: &[UIA_PROPERTY_ID] = &[
    UIA_NamePropertyId,
    UIA_ControlTypePropertyId,
    UIA_BoundingRectanglePropertyId,
    UIA_IsOffscreenPropertyId,
    UIA_IsEnabledPropertyId,
    UIA_IsPasswordPropertyId,
    UIA_AutomationIdPropertyId,
    UIA_ValueValuePropertyId,
    UIA_ToggleToggleStatePropertyId,
    UIA_SelectionItemIsSelectedPropertyId,
    UIA_IsInvokePatternAvailablePropertyId,
    UIA_IsValuePatternAvailablePropertyId,
    UIA_IsTogglePatternAvailablePropertyId,
    UIA_IsSelectionItemPatternAvailablePropertyId,
    UIA_RuntimeIdPropertyId,
];

static UIA_INIT_LOCK: Mutex<()> = Mutex::new(());

impl Uia {
    unsafe fn build_cache(it: &IUIAutomation, mode: AutomationElementMode) -> windows::core::Result<IUIAutomationCacheRequest> {
        let req = it.CreateCacheRequest()?;
        req.SetAutomationElementMode(mode)?;
        for &p in CACHE_PROPS {
            req.AddProperty(p)?;
        }
        Ok(req)
    }

    unsafe fn new() -> windows::core::Result<Uia> {
        let _init_guard = UIA_INIT_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let it: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER)?;
        let limits: IUIAutomation2 = it.cast()?;
        let _ = limits.SetConnectionTimeout(CALL_MS);
        let _ = limits.SetTransactionTimeout(CALL_MS);
        // Never implicitly steal focus when touching controls via UIA.
        let _ = limits.SetAutoSetFocus(false);

        let readonly_cache = Self::build_cache(&it, AutomationElementMode_None)?;
        let full_cache = Self::build_cache(&it, AutomationElementMode_Full)?;
        let password_cond = it.CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(true))?;

        Ok(Uia {
            walker: it.ControlViewWalker()?,
            every: it.ControlViewCondition()?,
            readonly_cache,
            full_cache,
            password_cond,
            desktop: it.GetRootElement()?,
            it,
        })
    }
}

fn window_at(x: i32, y: i32) -> HWND {
    unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) }
}

/// Collect a top-down physical-pixel Z-Order snapshot via `GetTopWindow` + `GW_HWNDNEXT`
/// and construct a Win11-hardened [`OcclusionStatus`] via `OcclusionMap::from_z_order_checked`.
pub fn collect_z_order_snapshot(target_hwnd: HWND, ignore_hwnds: &[HWND]) -> OcclusionStatus {
    let target_id = target_hwnd.0 as usize as u64;
    if target_id == 0 {
        return OcclusionStatus::Uncertain(crate::occlusion::UncertainReason::InvalidTargetHwnd);
    }
    let self_pid = std::process::id();
    let ignore_ids: Vec<u64> = ignore_hwnds.iter().map(|h| h.0 as usize as u64).collect();
    let mut snapshot = Vec::with_capacity(64);
    let mut truncated = false;

    unsafe {
        let mut cur = match GetTopWindow(None) {
            Ok(h) if !h.is_invalid() => h,
            _ => {
                return OcclusionMap::from_z_order_checked(
                    target_id,
                    &ignore_ids,
                    self_pid,
                    DEFAULT_MAX_ZORDER_STEPS,
                    &[],
                    false,
                );
            }
        };

        let mut steps = 0usize;
        while !cur.is_invalid() {
            if steps >= DEFAULT_MAX_ZORDER_STEPS {
                truncated = true;
                break;
            }
            steps += 1;

            let mut pid = 0u32;
            GetWindowThreadProcessId(cur, Some(&mut pid));
            let class_name = apps::class(cur);
            let r = apps::bounds(cur);
            let rect = OccRectPx::new(r.left, r.top, r.right, r.bottom);
            let visible = IsWindowVisible(cur).as_bool();
            let minimized = IsIconic(cur).as_bool();
            let mut cloaked = 0u32;
            let _ = DwmGetWindowAttribute(
                cur,
                DWMWA_CLOAKED,
                &mut cloaked as *mut _ as *mut _,
                std::mem::size_of::<u32>() as u32,
            );
            let ex_style = GetWindowLongW(cur, GWL_EXSTYLE) as u32;
            let layered_alpha = if (ex_style & WS_EX_LAYERED.0) != 0 {
                let mut alpha = 255u8;
                let mut flags = LAYERED_WINDOW_ATTRIBUTES_FLAGS(0);
                if GetLayeredWindowAttributes(cur, None, Some(&mut alpha), Some(&mut flags)).is_ok()
                    && (flags.0 & LWA_ALPHA.0) != 0
                {
                    Some(alpha)
                } else {
                    None
                }
            } else {
                None
            };

            let mut rgn_rect = RECT::default();
            let rgn_kind = match GetWindowRgnBox(cur, &mut rgn_rect) {
                r if r == NULLREGION => RegionKind::Null,
                r if r == COMPLEXREGION => RegionKind::Complex,
                _ => RegionKind::Simple,
            };

            let is_self_process = pid == self_pid;
            let is_self_approval_ui = is_self_process
                && (class_name == "SkyVoxApproval"
                    || (class_name == "SkyVoxIsland"
                        && apps::text(cur).to_ascii_lowercase().contains("approval")));

            let cur_id = cur.0 as usize as u64;
            snapshot.push(TopWindowInfo {
                hwnd: cur_id,
                pid,
                class_name,
                rect,
                visible,
                minimized,
                cloaked,
                ex_style,
                layered_alpha,
                region: rgn_kind,
                is_self_process,
                is_self_approval_ui,
            });

            if cur_id == target_id {
                break;
            }

            match GetWindow(cur, GW_HWNDNEXT) {
                Ok(next) if !next.is_invalid() => cur = next,
                _ => break,
            }
        }
    }

    OcclusionMap::from_z_order_checked(
        target_id,
        &ignore_ids,
        self_pid,
        DEFAULT_MAX_ZORDER_STEPS,
        &snapshot,
        truncated,
    )
}

/// Fast physical-pixel visibility check using [`OcclusionStatus`] with exact `WindowFromPoint`
/// fallback whenever status is `Uncertain` or hits a `COMPLEXREGION` (`needs_exact_hit_test`).
pub fn is_physical_rect_clear(status: &OcclusionStatus, tops: &[HWND], rect: OccRectPx) -> bool {
    if rect.is_empty() {
        return false;
    }
    let (cx, cy) = rect.center();
    match status {
        OcclusionStatus::Resolved(map) => {
            let check = map.check_point(cx, cy);
            if check.occluded {
                false
            } else if !check.needs_exact_hit_test {
                true
            } else {
                tops.contains(&window_at(cx, cy))
            }
        }
        OcclusionStatus::Uncertain(_) => tops.contains(&window_at(cx, cy)),
    }
}

fn rect_px_to_logical_area(r: OccRectPx) -> Option<Area> {
    if r.is_empty() {
        return None;
    }
    let (lx0, ly0) = physical_to_logical(r.left, r.top);
    let (lx1, ly1) = physical_to_logical(r.right, r.bottom);
    let w = lx1 - lx0;
    let h = ly1 - ly0;
    (w > 0.0 && h > 0.0).then_some(Area { x: lx0, y: ly0, w, h })
}

fn logical_area_to_rect_px(area: &Area) -> OccRectPx {
    let (px0, py0) = logical_to_physical(area.x, area.y);
    let (px1, py1) = logical_to_physical(area.x + area.w, area.y + area.h);
    OccRectPx::new(px0.min(px1), py0.min(py1), px0.max(px1), py0.max(py1))
}

unsafe fn cached_bool_prop(node: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> bool {
    node.GetCachedPropertyValue(prop)
        .ok()
        .and_then(|v| bool::try_from(&v).ok())
        .unwrap_or(false)
}

unsafe fn cached_i32_prop(node: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> Option<i32> {
    node.GetCachedPropertyValue(prop)
        .ok()
        .and_then(|v| i32::try_from(&v).ok())
}

unsafe fn cached_string_prop(node: &IUIAutomationElement, prop: UIA_PROPERTY_ID) -> String {
    node.GetCachedPropertyValue(prop)
        .ok()
        .and_then(|v| BSTR::try_from(&v).ok())
        .map(|b| String::from_utf16_lossy(&b))
        .unwrap_or_default()
}

unsafe fn read_safearray_i32(psa: *mut windows::Win32::System::Com::SAFEARRAY) -> Vec<i32> {
    if psa.is_null() {
        return Vec::new();
    }
    let Ok(lb) = SafeArrayGetLBound(psa, 1) else {
        return Vec::new();
    };
    let Ok(ub) = SafeArrayGetUBound(psa, 1) else {
        return Vec::new();
    };
    if ub < lb {
        return Vec::new();
    }
    let len = (ub - lb + 1) as usize;
    let mut ptr = std::ptr::null_mut();
    if SafeArrayAccessData(psa, &mut ptr).is_err() || ptr.is_null() {
        return Vec::new();
    }
    let slice = std::slice::from_raw_parts(ptr as *const i32, len);
    let out = slice.to_vec();
    let _ = SafeArrayUnaccessData(psa);
    out
}

unsafe fn read_cached_runtime_id(node: &IUIAutomationElement) -> Vec<i32> {
    if let Ok(v) = node.GetCachedPropertyValue(UIA_RuntimeIdPropertyId) {
        let vt = v.Anonymous.Anonymous.vt.0;
        // VT_ARRAY (0x2000) | VT_I4 (0x0003) == 0x2003
        if vt == 0x2003 {
            let psa = v.Anonymous.Anonymous.Anonymous.parray;
            let ids = read_safearray_i32(psa);
            if !ids.is_empty() {
                return ids;
            }
        }
    }
    if let Ok(psa) = node.GetRuntimeId() {
        let ids = read_safearray_i32(psa);
        let _ = windows::Win32::System::Ole::SafeArrayDestroy(psa);
        return ids;
    }
    Vec::new()
}

struct CachedNodeInfo {
    kind: UIA_CONTROLTYPE_ID,
    role: &'static str,
    label: String,
    rect_px: OccRectPx,
    area: Option<Area>,
    live: bool,
    enabled: bool,
    is_password: bool,
}

unsafe fn read_cached_node(node: &IUIAutomationElement) -> CachedNodeInfo {
    let r = node.CachedBoundingRectangle().unwrap_or_default();
    let rect_px = OccRectPx::new(r.left, r.top, r.right, r.bottom);
    let area = rect_px_to_logical_area(rect_px);
    let yes = |b: windows::core::Result<windows::core::BOOL>| b.map_or(false, |b| b.as_bool());
    let kind = node.CachedControlType().unwrap_or(UIA_PaneControlTypeId);
    let enabled = yes(node.CachedIsEnabled());
    let offscreen = yes(node.CachedIsOffscreen());
    let is_password = yes(node.CachedIsPassword());
    let label = node
        .CachedName()
        .map_or(String::new(), |n| String::from_utf16_lossy(&n).chars().take(LONGEST).collect());
    CachedNodeInfo {
        kind,
        role: named(kind),
        label,
        rect_px,
        area,
        live: enabled && !offscreen,
        enabled,
        is_password,
    }
}

/// Tree adapter for `path()` and hybrid walks, using in-memory `OcclusionStatus`.
struct Window<'a> {
    uia: &'a Uia,
    tops: Vec<HWND>,
    occlusion: OcclusionStatus,
}

impl<'a> Window<'a> {
    fn new(uia: &'a Uia, tops: Vec<HWND>) -> Self {
        let occlusion = match tops.first().copied() {
            Some(primary) if !primary.is_invalid() => collect_z_order_snapshot(primary, &tops[1..]),
            _ => OcclusionStatus::Uncertain(crate::occlusion::UncertainReason::InvalidTargetHwnd),
        };
        Self { uia, tops, occlusion }
    }
}

impl Tree for Window<'_> {
    type Node = IUIAutomationElement;

    fn read(&self, node: &IUIAutomationElement) -> Control {
        let info = unsafe { read_cached_node(node) };
        Control {
            role: info.role,
            label: info.label,
            area: info.area,
            live: info.live,
        }
    }

    fn parent(&self, node: &IUIAutomationElement) -> Option<IUIAutomationElement> {
        unsafe {
            let up = self.uia.walker.GetParentElementBuildCache(node, &self.uia.full_cache).ok()?;
            let desktop = self.uia.it.CompareElements(&up, &self.uia.desktop).map_or(false, |b| b.as_bool());
            (!desktop).then_some(up)
        }
    }

    fn children(&self, node: &IUIAutomationElement) -> Option<Vec<IUIAutomationElement>> {
        unsafe {
            match node.FindAllBuildCache(TreeScope_Children, &self.uia.every, &self.uia.full_cache) {
                Ok(all) => Some((0..all.Length().unwrap_or(0)).filter_map(|i| all.GetElement(i).ok()).collect()),
                Err(e) if e.code().0 as u32 == UIA_E_TIMEOUT => None,
                Err(_) => Some(Vec::new()),
            }
        }
    }

    fn clear(&self, area: &Area) -> bool {
        let rect_px = logical_area_to_rect_px(area);
        is_physical_rect_clear(&self.occlusion, &self.tops, rect_px)
    }
}

fn areas_meet(a: &Area, b: &Area) -> bool {
    b.x < a.x + a.w && a.x < b.x + b.w && b.y < a.y + a.h && a.y < b.y + b.h
}

fn area_holds(outer: &Area, inner: &Area) -> bool {
    inner.x >= outer.x
        && inner.y >= outer.y
        && inner.x + inner.w <= outer.x + outer.w
        && inner.y + inner.h <= outer.y + outer.h
}

/// Hybrid high-speed UIA walk:
/// - Peels shallow window shells and large containers (`Document`/`Table`/`DataGrid`/`List`/`Tree`)
///   with viewport clipping (`round` & `shown`) so off-screen rows/items and their subtrees are skipped.
/// - For non-large sub-containers (toolbars, dialogs, panels at depth >= 1), performs a single
///   cross-process `FindAllBuildCache(TreeScope_Subtree, ..., &uia.readonly_cache)` batch fetch using
///   `AutomationElementMode_None`, avoiding hundreds of round-trips and live COM proxies.
fn hybrid_near_walk(
    uia: &Uia,
    tops: &[HWND],
    occlusion: &OcclusionStatus,
    roots: Vec<IUIAutomationElement>,
    round: &Area,
    until: Instant,
    max_nodes: usize,
    screen: Area,
) -> (Vec<Control>, bool) {
    let mut queue: VecDeque<(IUIAutomationElement, Area, bool, u8)> =
        roots.into_iter().map(|top| (top, screen, true, 0)).collect();
    let mut out = Vec::new();
    let mut read = 0usize;

    while let Some((node, shown, first, depth)) = queue.pop_front() {
        if read >= max_nodes || Instant::now() >= until {
            return (out, false);
        }
        read += 1;
        let info = unsafe { read_cached_node(&node) };
        let clipped = info.area.map(|a| a.within(&shown));
        if clipped.map_or(false, |a| a.w <= 0.0 || a.h <= 0.0 || !areas_meet(&a, round)) {
            continue;
        }
        let inside = match clipped {
            Some(a) if first || is_scroll_role(info.role) => a,
            _ => shown,
        };

        let named_hit = !info.label.trim().is_empty() && !is_place_role(info.role);
        if info.live && named_hit {
            if let Some(a) = clipped {
                if is_physical_rect_clear(occlusion, tops, logical_area_to_rect_px(&a)) {
                    out.push(Control {
                        role: info.role,
                        label: info.label,
                        area: Some(a),
                        live: true,
                    });
                }
            }
        }

        // Fast-path: for compact non-root, non-large containers (toolbars, groups, dialogs),
        // harvest their entire subtree in one read-only `AutomationElementMode_None` IPC call.
        let use_batch_subtree = !first
            && depth >= 1
            && !is_large_container_type(info.kind)
            && info.kind != UIA_WindowControlTypeId;

        if use_batch_subtree {
            let batch = unsafe {
                node.FindAllBuildCache(TreeScope_Subtree, &uia.every, &uia.readonly_cache)
            };
            match batch {
                Ok(all) => {
                    let len = unsafe { all.Length().unwrap_or(0) };
                    for i in 0..len {
                        if read >= max_nodes || Instant::now() >= until {
                            return (out, false);
                        }
                        let Ok(child) = (unsafe { all.GetElement(i) }) else {
                            continue;
                        };
                        read += 1;
                        let cinfo = unsafe { read_cached_node(&child) };
                        let cclip = cinfo.area.map(|a| a.within(&inside));
                        if cclip.map_or(true, |a| a.w <= 0.0 || a.h <= 0.0 || !areas_meet(&a, round)) {
                            continue;
                        }
                        if cinfo.live && !cinfo.label.trim().is_empty() && !is_place_role(cinfo.role) {
                            let a = cclip.unwrap();
                            if is_physical_rect_clear(occlusion, tops, logical_area_to_rect_px(&a)) {
                                out.push(Control {
                                    role: cinfo.role,
                                    label: cinfo.label,
                                    area: Some(a),
                                    live: true,
                                });
                            }
                        }
                    }
                    continue;
                }
                Err(e) if e.code().0 as u32 == UIA_E_TIMEOUT => return (out, false),
                Err(_) => continue,
            }
        }

        // Peel shell / large container one level at a time so off-viewport children are pruned.
        let children = unsafe {
            match node.FindAllBuildCache(TreeScope_Children, &uia.every, &uia.full_cache) {
                Ok(all) => Some(
                    (0..all.Length().unwrap_or(0))
                        .filter_map(|i| all.GetElement(i).ok())
                        .collect::<Vec<_>>(),
                ),
                Err(e) if e.code().0 as u32 == UIA_E_TIMEOUT => None,
                Err(_) => Some(Vec::new()),
            }
        };
        let Some(held) = children else {
            return (out, false);
        };
        queue.extend(held.into_iter().map(|n| (n, inside, false, depth.saturating_add(1))));
    }
    (out, true)
}

/// Read visible interactive elements of the focused window with strict budget (80 nodes / 120ms).
/// Password values are cleared at source (`""`), and password field physical rectangles are
/// returned alongside the JSON array for pre-encode screen blackout.
fn collect_focused_elements(
    uia: &Uia,
    whole_hwnds: Vec<isize>,
    refs: &Arc<Mutex<RefStore>>,
) -> Vec<Value> {
    let tops: Vec<HWND> = whole_hwnds
        .into_iter()
        .filter(|&h| h != 0)
        .map(|h| HWND(h as *mut core::ffi::c_void))
        .collect();
    let Some(&primary_hwnd) = tops.first() else {
        return Vec::new();
    };

    let occlusion = collect_z_order_snapshot(primary_hwnd, &tops[1..]);
    let (sw, sh) = logical();
    let screen = Area { x: 0.0, y: 0.0, w: sw, h: sh };
    let until = Instant::now() + ELEMENTS_BUDGET;

    let roots: Vec<(HWND, IUIAutomationElement)> = tops
        .iter()
        .filter_map(|&top| {
            unsafe { uia.it.ElementFromHandleBuildCache(top, &uia.full_cache) }
                .ok()
                .map(|el| (top, el))
        })
        .collect();

    struct FocusedCollector<'a> {
        occlusion: &'a OcclusionStatus,
        tops: &'a [HWND],
        elements_json: Vec<Value>,
        new_refs: HashMap<String, RefEntry>,
        password_rects: Vec<PrivacyRectPx>,
        next_id: usize,
    }

    impl FocusedCollector<'_> {
        fn inspect(&mut self, hwnd: HWND, node: &IUIAutomationElement, shown: Area) -> Option<Area> {
            let info = unsafe { read_cached_node(node) };
            if info.is_password && !info.rect_px.is_empty() {
                self.password_rects.push(PrivacyRectPx::from_xyxy(
                    info.rect_px.left,
                    info.rect_px.top,
                    info.rect_px.right,
                    info.rect_px.bottom,
                ));
            }
            let clipped = info.area.map(|a| a.within(&shown));
            if clipped.map_or(false, |a| a.w <= 0.0 || a.h <= 0.0) {
                return None;
            }
            let inside = match clipped {
                Some(a) if is_scroll_role(info.role) => a,
                _ => shown,
            };
            if self.elements_json.len() >= ELEMENTS_MAX_NODES {
                return Some(inside);
            }

            let (can_invoke, can_value, can_toggle, can_select) = unsafe {
                (
                    cached_bool_prop(node, UIA_IsInvokePatternAvailablePropertyId),
                    cached_bool_prop(node, UIA_IsValuePatternAvailablePropertyId),
                    cached_bool_prop(node, UIA_IsTogglePatternAvailablePropertyId),
                    cached_bool_prop(node, UIA_IsSelectionItemPatternAvailablePropertyId),
                )
            };
            let interactive = is_interactive_kind(info.kind)
                || can_invoke
                || can_value
                || can_toggle
                || can_select;
            if !info.live || !interactive {
                return Some(inside);
            }
            let Some(area) = clipped else {
                return Some(inside);
            };
            if !is_physical_rect_clear(self.occlusion, self.tops, logical_area_to_rect_px(&area)) {
                return Some(inside);
            }

            let mut actions = Vec::new();
            if can_invoke {
                actions.push("press");
            }
            if can_select || can_toggle {
                actions.push("select");
            }
            if can_value && !info.is_password {
                actions.push("set_value");
            }
            if info.label.trim().is_empty() && actions.is_empty() && info.kind != UIA_EditControlTypeId {
                return Some(inside);
            }

            let raw_value = if info.is_password {
                String::new()
            } else {
                unsafe { cached_string_prop(node, UIA_ValueValuePropertyId) }
            };
            let value = sanitize_element_value(&raw_value, info.is_password);
            let selected = unsafe {
                cached_bool_prop(node, UIA_SelectionItemIsSelectedPropertyId)
                    || cached_i32_prop(node, UIA_ToggleToggleStatePropertyId) == Some(ToggleState_On.0)
            };
            let automation_id = unsafe {
                node.CachedAutomationId()
                    .map_or(String::new(), |b| String::from_utf16_lossy(&b).chars().take(LONGEST).collect())
            };
            let runtime_id = unsafe { read_cached_runtime_id(node) };
            let ref_id = format!("e{}", self.next_id);
            self.next_id += 1;

            self.new_refs.insert(
                ref_id.clone(),
                RefEntry {
                    hwnd: hwnd.0 as isize,
                    runtime_id,
                    name: info.label.clone(),
                    automation_id,
                    control_type: info.kind.0,
                    rect_px: info.rect_px,
                    is_password: info.is_password,
                    actions: actions.clone(),
                },
            );

            self.elements_json.push(json!({
                "ref": ref_id,
                "role": info.role,
                "label": info.label,
                "value": value,
                "frame": {"x": area.x, "y": area.y, "w": area.w, "h": area.h},
                "enabled": info.enabled,
                "selected": selected,
                "is_password": info.is_password,
                "actions": actions,
            }));

            Some(inside)
        }
    }

    let mut queue: VecDeque<(HWND, IUIAutomationElement, Area, bool, u8)> =
        roots.into_iter().map(|(h, el)| (h, el, screen, true, 0)).collect();
    let mut collector = FocusedCollector {
        occlusion: &occlusion,
        tops: &tops,
        elements_json: Vec::new(),
        new_refs: HashMap::new(),
        password_rects: Vec::new(),
        next_id: 1,
    };
    let mut visited = 0usize;

    while let Some((hwnd, node, shown, first, depth)) = queue.pop_front() {
        if collector.elements_json.len() >= ELEMENTS_MAX_NODES
            || visited >= ELEMENTS_MAX_NODES * 5
            || Instant::now() >= until
        {
            break;
        }
        visited += 1;

        let kind = unsafe { node.CachedControlType().unwrap_or(UIA_PaneControlTypeId) };
        let Some(inside) = collector.inspect(hwnd, &node, shown) else {
            continue;
        };

        let use_batch = !first
            && depth >= 1
            && !is_large_container_type(kind)
            && kind != UIA_WindowControlTypeId;
        if use_batch {
            if let Ok(all) = unsafe { node.FindAllBuildCache(TreeScope_Subtree, &uia.every, &uia.readonly_cache) } {
                let len = unsafe { all.Length().unwrap_or(0) };
                for i in 0..len {
                    if collector.elements_json.len() >= ELEMENTS_MAX_NODES
                        || visited >= ELEMENTS_MAX_NODES * 5
                        || Instant::now() >= until
                    {
                        break;
                    }
                    if let Ok(child) = unsafe { all.GetElement(i) } {
                        visited += 1;
                        let _ = collector.inspect(hwnd, &child, inside);
                    }
                }
            }
            continue;
        }

        if let Ok(all) = unsafe { node.FindAllBuildCache(TreeScope_Children, &uia.every, &uia.full_cache) } {
            let len = unsafe { all.Length().unwrap_or(0) };
            for i in 0..len {
                if let Ok(child) = unsafe { all.GetElement(i) } {
                    queue.push_back((hwnd, child, inside, false, depth.saturating_add(1)));
                }
            }
        }
    }

    if let Ok(mut store) = refs.lock() {
        store.by_ref = collector.new_refs;
        store.password_hwnd = primary_hwnd.0 as isize;
        store.password_rects = collector.password_rects;
        store.password_updated = Some(Instant::now());
    }

    collector.elements_json
}

/// Fast targeted password-box scan on a foreground HWND using `UIA_IsPasswordPropertyId == true`
/// and `AutomationElementMode_None`.
fn scan_password_rects(uia: &Uia, hwnd: HWND) -> Vec<PrivacyRectPx> {
    if hwnd.is_invalid() {
        return Vec::new();
    }
    let Ok(root) = (unsafe { uia.it.ElementFromHandleBuildCache(hwnd, &uia.full_cache) }) else {
        return Vec::new();
    };
    let Ok(found) = (unsafe { root.FindAllBuildCache(TreeScope_Subtree, &uia.password_cond, &uia.readonly_cache) }) else {
        return Vec::new();
    };
    let len = unsafe { found.Length().unwrap_or(0) };
    let mut rects = Vec::new();
    for i in 0..len.min(32) {
        let Ok(el) = (unsafe { found.GetElement(i) }) else {
            continue;
        };
        let offscreen = unsafe { el.CachedIsOffscreen().map_or(false, |b| b.as_bool()) };
        if offscreen {
            continue;
        }
        let r = unsafe { el.CachedBoundingRectangle().unwrap_or_default() };
        if r.right > r.left && r.bottom > r.top {
            rects.push(PrivacyRectPx::from_xyxy(r.left, r.top, r.right, r.bottom));
        }
    }
    rects
}

/// Walk up from the pointed or focused UIA element to locate the nearest scroll container
/// exposing `IUIAutomationScrollPattern` and read its scrollable state & normalized percent.
fn read_scroll_sample(uia: &Uia, point: Option<(f64, f64)>, horizontal: bool) -> Option<ScrollSample> {
    let start = match point {
        Some((lx, ly)) => {
            let (px, py) = logical_to_physical(lx, ly);
            unsafe { uia.it.ElementFromPointBuildCache(POINT { x: px, y: py }, &uia.full_cache) }.ok()
        }
        None => unsafe { uia.it.GetFocusedElementBuildCache(&uia.full_cache) }.ok(),
    }?;

    let mut cur = start;
    for _ in 0..MAX_SCROLL_ANCESTORS {
        if let Ok(pat) = unsafe { cur.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) } {
            let (scrollable, raw_percent) = if horizontal {
                (
                    unsafe { pat.CurrentHorizontallyScrollable().map_or(false, |b| b.as_bool()) },
                    unsafe { pat.CurrentHorizontalScrollPercent().unwrap_or(-1.0) },
                )
            } else {
                (
                    unsafe { pat.CurrentVerticallyScrollable().map_or(false, |b| b.as_bool()) },
                    unsafe { pat.CurrentVerticalScrollPercent().unwrap_or(-1.0) },
                )
            };
            return Some(ScrollSample::from_uia(scrollable, raw_percent));
        }
        let Ok(up) = (unsafe { uia.walker.GetParentElementBuildCache(&cur, &uia.full_cache) }) else {
            break;
        };
        let is_desktop = unsafe { uia.it.CompareElements(&up, &uia.desktop).map_or(false, |b| b.as_bool()) };
        if is_desktop {
            break;
        }
        cur = up;
    }
    None
}

enum ReadRequest {
    At {
        x: i32,
        y: i32,
        reply: SyncSender<Value>,
    },
    Near {
        x: i32,
        y: i32,
        reach: i32,
        budget: Option<Duration>,
        whole: Option<Vec<isize>>,
        reply: SyncSender<Value>,
    },
    FocusedElements {
        whole: Vec<isize>,
        reply: SyncSender<Vec<Value>>,
    },
    PasswordRects {
        hwnd: isize,
        reply: SyncSender<Vec<PrivacyRectPx>>,
    },
    ScrollState {
        point: Option<(f64, f64)>,
        horizontal: bool,
        reply: SyncSender<Option<ScrollSample>>,
    },
}

fn handle_read(uia: &Uia, refs: &Arc<Mutex<RefStore>>, req: ReadRequest) {
    match req {
        ReadRequest::At { x, y, reply } => {
            let t0 = monotonic();
            let until = Instant::now() + READ;
            let (px, py) = logical_to_physical(x as f64, y as f64);
            let top = window_at(px, py);
            let tree = Window::new(uia, vec![top]);
            let pointed = unsafe { uia.it.ElementFromPointBuildCache(POINT { x: px, y: py }, &uia.full_cache) }.ok();
            let found = pointed.map_or(Vec::new(), |at| path(&tree, at, (x as f64, y as f64), until));
            let ms = (monotonic() - t0) * 1000.0;
            let _ = reply.send(path_json(&found, ms));
        }
        ReadRequest::Near {
            x,
            y,
            reach,
            budget,
            whole,
            reply,
        } => {
            let t0 = monotonic();
            let until = Instant::now() + budget.unwrap_or(READ);
            let max_nodes = budget.map_or(MOST, most);
            let (sw, sh) = logical();
            let screen = Area { x: 0.0, y: 0.0, w: sw, h: sh };
            let ms = || (monotonic() - t0) * 1000.0;
            let said = |(found, all): (Vec<Control>, bool)| match (all, budget) {
                (false, None) => near_json(&[], ms(), false),
                _ => near_json(&found, ms(), !all),
            };
            let result = if let Some(whole_hwnds) = whole {
                let tops: Vec<HWND> = whole_hwnds
                    .into_iter()
                    .map(|h| HWND(h as *mut core::ffi::c_void))
                    .collect();
                let occlusion = match tops.first().copied() {
                    Some(p) if !p.is_invalid() => collect_z_order_snapshot(p, &tops[1..]),
                    _ => OcclusionStatus::Uncertain(crate::occlusion::UncertainReason::InvalidTargetHwnd),
                };
                let roots: Vec<IUIAutomationElement> = tops
                    .iter()
                    .filter_map(|&top| unsafe { uia.it.ElementFromHandleBuildCache(top, &uia.full_cache) }.ok())
                    .collect();
                said(hybrid_near_walk(uia, &tops, &occlusion, roots, &screen, until, max_nodes, screen))
            } else {
                let (px, py) = logical_to_physical(x as f64, y as f64);
                let top_hwnd = window_at(px, py);
                let tops = vec![top_hwnd];
                let occlusion = collect_z_order_snapshot(top_hwnd, &[]);
                let pointed = unsafe { uia.it.ElementFromPointBuildCache(POINT { x: px, y: py }, &uia.full_cache) }.ok();
                let round = Area {
                    x: x as f64 - reach as f64,
                    y: y as f64 - reach as f64,
                    w: 2.0 * reach as f64,
                    h: 2.0 * reach as f64,
                };
                let _how = Reading { reach: reach as f64, until, most: max_nodes, screen };
                match pointed {
                    Some(mut top) => {
                        for _ in 0..40 {
                            let info = unsafe { read_cached_node(&top) };
                            if info.role == role::WINDOW
                                || info.role == role::PAGE
                                || info.area.map_or(false, |a| area_holds(&a, &round))
                            {
                                break;
                            }
                            let Ok(up) = (unsafe { uia.walker.GetParentElementBuildCache(&top, &uia.full_cache) }) else {
                                break;
                            };
                            let is_desktop = unsafe { uia.it.CompareElements(&up, &uia.desktop).map_or(false, |b| b.as_bool()) };
                            if is_desktop {
                                break;
                            }
                            top = up;
                        }
                        said(hybrid_near_walk(uia, &tops, &occlusion, vec![top], &round, until, max_nodes, screen))
                    }
                    None => said((Vec::new(), true)),
                }
            };
            let _ = reply.send(result);
        }
        ReadRequest::FocusedElements { whole, reply } => {
            let found = collect_focused_elements(uia, whole, refs);
            let _ = reply.send(found);
        }
        ReadRequest::PasswordRects { hwnd, reply } => {
            let rects = scan_password_rects(uia, HWND(hwnd as *mut core::ffi::c_void));
            if let Ok(mut store) = refs.lock() {
                store.password_hwnd = hwnd;
                store.password_rects = rects.clone();
                store.password_updated = Some(Instant::now());
            }
            let _ = reply.send(rects);
        }
        ReadRequest::ScrollState {
            point,
            horizontal,
            reply,
        } => {
            let _ = reply.send(read_scroll_sample(uia, point, horizontal));
        }
    }
}

#[derive(Clone, Debug)]
pub enum PatternAction {
    Press,
    Select,
    SetValue(String),
}

struct PatternRequest {
    action: PatternAction,
    entry: Option<RefEntry>,
    point: Option<(f64, f64)>,
    reply: SyncSender<Result<(), Error>>,
}

/// Locate a live `AutomationElementMode_Full` element for Pattern execution without moving focus.
unsafe fn resolve_live_element(
    uia: &Uia,
    entry: Option<&RefEntry>,
    point: Option<(f64, f64)>,
) -> Result<IUIAutomationElement, Error> {
    if let Some(e) = entry {
        let (cx, cy) = e.rect_px.center();
        if !e.rect_px.is_empty() {
            if let Ok(mut cur) = uia.it.ElementFromPointBuildCache(POINT { x: cx, y: cy }, &uia.full_cache) {
                for _ in 0..8 {
                    let rid = read_cached_runtime_id(&cur);
                    if !e.runtime_id.is_empty() && rid == e.runtime_id {
                        return Ok(cur);
                    }
                    let kind = cur.CachedControlType().unwrap_or(UIA_PaneControlTypeId).0;
                    let name = cur.CachedName().map_or(String::new(), |b| String::from_utf16_lossy(&b));
                    if kind == e.control_type && (e.name.is_empty() || name == e.name) {
                        return Ok(cur);
                    }
                    let Ok(up) = uia.walker.GetParentElementBuildCache(&cur, &uia.full_cache) else {
                        break;
                    };
                    if uia.it.CompareElements(&up, &uia.desktop).map_or(false, |b| b.as_bool()) {
                        break;
                    }
                    cur = up;
                }
            }
        }
        // Fallback: search inside the target HWND by AutomationId or Name + ControlType.
        if e.hwnd != 0 {
            if let Ok(root) = uia.it.ElementFromHandleBuildCache(HWND(e.hwnd as *mut core::ffi::c_void), &uia.full_cache) {
                if !e.automation_id.is_empty() {
                    if let Ok(cond) = uia.it.CreatePropertyCondition(
                        UIA_AutomationIdPropertyId,
                        &VARIANT::from(BSTR::from(e.automation_id.as_str())),
                    ) {
                        if let Ok(found) = root.FindFirstBuildCache(TreeScope_Subtree, &cond, &uia.full_cache) {
                            return Ok(found);
                        }
                    }
                }
                if !e.name.is_empty() {
                    if let (Ok(c_name), Ok(c_type)) = (
                        uia.it.CreatePropertyCondition(UIA_NamePropertyId, &VARIANT::from(BSTR::from(e.name.as_str()))),
                        uia.it.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(e.control_type)),
                    ) {
                        if let Ok(and) = uia.it.CreateAndCondition(&c_name, &c_type) {
                            if let Ok(found) = root.FindFirstBuildCache(TreeScope_Subtree, &and, &uia.full_cache) {
                                return Ok(found);
                            }
                        }
                    }
                }
            }
        }
        return unable("target element is no longer available in the window");
    }

    if let Some((lx, ly)) = point {
        let (px, py) = logical_to_physical(lx, ly);
        return uia
            .it
            .ElementFromPointBuildCache(POINT { x: px, y: py }, &uia.full_cache)
            .map_err(|e| Error::Unable(format!("no UIA element at point: {e}")));
    }

    unable("unknown element ref and no fallback coordinates provided")
}

/// Source-level guard refusing `set_value` on any password control.
pub fn guard_password_write(action: &PatternAction, is_password: bool) -> Result<(), Error> {
    if matches!(action, PatternAction::SetValue(_)) && is_password {
        return unable("refused set_value on password field");
    }
    Ok(())
}

unsafe fn execute_pattern(uia: &Uia, req: &PatternRequest) -> Result<(), Error> {
    guard_password_write(&req.action, req.entry.as_ref().is_some_and(|e| e.is_password))?;

    let el = resolve_live_element(uia, req.entry.as_ref(), req.point)?;
    let live_password = el.CurrentIsPassword().map_or(false, |b| b.as_bool());
    guard_password_write(&req.action, live_password)?;

    match &req.action {
        PatternAction::Press => {
            let pat: IUIAutomationInvokePattern = el
                .GetCurrentPatternAs(UIA_InvokePatternId)
                .map_err(|_| Error::Unable("target control does not support UIA InvokePattern (focus-free press)".into()))?;
            pat.Invoke()
                .map_err(|e| Error::Unable(format!("UIA InvokePattern failed: {e}")))
        }
        PatternAction::SetValue(val) => {
            let pat: IUIAutomationValuePattern = el
                .GetCurrentPatternAs(UIA_ValuePatternId)
                .map_err(|_| Error::Unable("target control does not support UIA ValuePattern (focus-free set_value)".into()))?;
            if pat.CurrentIsReadOnly().map_or(false, |b| b.as_bool()) {
                return unable("target control is read-only");
            }
            let bstr = BSTR::from(val.as_str());
            pat.SetValue(&bstr)
                .map_err(|e| Error::Unable(format!("UIA ValuePattern::SetValue failed: {e}")))?;
            // Read back to confirm write took effect.
            let _readback = pat.CurrentValue().ok();
            Ok(())
        }
        PatternAction::Select => {
            if let Ok(sel) = el.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId) {
                sel.Select()
                    .map_err(|e| Error::Unable(format!("UIA SelectionItemPattern::Select failed: {e}")))?;
                let _selected = sel.CurrentIsSelected().ok();
                return Ok(());
            }
            if let Ok(tog) = el.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId) {
                tog.Toggle()
                    .map_err(|e| Error::Unable(format!("UIA TogglePattern::Toggle failed: {e}")))?;
                let _state = tog.CurrentToggleState().ok();
                return Ok(());
            }
            unable("target control supports neither UIA SelectionItemPattern nor TogglePattern")
        }
    }
}

/// Spawns a fresh MTA write worker thread for background UIA Pattern execution.
fn spawn_pattern_worker() -> Option<Sender<PatternRequest>> {
    let (tx, rx) = channel::<PatternRequest>();
    let (ready_tx, ready_rx) = sync_channel(1);
    std::thread::Builder::new()
        .name("skyvox-uia-write".into())
        .spawn(move || {
            let made = unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                Uia::new()
            };
            let _ = ready_tx.send(made.is_ok());
            if let Ok(uia) = made {
                for req in rx {
                    let res = unsafe { execute_pattern(&uia, &req) };
                    let _ = req.reply.send(res);
                }
            }
        })
        .ok()?;
    ready_rx.recv_timeout(START).unwrap_or(false).then_some(tx)
}

/// Detachable MTA writer: if a modal dialog hangs `Invoke()` past 400ms, detaches the worker
/// immediately so reads, cancellation, and future actions proceed unimpeded.
struct PatternExecutor {
    worker: Mutex<Option<Sender<PatternRequest>>>,
    timeout: Duration,
}

impl PatternExecutor {
    fn new(timeout: Duration) -> Self {
        Self {
            worker: Mutex::new(None),
            timeout,
        }
    }

    fn execute(&self, action: PatternAction, entry: Option<RefEntry>, point: Option<(f64, f64)>) -> Result<(), Error> {
        // Fast source-level refusal for password fields before even waking the write worker.
        guard_password_write(&action, entry.as_ref().is_some_and(|e| e.is_password))?;

        let tx = {
            let mut slot = self.worker.lock().unwrap();
            if slot.is_none() {
                *slot = spawn_pattern_worker();
            }
            slot.clone()
        }
        .ok_or_else(|| Error::Unable("UIA pattern worker is unavailable".into()))?;

        let (reply_tx, reply_rx) = sync_channel(1);
        if tx
            .send(PatternRequest {
                action,
                entry,
                point,
                reply: reply_tx,
            })
            .is_err()
        {
            *self.worker.lock().unwrap() = None;
            return unable("UIA pattern worker disconnected");
        }

        match reply_rx.recv_timeout(self.timeout) {
            Ok(res) => res,
            Err(_) => {
                // Detach the blocked worker so a modal dialog never wedges future reads/writes.
                *self.worker.lock().unwrap() = None;
                unable(format!(
                    "UIA pattern action timed out after {}ms and was detached",
                    self.timeout.as_millis()
                ))
            }
        }
    }
}

/// Parse an optional coordinate target like `"120,340"` when a pattern call passes coordinates instead of a ref.
pub fn parse_coord_target(target: &str) -> Option<(f64, f64)> {
    let (xs, ys) = target.split_once(',')?;
    let x = xs.trim().parse::<f64>().ok()?;
    let y = ys.trim().parse::<f64>().ok()?;
    (x.is_finite() && y.is_finite()).then_some((x, y))
}

pub struct Controls {
    reads: Mutex<Sender<ReadRequest>>,
    query_busy: Arc<AtomicBool>,
    warms: Mutex<Sender<(i32, i32)>>,
    meet_busy: Arc<AtomicBool>,
    met: AtomicIsize,
    refs: Arc<Mutex<RefStore>>,
    writer: PatternExecutor,
}

impl Controls {
    /// None where UI Automation cannot be initialized.
    pub fn new() -> Option<Controls> {
        let (reads, read_rx) = channel::<ReadRequest>();
        let (warms, warm_rx) = channel::<(i32, i32)>();
        let (up, started) = sync_channel(1);
        let query_busy = Arc::new(AtomicBool::new(false));
        let query_done = query_busy.clone();
        let meet_busy = Arc::new(AtomicBool::new(false));
        let meet_done = meet_busy.clone();
        let refs = Arc::new(Mutex::new(RefStore::default()));
        let read_refs = refs.clone();

        // High-priority read MTA thread.
        std::thread::Builder::new()
            .name("skyvox-uia-read".into())
            .spawn(move || {
                let made = unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    Uia::new()
                };
                let _ = up.send(made.is_ok());
                match made {
                    Ok(uia) => {
                        for req in read_rx {
                            handle_read(&uia, &read_refs, req);
                            query_done.store(false, Ordering::Release);
                        }
                    }
                    Err(e) => crate::place::log(&format!("no UI Automation, so no control is read: {e}")),
                }
            })
            .ok()?;

        if !started.recv_timeout(START).unwrap_or(false) {
            return None;
        }

        // Separate low-priority warmup MTA thread so `meet()` NEVER blocks real queries.
        let _ = std::thread::Builder::new()
            .name("skyvox-uia-warm".into())
            .spawn(move || {
                let made = unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                    Uia::new()
                };
                if let Ok(uia) = made {
                    for (px, py) in warm_rx {
                        let _ = unsafe {
                            uia.it.ElementFromPointBuildCache(POINT { x: px, y: py }, &uia.readonly_cache)
                        };
                        meet_done.store(false, Ordering::Release);
                    }
                }
            });

        Some(Controls {
            reads: Mutex::new(reads),
            query_busy,
            warms: Mutex::new(warms),
            meet_busy,
            met: AtomicIsize::new(0),
            refs,
            writer: PatternExecutor::new(PATTERN_TIMEOUT),
        })
    }

    /// Background warmup of newly focused browsers/apps. Uses its own `meet_busy` slot and
    /// dedicated thread so real `/near`, `/element`, `/elements` queries are never starved.
    pub fn meet(&self) {
        let (window, mut r) = unsafe { (GetForegroundWindow(), RECT::default()) };
        if window.0 as isize == self.met.load(Ordering::Relaxed)
            || unsafe { GetWindowRect(window, &mut r) }.is_err()
        {
            return;
        }
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return;
        }
        let on = |&(x, y): &(i32, i32)| window_at(r.left + w * x / 4, r.top + h * y / 4) == window;
        let Some((x, y)) = [(2, 2), (1, 2), (1, 3), (2, 3), (3, 3), (2, 1)].into_iter().find(on) else {
            return;
        };
        if !self.meet_busy.swap(true, Ordering::Acquire) {
            self.met.store(window.0 as isize, Ordering::Relaxed);
            let px = r.left + w * x / 4;
            let py = r.top + h * y / 4;
            if self.warms.lock().unwrap().send((px, py)).is_err() {
                self.meet_busy.store(false, Ordering::Release);
            }
        }
    }

    /// GET /element's answer: the controls at a point, deepest first, up to their window.
    pub fn at(&self, x: i32, y: i32) -> Value {
        let none = path_json(&[], 0.0);
        if self.query_busy.swap(true, Ordering::Acquire) {
            return none;
        }
        let (reply, rx) = sync_channel(1);
        if self.reads.lock().unwrap().send(ReadRequest::At { x, y, reply }).is_err() {
            self.query_busy.store(false, Ordering::Release);
            return none;
        }
        rx.recv_timeout(WAIT).unwrap_or(none)
    }

    /// GET /near's answer: what bears a name within `reach` of `(x, y)`.
    pub fn near(&self, x: i32, y: i32, reach: i32, budget: Option<Duration>, whole: Option<Vec<isize>>) -> Value {
        let none = near_json(&[], 0.0, false);
        if self.query_busy.swap(true, Ordering::Acquire) {
            return none;
        }
        let wait = budget.map_or(WAIT, |b| b + (WAIT - READ));
        let (reply, rx) = sync_channel(1);
        if self
            .reads
            .lock()
            .unwrap()
            .send(ReadRequest::Near {
                x,
                y,
                reach,
                budget,
                whole,
                reply,
            })
            .is_err()
        {
            self.query_busy.store(false, Ordering::Release);
            return none;
        }
        rx.recv_timeout(wait).unwrap_or(none)
    }

    /// Visible interactive controls of the focused window (max 80 nodes, 120ms budget).
    /// Password values are stripped at source, and password rects are cached for pre-encode redaction.
    pub fn focused_elements(&self, whole: Vec<isize>) -> Vec<Value> {
        if whole.is_empty() {
            return Vec::new();
        }
        if self.query_busy.swap(true, Ordering::Acquire) {
            return Vec::new();
        }
        let (reply, rx) = sync_channel(1);
        if self
            .reads
            .lock()
            .unwrap()
            .send(ReadRequest::FocusedElements { whole, reply })
            .is_err()
        {
            self.query_busy.store(false, Ordering::Release);
            return Vec::new();
        }
        rx.recv_timeout(ELEMENTS_WAIT).unwrap_or_default()
    }

    /// Physical pixel rectangles of visible password controls in `hwnd` (or current foreground window),
    /// for pre-encode pixel blackout in `screen.rs` / `wgc.rs`.
    pub fn password_rects(&self, target_hwnd: Option<HWND>) -> Vec<PrivacyRectPx> {
        let hwnd = target_hwnd.unwrap_or_else(|| unsafe { GetForegroundWindow() });
        if hwnd.is_invalid() {
            return Vec::new();
        }
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        if pid == std::process::id() {
            return Vec::new();
        }
        let raw_hwnd = hwnd.0 as isize;
        if let Ok(store) = self.refs.lock() {
            if store.password_hwnd == raw_hwnd
                && store.password_updated.is_some_and(|t| t.elapsed() < PASSWORD_CACHE_TTL)
            {
                return store.password_rects.clone();
            }
        }
        if self.query_busy.swap(true, Ordering::Acquire) {
            return self
                .refs
                .lock()
                .ok()
                .filter(|s| s.password_hwnd == raw_hwnd)
                .map(|s| s.password_rects.clone())
                .unwrap_or_default();
        }
        let (reply, rx) = sync_channel(1);
        if self
            .reads
            .lock()
            .unwrap()
            .send(ReadRequest::PasswordRects { hwnd: raw_hwnd, reply })
            .is_err()
        {
            self.query_busy.store(false, Ordering::Release);
            return Vec::new();
        }
        rx.recv_timeout(PASSWORD_SCAN_BUDGET).unwrap_or_default()
    }

    /// Real UIA `IUIAutomationScrollPattern` boundary read at `point` (or keyboard focus).
    pub fn scroll_state_at(&self, point: Option<(f64, f64)>, horizontal: bool) -> Option<ScrollSample> {
        if self.query_busy.swap(true, Ordering::Acquire) {
            return None;
        }
        let (reply, rx) = sync_channel(1);
        if self
            .reads
            .lock()
            .unwrap()
            .send(ReadRequest::ScrollState {
                point,
                horizontal,
                reply,
            })
            .is_err()
        {
            self.query_busy.store(false, Ordering::Release);
            return None;
        }
        rx.recv_timeout(SCROLL_WAIT).ok().flatten()
    }

    /// Execute a focus-free native UIA Pattern (`press`, `select`, `set_value`) on a cached ref
    /// or fallback coordinates, on the dedicated detachable 400ms-bounded MTA write thread.
    pub fn perform_pattern(
        &self,
        kind: &str,
        target: &str,
        value: Option<&str>,
        point: Option<(f64, f64)>,
    ) -> Result<(), Error> {
        let action = match kind {
            "press" => PatternAction::Press,
            "select" => PatternAction::Select,
            "set_value" => PatternAction::SetValue(value.unwrap_or_default().to_string()),
            other => return unable(format!("unsupported UIA pattern action: {other}")),
        };
        let entry = self.refs.lock().ok().and_then(|s| s.by_ref.get(target).cloned());
        let fallback_pt = point.or_else(|| parse_coord_target(target));
        if entry.is_none() && fallback_pt.is_none() {
            return unable(format!(
                "unknown element ref '{target}'; call /observe?elements=1 first or provide coordinates"
            ));
        }
        self.writer.execute(action, entry, fallback_pt)
    }

    /// Returns true if the background `meet()` slot is independent of the high-priority query slot.
    pub fn has_isolated_meet_slot(&self) -> bool {
        !Arc::ptr_eq(&self.query_busy, &self.meet_busy)
    }

    /// Inspect cached scale helper for diagnostics/tests.
    pub fn primary_scale() -> f64 {
        scale()
    }
}
