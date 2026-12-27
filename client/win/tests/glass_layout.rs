use kalino_agent::island::hub::{HubHit, HubLayout, HubPage, HubSnapshot, SettingsLayout};
use kalino_agent::island::{
    hit_test_mode, mode_target_size, ApprovalLayout, IslandMode, RectF, UpgradedHit,
};
use kalino_agent::settings::{AsrBackend, UiSkin};

fn glass() -> HubSnapshot {
    HubSnapshot {
        skin: UiSkin::LiquidGlass,
        connected: true,
        supports_brain_tuning: true,
        ..HubSnapshot::default()
    }
}

fn check(snap: &HubSnapshot, r: RectF, hit: HubHit) {
    let (w, h) = mode_target_size(&IslandMode::Hub);
    assert!(r.x >= 0.0 && r.y >= 0.0 && r.x + r.w <= w && r.y + r.h <= h);
    assert_eq!(
        hit_test_mode(
            r.x + r.w / 2.0,
            r.y + r.h / 2.0,
            w,
            h,
            &IslandMode::Hub,
            snap
        ),
        UpgradedHit::Hub(hit)
    );
}

#[test]
fn glass_controls_follow_their_drawn_rectangles() {
    let snap = glass();
    let (w, h) = mode_target_size(&IslandMode::Hub);
    let l = HubLayout::for_skin(w, snap.skin);
    assert_eq!(l.height, h);
    for (r, hit) in [
        (l.close_btn, HubHit::Close),
        (l.more_btn, HubHit::MoreMenu),
        (l.fast_btn, HubHit::FastToggle),
        (l.always_toggle, HubHit::AlwaysToggle),
        (l.quick_btn, HubHit::QuickInput),
        (l.panel_btn, HubHit::TogglePanel),
        (l.quit_btn, HubHit::Quit),
    ] {
        check(&snap, r, hit);
    }
    for (v, r) in l.guard_segs {
        check(&snap, r, HubHit::MouseGuard(v));
    }
    for (v, r) in l.reasoning_segs {
        check(&snap, r, HubHit::Reasoning(v));
    }
    for (v, r) in l.hotkey_rows {
        check(&snap, r, HubHit::Hotkey(v));
    }
}

#[test]
fn glass_settings_fit_and_scrolled_controls_remain_clickable() {
    let mut snap = glass();
    snap.nav.page = HubPage::More;
    snap.asr_backend = AsrBackend::XAsrOffline;
    let (w, h) = mode_target_size(&IslandMode::Hub);
    let mut l = SettingsLayout::compute(w, h, &snap);
    assert!(l.max_scroll > 0.0);
    for (v, r) in l.asr_segs.unwrap() {
        check(&snap, r, HubHit::AsrBackend(v));
    }
    for (v, r) in l.hotkey_alt_btns.unwrap() {
        check(&snap, r, HubHit::HotkeyAlt(v));
    }
    let ocean_r = l.ocean_toggle.expect("LiquidGlass More page must expose ocean backdrop toggle");
    if ocean_r.y + ocean_r.h <= l.viewport.y + l.viewport.h {
        check(&snap, ocean_r, HubHit::ToggleGlassOcean);
    }
    let mut ascii_snap = snap.clone();
    ascii_snap.skin = UiSkin::Ascii;
    assert!(SettingsLayout::compute(w, h, &ascii_snap).ocean_toggle.is_none());

    for expected in [HubHit::EditInstructions, HubHit::ToggleEarcons, HubHit::ToggleTts] {
        let row = l.rows.iter().find(|r| r.hit == Some(expected)).unwrap();
        check(&snap, row.rect, expected);
    }
    // The audio controls now sit alongside ASR at the top.
    snap.nav.scroll = l.max_scroll;
    l.resize(w, h, snap.nav.scroll);
    for (mode, r) in l.interaction_mode_segs.expect("LiquidGlass More page must expose interaction mode segments") {
        check(&snap, r, HubHit::InteractionMode(mode));
    }
    for expected in [
        HubHit::TogglePrivacyBlackout,
        HubHit::ToggleNoShots,
        HubHit::ToggleSingleWindow,
        HubHit::RunDiagnostics,
        HubHit::StopBgJobs,
    ] {
        let row = l.rows.iter().find(|r| r.hit == Some(expected)).expect("LiquidGlass Wave B row");
        check(&snap, row.rect, expected);
    }

    // Qwen3 GPU adds extra idle VRAM rows; scrolling keeps both skin selector and bottom row clickable
    snap.asr_backend = AsrBackend::Qwen3Torch;
    snap.qwen_directml = false;
    snap.nav.scroll = 0.0;
    l = SettingsLayout::compute(w, h, &snap);
    assert!(l.max_scroll > 0.0);
    // Scroll to skin selector band and verify
    let skin_y = l.skin_segs.unwrap()[0].1.y;
    let skin_scroll = (skin_y - l.viewport.y - 20.0).clamp(0.0, l.max_scroll);
    snap.nav.scroll = skin_scroll;
    l.resize(w, h, snap.nav.scroll);
    for (v, r) in l.skin_segs.unwrap() {
        check(&snap, r, HubHit::Skin(v));
    }
    check(&snap, l.ocean_toggle.unwrap(), HubHit::ToggleGlassOcean);
    // Scroll to bottom and verify last interactive row
    snap.nav.scroll = l.max_scroll;
    l.resize(w, h, snap.nav.scroll);
    check(&snap, l.rows.last().unwrap().rect, HubHit::StopBgJobs);
}

#[test]
fn glass_confirmation_keeps_a_gap_between_actions() {
    let l = ApprovalLayout::for_skin(400.0, 180.0, UiSkin::LiquidGlass);
    assert!(l.deny.x + l.deny.w + 10.0 <= l.confirm.x);
    assert_eq!(l.confirm.x + l.confirm.w, 384.0);
    assert!(l.confirm.w <= 164.0);
}

#[test]
fn glass_corners_track_the_visible_contour_at_each_dpi() {
    use kalino_agent::island::{capsule_contains_for_skin, tokens::glass::concentric_radius};
    let snap = glass();
    let (w, h) = mode_target_size(&IslandMode::Hub);
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let inside = |x, y, skin| {
            capsule_contains_for_skin(x * scale, y * scale, w * scale, h * scale, scale, skin)
        };
        for (x, y) in [(8.0, 8.0), (w - 8.0, 8.0), (8.0, h - 8.0), (w - 8.0, h - 8.0)] {
            assert!(inside(x, y, snap.skin));
            assert!(!inside(x, y, UiSkin::Ascii));
            assert_ne!(hit_test_mode(x, y, w, h, &IslandMode::Hub, &snap), UpgradedHit::None);
        }
        assert!(!inside(6.0, 6.0, snap.skin));
        assert!(!inside(w, h / 2.0, snap.skin));
        assert!(!inside(-0.1, h / 2.0, snap.skin));
    }
    assert_eq!(concentric_radius(30.0, 2.0), 28.0);
    assert_eq!(concentric_radius(2.0, 3.0), 0.0);
}
