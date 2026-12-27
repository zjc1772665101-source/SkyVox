//! Integration & unit tests for Wave A Windows platform runtime modules:
//! - `controls.rs`: UIA init (`SetAutoSetFocus(false)`), isolated `meet()` slot, password stripping,
//!   Z-Order occlusion integration, scroll-boundary telemetry, and focus-free Pattern guards.
//! - `screen.rs` & `input.rs`: multi-monitor mixed-DPI virtual desktop, negative secondary-monitor
//!   `MOUSEEVENTF_VIRTUALDESK` coordinate mapping, pre-encode privacy blackout, and native `/closeup`.
//! - `wgc.rs`: strict Single-Window Scope ("One Window Only") fail-closed invariants (never falls back to fullscreen).
//! - `tts.rs`: 4 pure-Rust soft PCM earcons (30-60ms) and 0-VRAM interruptible brief speech state machine.
//! - `win/mod.rs` & `playing.rs`: real `health()` diagnostics breakdown and headphone low-latency bridge.

#![cfg(windows)]

use kalino_agent::desktop::{Desktop, SingleWindowScope};
use kalino_agent::duplex::AlignProfile;
use kalino_agent::frame::Frame;
use kalino_agent::occlusion::{OcclusionStatus, UncertainReason};
use kalino_agent::privacy::{PrivacyPolicy, RectPx as PrivacyRectPx, BLACKOUT_BGRA, BORDER_BGRA};
use kalino_agent::win::controls::{
    collect_z_order_snapshot, guard_password_write, is_large_container_type, parse_coord_target,
    sanitize_element_value, Controls, PatternAction, ScrollSample,
};
use kalino_agent::win::input::virtual_desk_abs;
use kalino_agent::win::playing::is_headphone_form_factor;
use kalino_agent::win::screen::{apply_privacy_redaction, enumerate_monitors, virtual_desktop};
use kalino_agent::win::tts::{normalize_brief_text, synthesize_earcon_pcm, EarconKind, TtsEngine};
use kalino_agent::win::wgc::{capture_scoped_window, process_creation_time, validate_scope};
use kalino_agent::win::WinDesktop;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::Accessibility::{
    UIA_ButtonControlTypeId, UIA_DataGridControlTypeId, UIA_DocumentControlTypeId,
    UIA_ListControlTypeId, UIA_TableControlTypeId, UIA_TreeControlTypeId,
};

#[test]
fn uia_controls_starts_with_isolated_meet_slot_and_password_guards() {
    let ctrl = Controls::new().expect("Windows UI Automation should initialize");
    assert!(
        ctrl.has_isolated_meet_slot(),
        "meet() warmup must use an isolated slot separate from high-priority queries"
    );

    // Password values are stripped at source.
    assert_eq!(sanitize_element_value("s3cr3t-pass", true), "");
    assert_eq!(sanitize_element_value("normal text", false), "normal text");
    let long = "a".repeat(300);
    assert_eq!(sanitize_element_value(&long, false).chars().count(), 200);

    // Password fields refuse set_value at source while non-password / press are allowed past the guard.
    assert!(guard_password_write(&PatternAction::SetValue("abc".into()), true).is_err());
    assert!(guard_password_write(&PatternAction::SetValue("abc".into()), false).is_ok());
    assert!(guard_password_write(&PatternAction::Press, true).is_ok());

    // Unknown ref without coordinates fails honestly without stealing focus.
    let err = ctrl.perform_pattern("press", "e99999", None, None);
    assert!(err.is_err());

    // Large container detection covers Document/Table/DataGrid/List/Tree only.
    assert!(is_large_container_type(UIA_DocumentControlTypeId));
    assert!(is_large_container_type(UIA_TableControlTypeId));
    assert!(is_large_container_type(UIA_DataGridControlTypeId));
    assert!(is_large_container_type(UIA_ListControlTypeId));
    assert!(is_large_container_type(UIA_TreeControlTypeId));
    assert!(!is_large_container_type(UIA_ButtonControlTypeId));

    // Coordinate target parsing.
    assert_eq!(parse_coord_target("120, 340.5"), Some((120.0, 340.5)));
    assert_eq!(parse_coord_target("e12"), None);
}

