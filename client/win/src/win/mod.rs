//! Windows as the agent's desktop: GDI's grabs (multi-monitor mixed-DPI aware, pre-encode privacy redaction,
//! native-pixel `/closeup`, and strict single-window exclusive capture via `wgc`), SendInput's hands (supporting
//! negative-coordinate secondary monitors via `MOUSEEVENTF_VIRTUALDESK`), UI Automation controls (fast hybrid walk,
//! Win11 in-memory Z-Order occlusion, real `elements()` with password stripping, real `ScrollPattern` telemetry,
//! and focus-free background UIA Pattern execution), WASAPI mic/loopback with headphone low-latency bridge,
//! and 0-VRAM interruptible TTS + soft PCM earcons.

mod access;
mod apps;
mod board;
pub mod controls;
pub mod guide_overlay;
mod hotkey;
pub mod input;
mod island;
mod mic;
mod paint;
mod panel;
pub mod playing;
mod quick;
pub mod screen;
pub mod takeover;
pub mod tts;
pub mod ui;
pub mod wgc;
mod ask;

use crate::action::Action;
use crate::agent::Agent;
use crate::desktop::{Desktop, ScrollInfo, SingleWindowScope};
use crate::duplex::{AcousticCondition, AlignProfile};
use crate::frame::{Frame, Region};
use crate::geometry::CloseupCrop;
use crate::keys;
use crate::motion::{MotionGuard, MouseGuard};
use crate::picture::{encode, Format};
use crate::privacy::PrivacyPolicy;
use crate::rest::Redraws;
use crate::settings::Settings;
use crate::wire::{bad, unable, Error, Json};
use hotkey::RegisteredHotkeys;
use input::Input;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use takeover::Takeover;
use tts::{EarconKind, TtsEngine};
use windows::core::{w, HSTRING};
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS, HWND};
use windows::Win32::System::Threading::{
    CreateMutexW, OpenProcess, WaitForSingleObject, INFINITE, PROCESS_SYNCHRONIZE,
};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::{
    GetForegroundWindow, GetWindowTextW, GetWindowThreadProcessId, SW_SHOWNORMAL,
};

/// Shared runtime controls exposed to Wave B UI / Control Center / hotkeys.
struct RuntimeHandle {
    desktop: Arc<WinDesktop>,
}

static RUNTIME: OnceLock<Mutex<Option<RuntimeHandle>>> = OnceLock::new();

fn runtime_slot() -> &'static Mutex<Option<RuntimeHandle>> {
    RUNTIME.get_or_init(|| Mutex::new(None))
}

fn active_desktop() -> Option<Arc<WinDesktop>> {
    runtime_slot().lock().ok()?.as_ref().map(|h| h.desktop.clone())
}

pub struct WinDesktop {
    screen: screen::Screen,
    covered: Mutex<Option<Frame>>, // the picture while the secure screen is up
    input: Arc<Input>,
    takeover: Arc<Takeover>,
    apps: apps::Apps,
    controls: Option<controls::Controls>,
    single_window: Mutex<Option<SingleWindowScope>>,
    last_scroll: Mutex<Option<ScrollInfo>>,
    tts: Arc<TtsEngine>,
    headphone_low_latency: AtomicBool,
}

/// Explicitly cleans up registered hotkeys, hooks, held input, tray icon, and GDI resources before exit.
pub fn cleanup_before_exit() {
    if let Some(d) = active_desktop() {
        d.stop_speaking();
    }
    ui::cleanup_before_exit();
}

/// Started by SkyVox launcher: gone with it, however it ends (`SKYVOX_PARENT`, with legacy `KALINO_PARENT` fallback).
pub fn follow_parent() {
    let pid_var = std::env::var("SKYVOX_PARENT")
        .ok()
        .filter(|v| !v.trim().is_empty())
        .or_else(|| std::env::var("KALINO_PARENT").ok());
    let Some(pid) = pid_var.and_then(|v| v.trim().parse::<u32>().ok()).filter(|&p| p > 0) else {
        return;
    };
    let Ok(parent) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE, false, pid) }) else {
        cleanup_before_exit();
        std::process::exit(0); // gone already
    };
    let raw = parent.0 as isize;
    std::thread::spawn(move || {
        unsafe { WaitForSingleObject(windows::Win32::Foundation::HANDLE(raw as *mut _), INFINITE) };
        cleanup_before_exit();
        std::process::exit(0);
    });
}

