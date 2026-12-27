//! Screen geometry, multi-monitor mixed-DPI coordinate mapping, GDI capture, pre-encode
//! pixel-level privacy redaction, and native-pixel close-up cropping.
//!
//! Default `grab()` captures the primary monitor for backwards compatibility while supporting
//! multi-monitor virtual desktop bounds (including negative secondary-monitor origins and
//! mixed 100%/125%/150%/200% DPI scaling) via `kalino_agent_core::geometry::VirtualDesktop`.
//! Every captured frame runs through `kalino_agent_core::privacy::redact_frame` before encoding.

use super::apps;
use crate::frame::{shrink, Frame, Region};
use crate::geometry::{CloseupCrop, MonitorRect, VirtualDesktop};
use crate::privacy::{redact_frame_counted, PrivacyPolicy, RectPx as PrivacyRectPx};
use crate::wire::{unable, Error};
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use windows::core::{w, BOOL};
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::*;

/// The primary screen's size in pixels.
pub fn pixels() -> (i32, i32) {
    unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) }
}

/// The virtual desktop bounding box `(origin_x, origin_y, width, height)` in physical pixels.
/// Handles secondary monitors placed to the left or above the primary monitor (negative origins).
pub fn virtual_bounds_px() -> (i32, i32, i32, i32) {
    unsafe {
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let w = GetSystemMetrics(SM_CXVIRTUALSCREEN);
        let h = GetSystemMetrics(SM_CYVIRTUALSCREEN);
        if w > 0 && h > 0 {
            return (x, y, w, h);
        }
    }
    let (w, h) = pixels();
    (0, 0, w, h)
}

/// How many pixels make one logical unit on the primary screen (1.25 at 120 dpi).
pub fn scale() -> f64 {
    unsafe {
        let m = MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY);
        monitor_scale(m)
    }
}

pub fn monitor_scale(m: HMONITOR) -> f64 {
    unsafe {
        let (mut x, mut y) = (96u32, 96u32);
        if GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y).is_err() || x == 0 {
            return 1.0;
        }
        x as f64 / 96.0
    }
}

/// Enumerate all online monitors with physical pixel bounds, primary flag, and per-monitor DPI scale.
pub fn enumerate_monitors() -> Vec<MonitorRect> {
    unsafe extern "system" fn each(
        hmon: HMONITOR,
        _hdc: HDC,
        _rect: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let out = unsafe { &mut *(data.0 as *mut Vec<MonitorRect>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = std::mem::size_of::<MONITORINFOEXW>() as u32;
        if unsafe { GetMonitorInfoW(hmon, &mut info.monitorInfo as *mut MONITORINFO) }.as_bool() {
            let r = info.monitorInfo.rcMonitor;
            let w = (r.right - r.left).max(0) as u32;
            let h = (r.bottom - r.top).max(0) as u32;
            if w > 0 && h > 0 {
                let end = info
                    .szDevice
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.szDevice.len());
                let name = String::from_utf16_lossy(&info.szDevice[..end]);
                let id = if name.is_empty() {
                    format!("MONITOR_{}", out.len() + 1)
                } else {
                    name
                };
                let primary = (info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY) != 0;
                let s = monitor_scale(hmon);
                out.push(MonitorRect::new(id, r.left, r.top, w, h, s, primary));
            }
        }
        BOOL(1)
    }

    let mut monitors = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(each), LPARAM(&mut monitors as *mut _ as isize));
    }
    if monitors.is_empty() {
        let (w, h) = pixels();
        if w > 0 && h > 0 {
            monitors.push(MonitorRect::new("PRIMARY", 0, 0, w as u32, h as u32, scale(), true));
        }
    }
    monitors
}

/// Build the live multi-monitor mixed-DPI [`VirtualDesktop`] coordinate model.
pub fn virtual_desktop() -> VirtualDesktop {
    VirtualDesktop::new(enumerate_monitors())
}

/// Map a unified logical coordinate `(lx, ly)` to physical virtual desktop pixels.
/// Accurately handles negative coordinates on secondary monitors left/above primary and mixed DPI.
pub fn logical_to_physical(lx: f64, ly: f64) -> (i32, i32) {
    let vd = virtual_desktop();
    if let Some((px, py)) = vd.logical_to_physical(lx, ly) {
        return (px.floor() as i32, py.floor() as i32);
    }
    let s = scale();
    ((lx * s).floor() as i32, (ly * s).floor() as i32)
}