#[test]
fn uia_scroll_sample_normalizes_top_middle_bottom_and_unscrollable() {
    let top = ScrollSample::from_uia(true, 0.0);
    let mid = ScrollSample::from_uia(true, 45.0);
    let bot = ScrollSample::from_uia(true, 100.0);
    let none = ScrollSample::from_uia(false, -1.0);

    let info_mid = ScrollSample::into_scroll_info(Some(top), Some(mid)).unwrap();
    assert!(info_mid.scrollable);
    assert!((info_mid.before - 0.0).abs() < 1e-9);
    assert!((info_mid.after - 0.45).abs() < 1e-9);
    assert!(!info_mid.at_top);
    assert!(!info_mid.at_bottom);

    let info_bot = ScrollSample::into_scroll_info(Some(mid), Some(bot)).unwrap();
    assert!(info_bot.scrollable);
    assert!(!info_bot.at_top);
    assert!(info_bot.at_bottom);

    let info_none = ScrollSample::into_scroll_info(Some(none), Some(none)).unwrap();
    assert!(!info_none.scrollable);
    assert!(info_none.at_top);
    assert!(info_none.at_bottom);

    assert_eq!(ScrollSample::into_scroll_info(None, None), None);
}

#[test]
fn z_order_snapshot_returns_uncertain_on_invalid_target_never_empty_clear() {
    let status = collect_z_order_snapshot(HWND(std::ptr::null_mut()), &[]);
    assert_eq!(
        status,
        OcclusionStatus::Uncertain(UncertainReason::InvalidTargetHwnd)
    );
}

#[test]
fn multimonitor_virtual_desktop_and_negative_virtualdesk_input_mapping() {
    let monitors = enumerate_monitors();
    assert!(!monitors.is_empty(), "at least one monitor must be enumerated");
    let vd = virtual_desktop();
    let bounds = vd.physical_bounds().expect("virtual desktop bounds");
    assert!(bounds.width > 0 && bounds.height > 0);
    assert!(vd.primary().is_some());

    // Negative secondary monitor on the left (-1920..0) and top (-1080..0), total 3840x2160.
    let (dx_left_edge, dy_top_edge) = virtual_desk_abs(-1920, -1080, -1920, -1080, 3840, 2160);
    assert!(dx_left_edge <= 32, "left edge should map near 0, got {dx_left_edge}");
    assert!(dy_top_edge <= 32, "top edge should map near 0, got {dy_top_edge}");

    let (dx_mid, dy_mid) = virtual_desk_abs(0, 0, -1920, -1080, 3840, 2160);
    assert!(
        (dx_mid - 32768).abs() <= 32 && (dy_mid - 32768).abs() <= 32,
        "origin (0,0) in symmetric negative desktop should map near center 32768, got ({dx_mid}, {dy_mid})"
    );

    let (dx_far, dy_far) = virtual_desk_abs(1919, 1079, -1920, -1080, 3840, 2160);
    assert!(dx_far >= 65500 && dy_far >= 65500, "far corner should map near 65535");
}

#[test]
fn pre_encode_privacy_redaction_translates_negative_origin_and_respects_policy_toggles() {
    let bg = [180u8, 190, 200, 255];
    let make_frame = || {
        let mut px = Vec::with_capacity(40 * 40 * 4);
        for _ in 0..(40 * 40) {
            px.extend_from_slice(&bg);
        }
        Frame::new(40, 40, px).unwrap()
    };
    let pixel_at = |f: &Frame, x: usize, y: usize| {
        let i = (y * f.width + x) * 4;
        [f.pixels[i], f.pixels[i + 1], f.pixels[i + 2], f.pixels[i + 3]]
    };

    // Frame starts at physical virtual-desktop origin (-1000, -500).
    let win_rect = PrivacyRectPx::new(-990, -490, 10, 10); // local [10..20, 10..20]
    let pw_rect = PrivacyRectPx::new(-975, -480, 8, 6);    // local [25..33, 20..26]

    // 1. Default policy redacts both sensitive window and password box.
    let mut f1 = make_frame();
    let count = apply_privacy_redaction(
        &mut f1,
        (-1000, -500),
        &PrivacyPolicy::default(),
        &[win_rect],
        &[pw_rect],
    );
    assert_eq!(count, 2);
    assert_eq!(pixel_at(&f1, 10, 10), BORDER_BGRA);
    assert_eq!(pixel_at(&f1, 15, 15), BLACKOUT_BGRA);
    assert_eq!(pixel_at(&f1, 25, 20), BORDER_BGRA);
    assert_eq!(pixel_at(&f1, 28, 22), BLACKOUT_BGRA);
    assert_eq!(pixel_at(&f1, 2, 2), bg);

    // 2. redact_passwords = false skips password box while still blacking out sensitive window.
    let mut f2 = make_frame();
    let mut no_pw = PrivacyPolicy::default();
    no_pw.redact_passwords = false;
    let count2 = apply_privacy_redaction(&mut f2, (-1000, -500), &no_pw, &[win_rect], &[pw_rect]);
    assert_eq!(count2, 1);
    assert_eq!(pixel_at(&f2, 15, 15), BLACKOUT_BGRA);
    assert_eq!(pixel_at(&f2, 28, 22), bg);

    // 3. blackout_enabled = false leaves frame untouched.
    let mut f3 = make_frame();
    let mut off = PrivacyPolicy::default();
    off.blackout_enabled = false;
    let count3 = apply_privacy_redaction(&mut f3, (-1000, -500), &off, &[win_rect], &[pw_rect]);
    assert_eq!(count3, 0);
    assert_eq!(pixel_at(&f3, 15, 15), bg);
}