/// Before anything else: positions and sizes in pixels, each screen at its own scale.
pub fn init() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

/// Whether this is the only agent running for the user.
pub fn first_instance() -> bool {
    unsafe {
        let h = CreateMutexW(None, true, w!("Local\\SkyVoxAgent"));
        let first = h.is_ok() && GetLastError() != ERROR_ALREADY_EXISTS;
        std::mem::forget(h); // held until the process ends
        first
    }
}

impl WinDesktop {
    /// Construct a standalone `WinDesktop` instance (useful for integration tests without starting `ui::init`).
    pub fn new_headless(with_controls: bool) -> Arc<WinDesktop> {
        let motion = Arc::new(Mutex::new(MotionGuard::new(MouseGuard::default())));
        let takeover = Arc::new(Takeover::new());
        let hotkeys = Arc::new(RegisteredHotkeys::default());
        let input = Arc::new(Input::new(motion, takeover.clone(), hotkeys));
        Arc::new(WinDesktop {
            screen: screen::Screen::new(),
            covered: Mutex::new(None),
            input,
            takeover,
            apps: apps::Apps::new(),
            controls: if with_controls { controls::Controls::new() } else { None },
            single_window: Mutex::new(None),
            last_scroll: Mutex::new(None),
            tts: Arc::new(TtsEngine::headless_for_test()),
            headphone_low_latency: AtomicBool::new(false),
        })
    }