/// Map a physical virtual desktop pixel `(px, py)` back to unified logical coordinates.
pub fn physical_to_logical(px: i32, py: i32) -> (f64, f64) {
    let vd = virtual_desktop();
    if let Some((lx, ly)) = vd.physical_to_logical(px as f64, py as f64) {
        return (lx, ly);
    }
    let s = scale();
    (px as f64 / s, py as f64 / s)
}

/// The primary screen's size in logical units, the space actions are in.
pub fn logical() -> (f64, f64) {
    let (w, h) = pixels();
    let s = scale();
    ((w as f64 / s).round(), (h as f64 / s).round())
}

/// The taskbar's strip of the primary screen; None when it does not show (it hides itself, or a window is over it).
pub fn taskbar() -> Option<Region> {
    unsafe {
        let bar = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
        let mut r = RECT::default();
        GetWindowRect(bar, &mut r).ok()?;
        let middle = WindowFromPoint(POINT { x: (r.left + r.right) / 2, y: (r.top + r.bottom) / 2 });
        if GetAncestor(middle, GA_ROOT) != bar {
            return None;
        }
        Region::at(r.left.into(), r.top.into(), (r.right - r.left).into(), (r.bottom - r.top).into())
    }
}

fn process_name(pid: u32) -> String {
    let full = apps::process_path(pid);
    Path::new(&full).file_name().map(|s| s.to_string_lossy().into_owned()).unwrap_or(full)
}

/// Enumerate visible, non-minimized, non-cloaked top-level windows (excluding SkyVox's own overlays)
/// matching [`PrivacyPolicy::should_redact_window`], returning their physical desktop rectangles.
pub fn collect_sensitive_window_rects(policy: &PrivacyPolicy) -> Vec<PrivacyRectPx> {
    if !policy.blackout_enabled {
        return Vec::new();
    }
    let self_pid = std::process::id();
    let mut rects = Vec::new();
    for h in apps::top_level() {
        let mut pid = 0u32;
        unsafe {
            if !IsWindowVisible(h).as_bool() || IsIconic(h).as_bool() {
                continue;
            }
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == 0 || pid == self_pid {
                continue;
            }
        }
        if apps::cloaked(h) {
            continue;
        }
        let cls = apps::class(h);
        if matches!(
            cls.as_str(),
            "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd"
        ) {
            continue;
        }
        let proc_name = process_name(pid);
        let title = apps::text(h);
        if !policy.should_redact_window(&proc_name, &title) {
            continue;
        }
        let r = apps::bounds(h);
        if r.right > r.left && r.bottom > r.top {
            rects.push(PrivacyRectPx::from_xyxy(r.left, r.top, r.right, r.bottom));
        }
    }
    rects
}

/// Translate physical desktop rectangles into `frame`-local coordinates (relative to `frame_origin`)
/// and paint charcoal-black privacy masks in place before JPEG/PNG encoding.
pub fn apply_privacy_redaction(
    frame: &mut Frame,
    frame_origin: (i32, i32),
    policy: &PrivacyPolicy,
    sensitive_windows: &[PrivacyRectPx],
    password_rects: &[PrivacyRectPx],
) -> usize {
    if !policy.blackout_enabled {
        return 0;
    }
    let extra_pw = if policy.should_redact_passwords() {
        password_rects.len()
    } else {
        0
    };
    if sensitive_windows.is_empty() && extra_pw == 0 {
        return 0;
    }
    let mut local = Vec::with_capacity(sensitive_windows.len() + extra_pw);
    let shift = |r: &PrivacyRectPx| {
        PrivacyRectPx::new(
            r.x.saturating_sub(frame_origin.0),
            r.y.saturating_sub(frame_origin.1),
            r.width,
            r.height,
        )
    };
    for r in sensitive_windows {
        local.push(shift(r));
    }
    if policy.should_redact_passwords() {
        for r in password_rects {
            local.push(shift(r));
        }
    }
    redact_frame_counted(frame, &local)
}

/// A bitmap in memory GDI draws into, its pixels readable as they are.
pub struct Dib {
    pub dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pub bits: *mut u8,
    pub w: i32,
    pub h: i32,
}

unsafe impl Send for Dib {}

impl Dib {
    pub fn new(w: i32, h: i32) -> Result<Dib, Error> {
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return unable("no memory device context");
            }
            let mut info = BITMAPINFO::default();
            info.bmiHeader = BITMAPINFOHEADER {
                biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w,
                biHeight: -h,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bitmap = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(b) => b,
                Err(e) => {
                    let _ = DeleteDC(dc);
                    return unable(format!("no bitmap of {w} by {h}: {e}"));
                }
            };
            let old = SelectObject(dc, bitmap.into());
            Ok(Dib { dc, bitmap, old, bits: bits as *mut u8, w, h })
        }
    }

    pub fn pixels(&self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.bits, (self.w * self.h * 4) as usize) }
    }
}

