//! Comprehensive Wave B end-to-end UI regression tests:
//! - Legacy `settings.json` seamless deserialization + round-trip persistence for new privacy/audio/mode fields
//! - `GuideOverlay` receiving, badge lookup, Esc/window-switch dismissal, and TTL expiration
//! - `show()` routing for `"guide"`, `"receipt"` (including `LocalDone` / `Cancelled` earcon triggers), and `"bg_jobs"`
//! - Control Center More page interaction mode / privacy / audio / single-window / diagnostics / bg-jobs hit testing
//! - Tray tooltip & diagnostics summary formatting

#![cfg(windows)]

use kalino_agent::guide::{Arrow, GuideOverlay, HighlightBox, NumberBadge, PointF};
use kalino_agent::island::hub::{
    action_for_hit, bg_jobs_stop_event, format_diagnostics_summary, interaction_mode_event,
    privacy_policy_event, single_window_event, BgJobsSummary, HubAction, HubHit, HubLayout,
    HubPage, HubSnapshot, ReceiptSummary, SettingsLayout,
};
use kalino_agent::island::{hit_test_mode, IslandMode, UpgradedHit};
use kalino_agent::settings::{InteractionModeSetting, Settings, UiSkin};
use kalino_agent::tray::format_tray_tooltip;
use kalino_agent::win::guide_overlay::GuideOverlayState;
use kalino_agent::win::tts::EarconKind;
use kalino_agent::win::ui::{route_aux_show, ShowAuxState};
use kalino_agent::wire::Json;
use serde_json::{json, Value};