    /// The window with the keyboard's focus, as GET /near and GET /observe?elements=1 read it whole:
    /// the one in the foreground, or where that is one of this agent's own (its panel), the frontmost
    /// app window that is not; and its app's open menus and popups (`apps::popups`); as their handles,
    /// the window first.
    fn focused(&self) -> Option<Vec<isize>> {
        let me = std::process::id();
        let front = unsafe { GetForegroundWindow() };
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(front, Some(&mut pid)) };
        let window = if !front.is_invalid() && pid != me {
            front
        } else {
            self.apps.windows().into_iter().find(|w| w.pid != me)?.hwnd
        };
        Some(
            std::iter::once(window)
                .chain(apps::popups(window))
                .map(|h| h.0 as isize)
                .collect(),
        )
    }

    fn current_password_rects(&self, target_hwnd: Option<HWND>) -> Vec<crate::privacy::RectPx> {
        let policy = self.screen.privacy_policy();
        if !policy.should_redact_passwords() {
            return Vec::new();
        }
        self.controls
            .as_ref()
            .map(|c| c.password_rects(target_hwnd))
            .unwrap_or_default()
    }

    // ---- Wave B runtime control APIs ----

    /// Update the live pre-encode privacy blackout & password redaction policy.
    pub fn set_privacy_policy(&self, policy: PrivacyPolicy) {
        self.screen.set_privacy_policy(policy);
    }

    /// Read the active pre-encode privacy policy.
    pub fn privacy_policy(&self) -> PrivacyPolicy {
        self.screen.privacy_policy()
    }

    /// Lock capture to one exact authorized [`SingleWindowScope`] ("One Window Only").
    pub fn set_single_window_scope(&self, scope: SingleWindowScope) {
        *self.single_window.lock().unwrap() = Some(scope);
    }

    /// Convenience helper to lock single-window capture to a live `HWND` at the current takeover generation.
    pub fn lock_single_window_hwnd(&self, hwnd: isize) -> Result<SingleWindowScope, Error> {
        let scope = wgc::scope_for_hwnd(HWND(hwnd as *mut core::ffi::c_void), self.takeover.generation())?;
        self.set_single_window_scope(scope);
        Ok(scope)
    }

    /// Release single-window exclusive scope and return to normal multi-monitor capture.
    pub fn clear_single_window_scope(&self) {
        *self.single_window.lock().unwrap() = None;
    }

    /// Inspect the active single-window scope, if any.
    pub fn single_window_scope(&self) -> Option<SingleWindowScope> {
        *self.single_window.lock().unwrap()
    }

    /// Speak a concise brief phrase asynchronously (0 VRAM SAPI5), returning its `utterance_id`.
    pub fn speak_brief(&self, text: &str) -> Result<u64, Error> {
        self.tts.speak_brief(text)
    }

    /// Millisecond-level interruption of any active speech playback.
    pub fn stop_speaking(&self) -> bool {
        self.tts.interrupt(None)
    }

    /// Targeted interruption of one specific `utterance_id` (safe against interrupting newer speech).
    pub fn stop_speaking_utterance(&self, utterance_id: u64) -> bool {
        self.tts.interrupt(Some(utterance_id))
    }

    /// Enable or disable spoken TTS output.
    pub fn set_tts_enabled(&self, enabled: bool) {
        self.tts.set_tts_enabled(enabled);
    }

    /// Play one of the 4 pure-Rust synthesized soft PCM earcons (30-60ms, 0 VRAM).
    pub fn play_earcon(&self, kind: EarconKind) {
        self.tts.play_earcon(kind);
    }

    /// Enable or disable soft earcon feedback chimes.
    pub fn set_earcons_enabled(&self, enabled: bool) {
        self.tts.set_earcons_enabled(enabled);
    }

    /// Enable or disable low-latency headphone duplex alignment mode (20ms vs conservative 120ms).
    pub fn set_headphone_low_latency(&self, enabled: bool) {
        self.headphone_low_latency.store(enabled, Ordering::Release);
    }

    /// Probe live acoustic condition from Windows audio render endpoint form factor.
    pub fn detect_acoustic_condition(&self) -> AcousticCondition {
        if playing::is_headphone_endpoint() {
            AcousticCondition::HeadphonesIsolated
        } else {
            AcousticCondition::SpeakerLeakage
        }
    }

    /// Resolve effective duplex alignment profile: only uses `HeadphonesLowLatency` (20ms)
    /// when both explicitly opted-in AND a headphone/headset render endpoint is confirmed active.
    pub fn audio_align_profile(&self) -> AlignProfile {
        if self.headphone_low_latency.load(Ordering::Acquire) && playing::is_headphone_endpoint() {
            AlignProfile::HeadphonesLowLatency
        } else {
            AlignProfile::SpeakerConservative
        }
    }

    /// Real per-subsystem platform diagnostics snapshot for `/health` and Wave B Control Center.
    pub fn diagnostics_snapshot(&self) -> Value {
        let policy = self.screen.privacy_policy();
        let secure_up = access::secure();
        let vd = screen::virtual_desktop();
        let monitors_count = vd.monitors().len();
        let (vx, vy, vw, vh) = match vd.physical_bounds() {
            Some(b) => (b.origin_x, b.origin_y, b.width as i32, b.height as i32),
            None => screen::virtual_bounds_px(),
        };
        let mic_ok = mic::there();
        let uia_ok = self.controls.is_some();
        let single_window_active = self.single_window.lock().unwrap().is_some();
        let hotkeys_active =
            ui::keys_watched() || hotkey::bindings().pack().iter().any(|&w| w != 0);
        let headphones = playing::is_headphone_endpoint();
        let align_profile = self.audio_align_profile();

        json!({
            "screen_capture": !secure_up,
            "no_shots": policy.no_shots,
            "tts_enabled": self.tts.tts_enabled(),
            "interaction_mode": ui::interaction_mode(),
            "uia_controls": uia_ok,
            "microphone": mic_ok,
            "global_hotkeys": hotkeys_active,
            "privacy_blackout": policy.blackout_enabled,
            "monitors_count": monitors_count,
            "virtual_desktop_bounds": {"x": vx, "y": vy, "w": vw, "h": vh},
            "single_window_active": single_window_active,
            "closeup_supported": true,
            "native_uia_patterns": uia_ok,
            "tts_ready": self.tts.is_ready(),
            "headphones_detected": headphones,
            "audio_align_delay_ms": align_profile.mic_delay_ms(),
        })
    }
}