#[test]
fn single_window_scope_fails_closed_and_never_falls_back_to_fullscreen() {
    let my_pid = std::process::id();
    let created = process_creation_time(my_pid).expect("GetProcessTimes should read current PID");
    assert!(created > 0);

    // Bogus / destroyed HWND must fail validation and scoped capture immediately.
    let dead_scope = SingleWindowScope::new(0x00FF_EECC, my_pid, created, 1);
    assert!(validate_scope(&dead_scope, 1).is_err());
    assert!(capture_scoped_window(&dead_scope, 1, &PrivacyPolicy::default(), &[]).is_err());

    // Empty HWND must also fail closed.
    let empty_scope = SingleWindowScope::new(0, my_pid, created, 1);
    assert!(validate_scope(&empty_scope, 1).is_err());

    // Binding an invalid scope on WinDesktop MUST fail grab() and closeup() — NEVER fall back to fullscreen!
    let desktop = WinDesktop::new_headless(false);
    desktop.set_single_window_scope(dead_scope);
    assert!(desktop.single_window_scope().is_some());
    assert!(
        desktop.grab().is_err(),
        "grab() must fail closed when single-window scope is invalid"
    );
    assert!(
        desktop.closeup(0.0, 0.0, 40.0, 40.0).is_err(),
        "closeup() must fail closed when single-window scope is invalid"
    );

    // Clearing scope restores normal desktop capture & native-pixel closeup.
    desktop.clear_single_window_scope();
    assert!(desktop.single_window_scope().is_none());
    assert!(desktop.supports_closeup());
    let crop = desktop
        .closeup(0.0, 0.0, 64.0, 64.0)
        .expect("closeup should succeed once scope is cleared")
        .expect("closeup should return Some");
    assert_eq!(crop.crop_scale_x, 1.0);
    assert_eq!(crop.crop_scale_y, 1.0);
    assert!(crop.frame.width > 0 && crop.frame.height > 0);

    // Capture remains available, but observations must be marked transient.
    let mut no_shots = PrivacyPolicy::default();
    no_shots.no_shots = true;
    desktop.set_privacy_policy(no_shots);
    assert!(desktop.no_shots());
    assert!(desktop.grab().is_ok());
    assert!(desktop.closeup(0.0, 0.0, 32.0, 32.0).is_ok());
}

#[test]
fn earcons_synthesize_soft_bounded_pcm_and_tts_interrupts_by_utterance_id() {
    let kinds = [
        EarconKind::ListenStart,
        EarconKind::LocalDone,
        EarconKind::WaitOrConfirm,
        EarconKind::Cancelled,
    ];
    let mut buffers = Vec::new();
    for kind in kinds {
        assert!(
            (30..=60).contains(&kind.duration_ms()),
            "earcon duration must stay within 30..=60ms"
        );
        let pcm = synthesize_earcon_pcm(kind, 48_000);
        let expected = (48_000 * kind.duration_ms() / 1000) as usize;
        assert_eq!(pcm.len(), expected);
        assert_eq!(pcm[0], 0, "Hann envelope must start at 0 to avoid clicks");
        assert_eq!(*pcm.last().unwrap(), 0, "Hann envelope must end at 0 to avoid clicks");
        let peak = pcm.iter().map(|&s| s.unsigned_abs()).max().unwrap_or(0);
        assert!(peak > 1000 && peak < 12_000, "earcon peak {peak} should be audible yet soft");
        buffers.push(pcm);
    }
    // Distinct acoustic signatures across the 4 states.
    assert_ne!(buffers[0], buffers[3]);
    assert_ne!(buffers[1], buffers[2]);

    assert_eq!(normalize_brief_text("  已完成\t操作\n"), "已完成 操作");
    assert_eq!(normalize_brief_text("   "), "");

    // Interruptible utterance state machine.
    let tts = TtsEngine::headless_for_test();
    assert!(tts.is_ready());
    let u1 = tts.speak_brief("已打开设置").unwrap();
    assert_eq!(tts.active_utterance(), Some(u1));
    let u2 = tts.speak_brief("已完成切换").unwrap();
    assert!(u2 > u1);
    assert_eq!(tts.active_utterance(), Some(u2));

    // Stale utterance ID must NOT cancel the newer utterance.
    assert!(!tts.interrupt(Some(u1)));
    assert_eq!(tts.active_utterance(), Some(u2));

    // Matching utterance ID cancels immediately.
    assert!(tts.interrupt(Some(u2)));
    assert_eq!(tts.active_utterance(), None);

    // Disabling TTS cancels active speech and refuses new speech.
    let u3 = tts.speak_brief("等待确认").unwrap();
    assert_eq!(tts.active_utterance(), Some(u3));
    tts.set_tts_enabled(false);
    assert_eq!(tts.active_utterance(), None);
    assert!(tts.speak_brief("应该被拒绝").is_err());

    let desktop = WinDesktop::new_headless(false);
    let payload = serde_json::json!({"speech": "等待确认"});
    desktop.show(payload.as_object().unwrap());
    assert!(desktop.stop_speaking());
    desktop.show(payload.as_object().unwrap());
    desktop.speech_started();
    assert!(!desktop.stop_speaking());
    desktop.set_tts_enabled(false);
    desktop.show(payload.as_object().unwrap());
    assert!(!desktop.stop_speaking());
}