fn as_json_map(v: Value) -> Json {
    match v {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

#[test]
fn legacy_settings_deserialize_safely_and_wave_b_fields_roundtrip() {
    // Old settings.json lacking all Wave B fields must keep exact backward-compatible defaults.
    let legacy = Settings::of(&json!({
        "always_listen": true,
        "skin": "liquid-glass",
        "glass_ocean": false
    }));
    assert_eq!(legacy.skin, UiSkin::LiquidGlass);
    assert!(!legacy.glass_ocean);
    assert!(legacy.privacy_blackout);
    assert!(!legacy.no_shots);
    assert!(legacy.earcons_enabled);
    assert!(!legacy.tts_enabled);
    assert_eq!(legacy.interaction_mode, InteractionModeSetting::Command);

    let default_policy = legacy.privacy_policy();
    assert!(default_policy.blackout_enabled);
    assert!(default_policy.redact_passwords);
    assert!(!default_policy.no_shots);

    // Every InteractionModeSetting variant + privacy/audio toggles serialize and roundtrip cleanly.
    for (mode, expected_str) in [
        (InteractionModeSetting::Command, "command"),
        (InteractionModeSetting::Dictation, "dictation"),
        (InteractionModeSetting::Guide, "guide"),
    ] {
        let mut s = legacy.clone();
        s.privacy_blackout = false;
        s.no_shots = true;
        s.earcons_enabled = false;
        s.tts_enabled = true;
        s.interaction_mode = mode;

        let encoded = s.json();
        assert_eq!(encoded["privacy_blackout"], false);
        assert_eq!(encoded["no_shots"], true);
        assert_eq!(encoded["earcons_enabled"], false);
        assert_eq!(encoded["tts_enabled"], true);
        assert_eq!(encoded["interaction_mode"], expected_str);

        let decoded = Settings::of(&encoded);
        assert_eq!(decoded, s);
        let pol = decoded.privacy_policy();
        assert!(!pol.blackout_enabled);
        assert!(!pol.redact_passwords);
        assert!(pol.no_shots);
    }

    // Unknown mode strings gracefully default back to Command.
    assert_eq!(
        InteractionModeSetting::from_str_or_default("unknown"),
        InteractionModeSetting::Command
    );
}

#[test]
fn show_routes_guide_receipt_and_bg_jobs_cleanly_with_earcon_triggers() {
    let mut aux = ShowAuxState::default();
    let mut guide = GuideOverlayState::new();

    // 1. "guide" payload populates GuideOverlay, supports Set-of-Mark lookup and TTL expiry
    let mut ov = GuideOverlay::new(12, "0x0000cafe", 2_000, 4_000)
        .with_hint("请说“点 2 号”或直接点击");
    assert!(ov.push_highlight(HighlightBox::new(120.0, 140.0, 88.0, 32.0).with_label("提交")));
    assert!(ov.push_arrow(Arrow::new(PointF::new(60.0, 100.0), PointF::new(120.0, 156.0))));
    assert!(ov.push_badge(NumberBadge::new(2, PointF::new(120.0, 140.0)).with_label("提交")));

    let guide_msg = as_json_map(json!({ "guide": ov.to_json() }));
    let res = route_aux_show(&guide_msg, 2_000, &mut aux, &mut guide);
    assert!(res.guide_touched);
    assert!(guide.is_visible());
    assert_eq!(guide.find_badge(2).unwrap().label.as_str(), "提交");
    assert!(!guide.tick_expire(5_999));
    assert!(guide.tick_expire(6_000));
    assert!(!guide.is_visible());

    // Re-show and verify explicit clear via empty object {} or {"clear": true}
    route_aux_show(&guide_msg, 2_000, &mut aux, &mut guide);
    assert!(guide.is_visible());
    route_aux_show(&as_json_map(json!({ "guide": { "clear": true } })), 2_100, &mut aux, &mut guide);
    assert!(!guide.is_visible());

    route_aux_show(&guide_msg, 2_000, &mut aux, &mut guide);
    assert!(guide.is_visible());
    route_aux_show(&as_json_map(json!({ "guide": {} })), 2_100, &mut aux, &mut guide);
    assert!(!guide.is_visible());

    // 2. "receipt" payload updates compact explainable summary and triggers earcons on LocalDone / Cancelled
    let local_done_msg = as_json_map(json!({
        "receipt": {
            "state": "LocalDone",
            "planner_calls": 0,
            "write_attempts": 0,
            "summary": "",
            "reason": ""
        }
    }));
    let res_done = route_aux_show(&local_done_msg, 3_000, &mut aux, &mut guide);
    assert!(res_done.receipt_touched);
    assert_eq!(res_done.earcon, Some(EarconKind::LocalDone));
    let r_done = aux.receipt.as_ref().expect("receipt populated");
    assert!(r_done.compact_line.contains('0'));

    let cancelled_msg = as_json_map(json!({
        "receipt": {
            "state": "Cancelled",
            "planner_calls": 1,
            "write_attempts": 0,
            "summary": "窗口已切换",
            "reason": "已跳过点击"
        }
    }));
    let res_cancel = route_aux_show(&cancelled_msg, 3_100, &mut aux, &mut guide);
    assert!(res_cancel.receipt_touched);
    assert_eq!(res_cancel.earcon, Some(EarconKind::Cancelled));
    assert_eq!(
        aux.receipt.as_ref().unwrap().compact_line,
        "窗口已切换 · 已跳过点击"
    );

    // 3. "bg_jobs" supports both array and summary-object forms
    let bg_arr = as_json_map(json!({
        "bg_jobs": [
            { "id": "bg-1", "status": "running", "title": "整理下载目录" },
            { "id": "bg-2", "status": "done", "title": "已完成任务" },
            { "id": "bg-3", "status": "queued", "title": "导出周报" }
        ]
    }));
    let res_bg = route_aux_show(&bg_arr, 3_200, &mut aux, &mut guide);
    assert!(res_bg.bg_jobs_touched);
    assert_eq!(aux.bg_jobs.running, 2);
    assert_eq!(aux.bg_jobs.first_job_id.as_deref(), Some("bg-1"));
    assert!(aux.bg_jobs.label.contains("2"));
    assert!(aux.bg_jobs.label.contains("整理下载目录"));

    let bg_idle = BgJobsSummary::from_value(&json!({ "running": 0 }));
    assert_eq!(bg_idle.running, 0);
}

#[test]
fn diagnostics_summary_tray_tooltip_and_inbox_events_are_well_formed() {
    let diag = json!({
        "microphone": true,
        "uia_controls": true,
        "monitors_count": 2,
        "privacy_blackout": true,
        "single_window_active": true,
    });
    let summary = format_diagnostics_summary(&diag);
    assert!(summary.contains('2'));
    assert!(!summary.is_empty());

    let tip_zh = format_tray_tooltip("就绪", "指路", 2, true, true);
    assert!(tip_zh.contains("SkyVox"));
    assert!(tip_zh.contains("指路"));
    assert!(tip_zh.contains("单窗锁定"));
    assert!(tip_zh.contains("后台 2"));

    let tip_en = format_tray_tooltip("Ready", "Guide", 1, false, false);
    assert!(tip_en.contains("Guide"));
    assert!(tip_en.contains("BG 1"));

    // Backward-compatible inbox events
    assert_eq!(
        interaction_mode_event(InteractionModeSetting::Guide)["mode"],
        "guide"
    );
    let priv_ev = privacy_policy_event(true, true);
    assert_eq!(priv_ev["kind"], "privacy");
    assert_eq!(priv_ev["no_shots"], true);
    let stop_ev = bg_jobs_stop_event(Some("job-7"));
    assert_eq!(stop_ev["kind"], "bg_jobs_stop");
    assert_eq!(stop_ev["job_id"], "job-7");
    let win_ev = single_window_event(true, Some(0x1234));
    assert_eq!(win_ev["kind"], "single_window");
    assert_eq!(win_ev["hwnd"], 0x1234);
}

#[test]
fn control_center_wave_b_controls_hit_test_in_both_skins() {
    let w = kalino_agent::island::tokens::HUB_WIDTH;
    let h = HubLayout::compute(w).height;

    for skin in UiSkin::ALL {
        let mut snap = HubSnapshot::default();
        snap.skin = skin;
        snap.nav.page = HubPage::More;
        snap.diagnostics_summary = "麦克风正常 · UIA 就绪 · 多屏 1 块 · 隐私打码已开".into();
        snap.last_receipt = ReceiptSummary::from_value(&json!({
            "state": "LocalDone",
            "planner_calls": 0,
            "write_attempts": 0
        }));
        snap.bg_jobs = BgJobsSummary::from_value(&json!([
            { "id": "j1", "status": "running", "title": "检索文件" }
        ]));

        let mut layout = SettingsLayout::compute(w, h, &snap);
        snap.nav.scroll = layout.max_scroll;
        layout.resize(w, h, snap.nav.scroll);

        let mode_segs = layout
            .interaction_mode_segs
            .expect("interaction mode 3-segment picker must exist in both skins");
        for (mode, r) in mode_segs {
            if r.y >= layout.viewport.y && r.y + r.h <= layout.viewport.y + layout.viewport.h {
                assert_eq!(
                    hit_test_mode(r.x + r.w * 0.5, r.y + r.h * 0.5, w, h, &IslandMode::Hub, &snap),
                    UpgradedHit::Hub(HubHit::InteractionMode(mode)),
                    "skin={skin:?} mode={mode:?}"
                );
                assert_eq!(
                    action_for_hit(HubHit::InteractionMode(mode), &snap),
                    HubAction::SetInteractionMode(mode)
                );
            }
        }

        for (hit, expected_action) in [
            (HubHit::TogglePrivacyBlackout, HubAction::TogglePrivacyBlackout),
            (HubHit::ToggleNoShots, HubAction::ToggleNoShots),
            (HubHit::ToggleEarcons, HubAction::ToggleEarcons),
            (HubHit::ToggleTts, HubAction::ToggleTts),
            (HubHit::ToggleSingleWindow, HubAction::ToggleSingleWindow),
            (HubHit::RunDiagnostics, HubAction::RunDiagnostics),
            (HubHit::StopBgJobs, HubAction::StopBgJobs),
        ] {
            // Audio feedback now sits beside speech recognition at the top.
            snap.nav.scroll = if matches!(hit, HubHit::ToggleEarcons | HubHit::ToggleTts) {
                0.0
            } else { layout.max_scroll };
            layout.resize(w, h, snap.nav.scroll);
            let row = layout
                .rows
                .iter()
                .find(|r| r.hit == Some(hit))
                .expect("expected Wave B row");
            let r = row.rect;
            assert!(
                r.y >= layout.viewport.y && r.y + r.h <= layout.viewport.y + layout.viewport.h,
                "skin={skin:?} hit={hit:?} should be inside its settings viewport"
            );
            assert_eq!(
                hit_test_mode(r.x + r.w * 0.5, r.y + r.h * 0.5, w, h, &IslandMode::Hub, &snap),
                UpgradedHit::Hub(hit)
            );
            assert_eq!(action_for_hit(hit, &snap), expected_action);
        }
    }
}