// ---- Module-level convenience wrappers for Wave B UI threads ----

pub fn set_privacy_policy(policy: PrivacyPolicy) {
    if let Some(d) = active_desktop() {
        d.set_privacy_policy(policy);
    }
}

pub fn set_earcons_enabled(enabled: bool) {
    if let Some(d) = active_desktop() {
        d.set_earcons_enabled(enabled);
    }
}

pub fn set_tts_enabled(enabled: bool) {
    if let Some(d) = active_desktop() {
        d.set_tts_enabled(enabled);
    }
}

pub fn apply_settings_to_runtime(settings: &Settings) {
    set_privacy_policy(settings.privacy_policy());
    set_earcons_enabled(settings.earcons_enabled);
    set_tts_enabled(settings.tts_enabled);
}

pub fn set_single_window_scope(scope: SingleWindowScope) {
    if let Some(d) = active_desktop() {
        d.set_single_window_scope(scope);
    }
}

pub fn single_window_scope() -> Option<SingleWindowScope> {
    active_desktop().and_then(|d| d.single_window_scope())
}

pub fn lock_single_window_hwnd(hwnd: isize) -> Result<SingleWindowScope, Error> {
    match active_desktop() {
        Some(d) => d.lock_single_window_hwnd(hwnd),
        None => unable("Windows desktop runtime is not initialized"),
    }
}

fn read_window_title(hwnd: HWND) -> String {
    let mut buf = [0u16; 160];
    let n = unsafe { GetWindowTextW(hwnd, &mut buf) };
    if n <= 0 {
        return String::new();
    }
    String::from_utf16_lossy(&buf[..n as usize]).trim().to_string()
}

/// Locks single-window capture to the foreground (or most recent non-SkyVox) window.
pub fn lock_foreground_window() -> Result<(SingleWindowScope, String), Error> {
    let Some(d) = active_desktop() else {
        return unable("Windows desktop runtime is not initialized");
    };
    let Some(target) = d.focused().and_then(|list| list.into_iter().next()) else {
        return unable("no target application window found");
    };
    let scope = d.lock_single_window_hwnd(target)?;
    let title = read_window_title(HWND(target as *mut core::ffi::c_void));
    Ok((scope, title))
}

/// Formats the current foreground window handle as hex string (`0x...`) for GuideOverlay matching.
pub fn foreground_window_id() -> String {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_invalid() {
        String::new()
    } else {
        format!("0x{:08x}", fg.0 as usize)
    }
}

pub fn clear_single_window_scope() {
    if let Some(d) = active_desktop() {
        d.clear_single_window_scope();
    }
}

pub fn speak_brief(text: &str) -> Result<u64, Error> {
    match active_desktop() {
        Some(d) => d.speak_brief(text),
        None => unable("Windows desktop runtime is not initialized"),
    }
}

pub fn stop_speaking() -> bool {
    active_desktop().map_or(false, |d| d.stop_speaking())
}

pub fn play_earcon(kind: EarconKind) {
    if let Some(d) = active_desktop() {
        d.play_earcon(kind);
    }
}

pub fn diagnostics_snapshot() -> Value {
    match active_desktop() {
        Some(d) => d.diagnostics_snapshot(),
        None => json!({
            "screen_capture": false,
            "uia_controls": false,
            "microphone": mic::there(),
            "global_hotkeys": ui::keys_watched(),
            "privacy_blackout": true,
            "monitors_count": screen::enumerate_monitors().len(),
            "virtual_desktop_bounds": {
                "x": screen::virtual_bounds_px().0,
                "y": screen::virtual_bounds_px().1,
                "w": screen::virtual_bounds_px().2,
                "h": screen::virtual_bounds_px().3
            },
            "single_window_active": false,
            "closeup_supported": true,
            "native_uia_patterns": false,
            "tts_ready": false,
        }),
    }
}