#[test]
#[ignore = "uses the real Windows audio device and speaks a short test phrase"]
fn sapi_plays_and_clears_active_utterance() {
    let tts = TtsEngine::new();
    assert!(tts.is_ready());
    let start = std::time::Instant::now();
    tts.speak_brief("播报测试").unwrap();
    while tts.active_utterance().is_some() {
        assert!(start.elapsed().as_secs()<8);
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(tts.is_ready() && start.elapsed().as_millis() > 180);
    let id = tts.speak_brief("停止播报测试").unwrap();
    std::thread::sleep(std::time::Duration::from_millis(150));
    assert!(tts.interrupt(Some(id)));
    assert!(tts.active_utterance().is_none());
}

#[test]
fn win_desktop_health_diagnostics_and_headphone_alignment_bridge() {
    let desktop = WinDesktop::new_headless(true);

    // Default duplex profile is always conservative 120ms until user explicitly enables headphone mode.
    assert_eq!(desktop.audio_align_profile(), AlignProfile::SpeakerConservative);
    assert!(is_headphone_form_factor(Some(3), "Audio Output"));
    assert!(is_headphone_form_factor(Some(5), "USB Audio"));
    assert!(is_headphone_form_factor(None, "Sony WH-1000XM5 Headphones"));
    assert!(is_headphone_form_factor(None, "蓝牙耳机"));
    assert!(!is_headphone_form_factor(Some(1), "Realtek Speakers"));

    let health = desktop.health();
    // Legacy top-level keys preserved.
    assert_eq!(health.get("platform").and_then(|v| v.as_str()), Some("Windows"));
    assert_eq!(health.get("apps").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(health.get("input").and_then(|v| v.as_str()), Some("sendinput"));
    assert_eq!(health.get("elements").and_then(|v| v.as_bool()), Some(true));
    assert!(health.get("permissions").and_then(|v| v.as_object()).is_some());
    assert!(health.get("missing").and_then(|v| v.as_array()).is_some());
    assert!(health.get("keys_watched").and_then(|v| v.as_bool()).is_some());

    // Rich diagnostics object reports all required subsystem probes.
    let diag = health
        .get("diagnostics")
        .and_then(|v| v.as_object())
        .expect("health() must include diagnostics object");
    for key in [
        "screen_capture",
        "uia_controls",
        "microphone",
        "global_hotkeys",
        "privacy_blackout",
        "monitors_count",
        "virtual_desktop_bounds",
        "single_window_active",
        "closeup_supported",
        "native_uia_patterns",
        "tts_ready",
    ] {
        assert!(diag.contains_key(key), "diagnostics missing required key '{key}'");
    }
    assert_eq!(diag.get("closeup_supported").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(diag.get("privacy_blackout").and_then(|v| v.as_bool()), Some(true));
    assert_eq!(diag.get("single_window_active").and_then(|v| v.as_bool()), Some(false));
    assert!(diag.get("monitors_count").and_then(|v| v.as_u64()).unwrap_or(0) >= 1);

    // Runtime toggles reflect immediately in diagnostics_snapshot().
    let mut off = PrivacyPolicy::default();
    off.blackout_enabled = false;
    desktop.set_privacy_policy(off);
    desktop.set_single_window_scope(SingleWindowScope::new(0x1234, 42, 99, 1));
    let snap = desktop.diagnostics_snapshot();
    assert_eq!(snap["privacy_blackout"].as_bool(), Some(false));
    assert_eq!(snap["single_window_active"].as_bool(), Some(true));
}