impl Drop for Dib {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub struct Screen {
    dib: Mutex<Option<Dib>>,
    cursors: Mutex<HashMap<isize, ((i32, i32), (i32, i32))>>,
    policy: Arc<Mutex<PrivacyPolicy>>,
}

impl Screen {
    pub fn new() -> Screen {
        Screen {
            dib: Mutex::new(None),
            cursors: Mutex::new(HashMap::new()),
            policy: Arc::new(Mutex::new(PrivacyPolicy::default())),
        }
    }

    pub fn set_privacy_policy(&self, policy: PrivacyPolicy) {
        *self.policy.lock().unwrap() = policy;
    }

    pub fn privacy_policy(&self) -> PrivacyPolicy {
        self.policy.lock().unwrap().clone()
    }

    fn bitblt_rect(&self, origin_x: i32, origin_y: i32, w: i32, h: i32) -> Result<Frame, Error> {
        if w <= 0 || h <= 0 {
            return unable("invalid capture dimensions");
        }
        let mut slot = self.dib.lock().unwrap();
        if slot.as_ref().map_or(true, |d| d.w != w || d.h != h) {
            *slot = None;
            *slot = Some(Dib::new(w, h)?);
        }
        let d = slot.as_ref().unwrap();
        unsafe {
            let screen = GetDC(None);
            let done = BitBlt(
                d.dc,
                0,
                0,
                w,
                h,
                Some(screen),
                origin_x,
                origin_y,
                ROP_CODE(SRCCOPY.0 | CAPTUREBLT.0),
            );
            ReleaseDC(None, screen);
            let _ = GdiFlush();
            if let Err(e) = done {
                return unable(format!("the screen cannot be read now: {e}"));
            }
        }
        Frame::new(w as usize, h as usize, d.pixels().to_vec()).map_err(Error::Unable)
    }

    /// Primary screen grab with pre-encode pixel-level privacy redaction (sensitive windows + passwords).
    pub fn grab_with_redaction(&self, password_rects: &[PrivacyRectPx]) -> Result<Frame, Error> {
        let policy = self.privacy_policy();
        let (w, h) = pixels();
        let mut frame = self.bitblt_rect(0, 0, w, h)?;
        let win_rects = collect_sensitive_window_rects(&policy);
        apply_privacy_redaction(&mut frame, (0, 0), &policy, &win_rects, password_rects);
        Ok(frame)
    }

    /// Full multi-monitor virtual desktop grab (including negative secondary-monitor origins)
    /// with pre-encode pixel-level privacy redaction.
    pub fn grab_virtual_with_redaction(
        &self,
        password_rects: &[PrivacyRectPx],
    ) -> Result<(Frame, VirtualDesktop), Error> {
        let policy = self.privacy_policy();
        let vd = virtual_desktop();
        let (ox, oy, w, h) = match vd.physical_bounds() {
            Some(b) if b.width > 0 && b.height > 0 => (b.origin_x, b.origin_y, b.width as i32, b.height as i32),
            _ => virtual_bounds_px(),
        };
        let mut frame = self.bitblt_rect(ox, oy, w, h)?;
        let win_rects = collect_sensitive_window_rects(&policy);
        apply_privacy_redaction(&mut frame, (ox, oy), &policy, &win_rects, password_rects);
        Ok((frame, vd))
    }

    /// Primary screen now, without the pointer, in pixels (pre-redacted).
    pub fn grab(&self) -> Result<Frame, Error> {
        self.grab_with_redaction(&[])
    }

    /// Lossless native-pixel close-up crop for logical region `(lx, ly, lw, lh)` directly from the
    /// full-resolution pre-redacted frame (auto-switching to virtual desktop capture for secondary monitors).
    pub fn closeup(
        &self,
        lx: f64,
        ly: f64,
        lw: f64,
        lh: f64,
        password_rects: &[PrivacyRectPx],
    ) -> Result<CloseupCrop, Error> {
        let (pw, ph) = logical();
        let on_primary = lx >= 0.0 && ly >= 0.0 && (lx + lw) <= pw && (ly + lh) <= ph;
        if on_primary {
            let frame = self.grab_with_redaction(password_rects)?;
            CloseupCrop::from_single_screen_logical(&frame, lx, ly, lw, lh, scale()).map_err(Error::Unable)
        } else {
            let (frame, vd) = self.grab_virtual_with_redaction(password_rects)?;
            CloseupCrop::from_logical(&frame, &vd, lx, ly, lw, lh).map_err(Error::Unable)
        }
    }