pub fn desktop() -> Arc<dyn Desktop> {
    let settings = Settings::load(&crate::place::home().join("settings.json"));
    let initial_privacy = settings.privacy_policy();
    let initial_earcons = settings.earcons_enabled;
    let initial_tts = settings.tts_enabled;
    let motion = Arc::new(Mutex::new(MotionGuard::new(settings.mouse_guard)));
    let takeover = Arc::new(Takeover::new());
    let hotkeys = Arc::new(RegisteredHotkeys::default());
    let input = Arc::new(Input::new(motion.clone(), takeover.clone(), hotkeys.clone()));
    ui::init(settings, input.clone(), motion, takeover.clone(), hotkeys);
    let win_desktop = Arc::new(WinDesktop {
        screen: screen::Screen::new(),
        covered: Mutex::new(None),
        input,
        takeover,
        apps: apps::Apps::new(),
        controls: controls::Controls::new(),
        single_window: Mutex::new(None),
        last_scroll: Mutex::new(None),
        tts: Arc::new(TtsEngine::new()),
        headphone_low_latency: AtomicBool::new(false),
    });
    win_desktop.set_privacy_policy(initial_privacy);
    win_desktop.set_earcons_enabled(initial_earcons);
    win_desktop.set_tts_enabled(initial_tts);
    *runtime_slot().lock().unwrap() = Some(RuntimeHandle {
        desktop: win_desktop.clone(),
    });
    win_desktop
}

/// The agent's own thread, watching the user's keys too with `keys`: never returns.
pub fn run(agent: Arc<Agent>, keys: bool) -> ! {
    ui::run(agent, keys)
}

impl Desktop for WinDesktop {
    fn generation(&self) -> u64 {
        self.takeover.generation()
    }

    fn observed(&self, generation: u64) {
        self.takeover.observed(generation);
    }

    fn check_input(&self, generation: u64) -> Result<(), Error> {
        self.takeover.check_input(generation)
    }

    fn reads_controls(&self) -> bool {
        self.controls.is_some()
    }

    /// A reach that covers the screen reads the window with the keyboard's focus whole (controls::covers), from any
    /// point, NO_POINT too.
    fn near(&self, x: i32, y: i32, reach: i32, budget: Option<Duration>) -> Option<Value> {
        panel::stand_aside();
        let _island_aside = island::stand_aside();
        let (w, h) = screen::logical();
        let whole = if crate::controls::covers(x as f64, y as f64, reach as f64, w, h) {
            match self.focused() {
                Some(window) => Some(window),
                None => return Some(crate::controls::near_json(&[], 0.0, false)),
            }
        } else {
            None
        };
        self.controls.as_ref().map(|c| c.near(x, y, reach, budget, whole))
    }

    fn element_at(&self, x: i32, y: i32) -> Option<Value> {
        panel::stand_aside();
        let _island_aside = island::stand_aside();
        self.controls.as_ref().map(|c| c.at(x, y))
    }

    fn redraws(&self) -> Option<Arc<Redraws>> {
        None
    }

    fn quiet(&self) -> Option<Region> {
        screen::taskbar()
    }

    fn no_shots(&self) -> bool {
        !self.screen.privacy_policy().allows_storage()
    }

    /// Capture the desktop (or strictly the single authorized window when `SingleWindowScope` is active).
    /// Applies pre-encode pixel privacy redaction before returning the frame.
    fn grab(&self) -> Result<Frame, Error> {
        if let Some(scope) = self.single_window_scope() {
            // Strict fail-closed invariant: NEVER fall back to fullscreen when single-window scope is set.
            let target = HWND(scope.hwnd as usize as *mut core::ffi::c_void);
            let pw_rects = self.current_password_rects(Some(target));
            let policy = self.screen.privacy_policy();
            let captured = wgc::capture_scoped_window(&scope, self.takeover.generation(), &policy, &pw_rects)?;
            return Ok(captured.frame);
        }

        let pw_rects = self.current_password_rects(None);
        let grabbed = self.screen.grab_with_redaction(&pw_rects);
        let mut covered = self.covered.lock().unwrap();
        if grabbed.is_err() && access::secure() {
            let shown = match covered.take() {
                Some(c) => c,
                None => match self.screen.last() {
                    Ok(last) => paint::covered(last, access::SECURE),
                    Err(_) => return grabbed,
                },
            };
            return Ok(covered.insert(shown).clone());
        }
        *covered = None;
        grabbed
    }

