//! Single-Window Exclusive Scope ("One Window Only") capture.
//!
//! Binds desktop observation to one exact authorized `HWND` via `kalino_agent_core::desktop::SingleWindowScope`
//! (tracking `hwnd`, `pid`, `pid_created_at` from `GetProcessTimes`, and `generation`).
//!
//! Security invariants:
//! - Before every capture, re-validates that the window is still alive, not minimized, in foreground,
//!   owned by the exact same PID (not reused), and matches the authorized generation.
//! - Uses `PrintWindow(hwnd, dc, PW_RENDERFULLCONTENT)` so occluding windows (e.g. IM popups or
//!   private dialogs sitting on top) are NEVER leaked into the captured frame.
//! - Applies pre-encode password field redaction in window-local physical coordinates.
//! - **NEVER silently falls back to fullscreen `BitBlt`**: if the scoped window is closed, destroyed,
//!   minimized, unfocused, or its generation/PID mismatches, returns an explicit error immediately.

use super::screen::{apply_privacy_redaction, monitor_scale, Dib};
use crate::desktop::{LiveWindowState, ScopeInvalidReason, SingleWindowScope};
use crate::frame::Frame;
use crate::geometry::CloseupCrop;
use crate::privacy::{PrivacyPolicy, RectPx as PrivacyRectPx};
use crate::wire::{unable, Error};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HWND, RECT};
use windows::Win32::Graphics::Gdi::{GdiFlush, MonitorFromWindow, MONITOR_DEFAULTTONEAREST};
use windows::Win32::Storage::Xps::{PrintWindow, PRINT_WINDOW_FLAGS};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow,
};

/// `PW_RENDERFULLCONTENT` (0x00000002): renders DWM/DirectComposition windows even when occluded.
const PW_RENDERFULLCONTENT_FLAG: PRINT_WINDOW_FLAGS = PRINT_WINDOW_FLAGS(0x0000_0002);

/// Result of a verified single-window capture.
pub struct ScopedCapture {
    pub frame: Frame,
    /// Physical virtual-desktop origin `(left, top)` of pixel `(0, 0)` of `frame`.
    pub origin_px: (i32, i32),
    /// Per-monitor DPI scale of the window.
    pub scale: f64,
}

impl ScopedCapture {
    /// Lossless native-pixel close-up crop inside the scoped window frame.
    pub fn closeup_logical(&self, lx: f64, ly: f64, lw: f64, lh: f64) -> Result<CloseupCrop, Error> {
        let s = if self.scale.is_finite() && self.scale > 0.0 {
            self.scale
        } else {
            1.0
        };
        CloseupCrop::from_physical(
            &self.frame,
            self.origin_px,
            lx * s,
            ly * s,
            lw * s,
            lh * s,
            s,
            None,
        )
        .map_err(Error::Unable)
    }
}

/// Read the immutable creation timestamp of `pid` (100ns FILETIME ticks) to defeat PID reuse.
pub fn process_creation_time(pid: u32) -> Option<u64> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let proc = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut creation, mut exit, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let ok = GetProcessTimes(proc, &mut creation, &mut exit, &mut kernel, &mut user).is_ok();
        let _ = CloseHandle(proc);
        if !ok {
            return None;
        }
        Some(((creation.dwHighDateTime as u64) << 32) | (creation.dwLowDateTime as u64))
    }
}

/// Construct a [`SingleWindowScope`] authorization for a live `HWND` at `generation`.
pub fn scope_for_hwnd(hwnd: HWND, generation: u64) -> Result<SingleWindowScope, Error> {
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return unable("cannot lock single-window scope: target HWND is not a live window");
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    if pid == 0 {
        return unable("cannot lock single-window scope: unable to resolve window PID");
    }
    let created = process_creation_time(pid)
        .ok_or_else(|| Error::Unable("cannot lock single-window scope: unable to query process creation time".into()))?;
    Ok(SingleWindowScope::new(hwnd.0 as usize as u64, pid, created, generation))
}

/// Probe the live OS identity state of `hwnd` for strict validation against a [`SingleWindowScope`].
pub fn probe_live_state(hwnd: HWND, current_generation: u64) -> LiveWindowState {
    let alive = !hwnd.is_invalid() && unsafe { IsWindow(Some(hwnd)).as_bool() };
    if !alive {
        return LiveWindowState {
            hwnd: hwnd.0 as usize as u64,
            pid: 0,
            pid_created_at: 0,
            generation: current_generation,
            alive: false,
            foreground: false,
        };
    }
    let mut pid = 0u32;
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    let pid_created_at = process_creation_time(pid).unwrap_or(0);
    let foreground = unsafe { GetForegroundWindow() } == hwnd;
    LiveWindowState {
        hwnd: hwnd.0 as usize as u64,
        pid,
        pid_created_at,
        generation: current_generation,
        alive,
        foreground,
    }
}