    /// The screen as it was last grabbed; black when it has not been at its size now; an error when the screen has no
    /// size now.
    pub fn last(&self) -> Result<Frame, Error> {
        let (w, h) = pixels();
        let pixels = match self.dib.lock().unwrap().as_ref().filter(|d| (d.w, d.h) == (w, h)) {
            Some(d) => d.pixels().to_vec(),
            None => vec![0; (w * h * 4) as usize],
        };
        Frame::new(w as usize, h as usize, pixels).map_err(Error::Unable)
    }

    /// The picture the host gets: one pixel a logical unit (or `width` pixels wide when that is narrower), the
    /// pointer drawn in.
    pub fn composed(&self, f: &Frame, width: usize) -> Result<Frame, Error> {
        let s = scale();
        let logical = ((f.width as f64 / s).round() as usize).max(1);
        let target = if width > 0 && width < logical { width } else { logical };
        let mut picture = shrink(f, target);
        let s = picture.width as f64 / f.width as f64;
        self.draw_pointer(&mut picture, s);
        Ok(picture)
    }

    /// A pointer's hot spot and size in pixels, kept by its handle.
    fn cursor(&self, h: HCURSOR) -> Option<((i32, i32), (i32, i32))> {
        let key = h.0 as isize;
        if let Some(c) = self.cursors.lock().unwrap().get(&key) {
            return Some(*c);
        }
        unsafe {
            let mut info = ICONINFO::default();
            GetIconInfo(HICON(h.0), &mut info).ok()?;
            let mut bm = BITMAP::default();
            let (of, mono) = if !info.hbmColor.is_invalid() { (info.hbmColor, false) } else { (info.hbmMask, true) };
            GetObjectW(of.into(), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _));
            for b in [info.hbmColor, info.hbmMask] {
                if !b.is_invalid() {
                    let _ = DeleteObject(b.into());
                }
            }
            let size = (bm.bmWidth, if mono { bm.bmHeight / 2 } else { bm.bmHeight });
            if size.0 <= 0 || size.1 <= 0 {
                return None;
            }
            let c = ((info.xHotspot as i32, info.yHotspot as i32), size);
            self.cursors.lock().unwrap().insert(key, c);
            Some(c)
        }
    }

    /// The pointer as Windows draws it (arrows, the I-beam that inverts what is under it, hands), at `s` picture
    /// pixels a screen pixel.
    fn draw_pointer(&self, p: &mut Frame, s: f64) {
        unsafe {
            let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut ci).is_err() || ci.flags.0 & CURSOR_SHOWING.0 == 0 || ci.hCursor.is_invalid() {
                return;
            }
            let Some(((hx, hy), (cw, ch))) = self.cursor(ci.hCursor) else { return };
            let (w, h) = (((cw as f64) * s).round().max(1.0) as i32, ((ch as f64) * s).round().max(1.0) as i32);
            let x = ((ci.ptScreenPos.x - hx) as f64 * s).round() as i32;
            let y = ((ci.ptScreenPos.y - hy) as f64 * s).round() as i32;
            let Ok(patch) = Dib::new(w, h) else { return };
            let (pw, ph) = (p.width as i32, p.height as i32);
            let area = patch.pixels();
            let copy = |area: &mut [u8], pic: &mut [u8], into_patch: bool| {
                for row in 0..h {
                    let py = y + row;
                    if py < 0 || py >= ph {
                        continue;
                    }
                    let (x0, x1) = (x.max(0), (x + w).min(pw));
                    if x0 >= x1 {
                        continue;
                    }
                    let n = ((x1 - x0) * 4) as usize;
                    let a = ((row * w + (x0 - x)) * 4) as usize;
                    let b = ((py * pw + x0) * 4) as usize;
                    if into_patch {
                        area[a..a + n].copy_from_slice(&pic[b..b + n]);
                    } else {
                        pic[b..b + n].copy_from_slice(&area[a..a + n]);
                    }
                }
            };
            copy(area, &mut p.pixels, true);
            if DrawIconEx(patch.dc, 0, 0, HICON(ci.hCursor.0), w, h, 0, None, DI_NORMAL).is_ok() {
                let _ = GdiFlush();
                copy(patch.pixels(), &mut p.pixels, false);
            }
        }
    }
}