    fn perform(&self, a: &Action) -> Result<(), Error> {
        let gen = self.takeover.generation();
        self.takeover.check_input(gen)?;
        panel::stand_aside();
        let _island_aside = island::stand_aside();
        let at = a.point();
        let here = || at.unwrap_or_else(Input::pointer);
        let hold = keys::combo(&a.string("hold").unwrap_or_default()).0;
        let text = |k: &str| a.string(k).unwrap_or_default();
        let r = match a.kind.as_str() {
            "click" => self.input.click(gen, here(), &text("button"), a.int("count").unwrap_or(1), &hold),
            "mouse_down" | "mouse_up" => self.input.press(gen, here(), a.kind == "mouse_down"),
            "move" => self.input.move_to(gen, here(), 0.15),
            "drag" => self.input.drag(gen, here(), 0.5),
            "keys" => self.input.combo(gen, &text("combo")),
            "key_down" | "key_up" => self.input.key(gen, &text("key"), a.kind == "key_down"),
            "type" => self.input.type_text(gen, &text("text")),
            "scroll" => {
                let horizontal = text("axis") == "h";
                let before = self
                    .controls
                    .as_ref()
                    .and_then(|c| c.scroll_state_at(at, horizontal));
                let res = self.input.scroll(gen, at, a.int("amount").unwrap_or(0), horizontal, &hold);
                if res.is_ok() {
                    std::thread::sleep(Duration::from_millis(20));
                    let after = self
                        .controls
                        .as_ref()
                        .and_then(|c| c.scroll_state_at(at, horizontal));
                    *self.last_scroll.lock().unwrap() =
                        controls::ScrollSample::into_scroll_info(before, after);
                } else {
                    *self.last_scroll.lock().unwrap() = None;
                }
                res
            }
            "activate_app" => self.apps.activate(&text("app")),
            "open_with" => self.apps.open(&a.target, &text("app")),
            "press" | "select" | "set_value" => {
                let Some(ctrl) = &self.controls else {
                    return unable("UI Automation is unavailable on this desktop");
                };
                let value = (a.kind == "set_value").then(|| text("value"));
                ctrl.perform_pattern(&a.kind, &a.target, value.as_deref(), at)
            }
            other => bad(format!("this desktop does not run {other}")),
        };
        if r.is_err() {
            self.input.release_all();
        }
        r
    }

    fn scroll_info(&self, _action: &Action) -> Option<ScrollInfo> {
        self.last_scroll.lock().unwrap().take()
    }

    fn supports_closeup(&self) -> bool {
        true
    }

    fn closeup(&self, x: f64, y: f64, w: f64, h: f64) -> Result<Option<CloseupCrop>, Error> {
        if let Some(scope) = self.single_window_scope() {
            let target = HWND(scope.hwnd as usize as *mut core::ffi::c_void);
            let pw_rects = self.current_password_rects(Some(target));
            let policy = self.screen.privacy_policy();
            let captured = wgc::capture_scoped_window(&scope, self.takeover.generation(), &policy, &pw_rects)?;
            return captured.closeup_logical(x, y, w, h).map(Some);
        }
        let pw_rects = self.current_password_rects(None);
        self.screen.closeup(x, y, w, h, &pw_rects).map(Some)
    }

    fn composed(&self, frame: &Frame, width: usize) -> Result<Frame, Error> {
        self.screen.composed(frame, width)
    }