fn describe_invalid(reason: ScopeInvalidReason) -> &'static str {
    match reason {
        ScopeInvalidReason::EmptyScope => "single-window scope is empty",
        ScopeInvalidReason::WindowDestroyed => "scoped window was closed or destroyed",
        ScopeInvalidReason::NotForeground => "scoped window is no longer in the foreground",
        ScopeInvalidReason::HwndMismatch => "scoped window handle mismatch",
        ScopeInvalidReason::PidMismatch => "scoped window PID mismatch",
        ScopeInvalidReason::PidReused => "scoped window process exited and PID was reused",
        ScopeInvalidReason::GenerationMismatch => "single-window authorization generation changed",
    }
}

/// Strictly verify `scope` against the live OS window state. Never falls back to fullscreen.
pub fn validate_scope(scope: &SingleWindowScope, current_generation: u64) -> Result<HWND, Error> {
    if scope.hwnd == 0 {
        return unable("single-window scope halted: empty HWND (refusing fullscreen fallback)");
    }
    let hwnd = HWND(scope.hwnd as usize as *mut core::ffi::c_void);
    let live = probe_live_state(hwnd, current_generation);
    scope.validate_against(&live).map_err(|reason| {
        Error::Unable(format!(
            "single-window scope paused: {} (refusing fullscreen fallback)",
            describe_invalid(reason)
        ))
    })?;
    if unsafe { IsIconic(hwnd).as_bool() } {
        return unable("single-window scope paused: scoped window is minimized (refusing fullscreen fallback)");
    }
    Ok(hwnd)
}

/// Capture a single verified `HWND` exclusively using `PrintWindow(PW_RENDERFULLCONTENT)`.
///
/// Guarantees that:
/// 1. Occluding windows on top of `hwnd` are excluded from the output frame.
/// 2. Password fields inside `hwnd` are blacked out prior to encoding.
/// 3. Any invalidation or capture error fails closed instead of silently falling back to fullscreen.
pub fn capture_scoped_window(
    scope: &SingleWindowScope,
    current_generation: u64,
    policy: &PrivacyPolicy,
    password_rects: &[PrivacyRectPx],
) -> Result<ScopedCapture, Error> {
    let hwnd = validate_scope(scope, current_generation)?;
    capture_hwnd_exclusive(hwnd, policy, password_rects)
}

/// Direct `PrintWindow` exclusive capture of one live non-minimized `HWND` (never reads screen DC).
pub fn capture_hwnd_exclusive(
    hwnd: HWND,
    policy: &PrivacyPolicy,
    password_rects: &[PrivacyRectPx],
) -> Result<ScopedCapture, Error> {
    if hwnd.is_invalid() || !unsafe { IsWindow(Some(hwnd)).as_bool() } {
        return unable("single-window capture failed: window does not exist");
    }
    if unsafe { IsIconic(hwnd).as_bool() } {
        return unable("single-window capture failed: window is minimized");
    }
    let mut rect = RECT::default();
    if unsafe { GetWindowRect(hwnd, &mut rect) }.is_err() {
        return unable("single-window capture failed: GetWindowRect failed");
    }
    let w = rect.right - rect.left;
    let h = rect.bottom - rect.top;
    if w <= 0 || h <= 0 {
        return unable("single-window capture failed: window has empty bounds");
    }

    let dib = Dib::new(w, h)?;
    let ok = unsafe {
        let full = PrintWindow(hwnd, dib.dc, PW_RENDERFULLCONTENT_FLAG).as_bool();
        if full {
            true
        } else {
            PrintWindow(hwnd, dib.dc, PRINT_WINDOW_FLAGS(0)).as_bool()
        }
    };
    unsafe {
        let _ = GdiFlush();
    }
    if !ok {
        return unable("single-window capture failed: PrintWindow refused (never falling back to fullscreen)");
    }

    let mut frame = Frame::new(w as usize, h as usize, dib.pixels().to_vec()).map_err(Error::Unable)?;
    // Apply password-field redaction in window-local physical coordinates.
    let _ = apply_privacy_redaction(&mut frame, (rect.left, rect.top), policy, &[], password_rects);
    let mon = unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) };
    let scale = monitor_scale(mon);

    Ok(ScopedCapture {
        frame,
        origin_px: (rect.left, rect.top),
        scale,
    })
}