    fn encode(&self, picture: &Frame, format: Format) -> Result<Vec<u8>, Error> {
        encode(picture, format).map_err(Error::Unable)
    }

    fn windows(&self) -> Vec<Value> {
        self.apps.list()
    }

    fn background_window(&self, name: &str) -> Option<Value> {
        if access::secure() || name.trim().is_empty() { return None; }
        let policy = self.screen.privacy_policy();
        let scope = self.single_window_scope();
        let mut matches = self.apps.windows().into_iter().filter(|w| {
            w.pid != std::process::id() && (w.app.eq_ignore_ascii_case(name)
                || w.app.trim_end_matches(".exe").eq_ignore_ascii_case(name)
                || w.title.eq_ignore_ascii_case(name))
        });
        let w = matches.next()?;
        if matches.next().is_some() || policy.matched_exclusion(&w.app, &w.title).is_some() {
            return None;
        }
        if let Some(scope) = scope {
            if wgc::validate_scope(&scope, self.takeover.generation()).ok()? != w.hwnd { return None; }
        }
        Some(json!({"pid":w.pid, "window_id":w.hwnd.0 as usize, "created":wgc::process_creation_time(w.pid)?}))
    }

    fn focus(&self) -> (String, String) {
        if let Some(c) = &self.controls {
            c.meet();
        }
        self.apps.focus()
    }

    fn elements(&self) -> Vec<Value> {
        panel::stand_aside();
        let _island_aside = island::stand_aside();
        let Some(c) = &self.controls else {
            return Vec::new();
        };
        let Some(whole) = self.focused() else {
            return Vec::new();
        };
        c.focused_elements(whole)
    }

    fn screen(&self) -> (f64, f64, f64) {
        let (w, h) = screen::logical();
        (w, h, screen::scale())
    }

    fn health(&self) -> Json {
        let keys = ui::keys_watched();
        let mic_ok = mic::there();
        let has_controls = self.controls.is_some();
        let secure_up = access::secure();
        let screen_ok = !secure_up;

        let mut missing = Vec::new();
        // Retention policy is independent of OS capture permissions.
        if secure_up {
            missing.push("screen");
        }
        if !mic_ok {
            missing.push("microphone");
        }
        if !has_controls {
            missing.push("uia_controls");
        }

        let diagnostics = self.diagnostics_snapshot();
        match json!({
            "platform": "Windows",
            "apps": true,
            "permissions": {
                "screen": screen_ok,
                "input": !secure_up,
                "microphone": mic_ok,
            },
            "missing": missing,
            "keys_watched": keys,
            "elements": has_controls,
            "input": "sendinput",
            "diagnostics": diagnostics,
        }) {
            Value::Object(m) => m,
            _ => Json::new(),
        }
    }

    fn speech_started(&self) {
        self.stop_speaking();
    }

    fn show(&self, what: &Json) {
        if let Some(brief) = what.get("speech") {
            if let Some(text) = brief.as_str() {
                if self.tts.tts_enabled() && self.speak_brief(text).is_err() {
                    ui::caption(if crate::lang::code() == "zh" { "语音播报不可用，请检查 Windows 语音包" } else { "Windows speech unavailable" });
                }
            } else if brief.is_null() {
                self.stop_speaking();
            }
            if what.len() == 1 { return; }
        }
        ui::show(what);
    }

    fn open(&self, url: &str) -> bool {
        let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL) };
        r.0 as isize > 32
    }

    fn has_microphone(&self) -> bool {
        mic::there()
    }

    fn microphone(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
        mic::stream(take)
    }

    fn has_playing(&self) -> bool {
        true
    }

    fn playing(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
        playing::stream(take)
    }

    fn has_timed_audio(&self) -> bool {
        true
    }

    fn microphone_timed(&self, take: &mut dyn FnMut(Option<f64>, &[u8]) -> bool) -> Result<(), Error> {
        mic::stream_timed(take)
    }

    fn playing_timed(&self, take: &mut dyn FnMut(Option<f64>, &[u8]) -> bool) -> Result<(), Error> {
        playing::stream_timed(take)
    }
}
