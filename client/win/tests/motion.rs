use kalino_agent::motion::{
    MotionGuard, MotionOutcome, MouseGuard, MOVE_THROTTLE, RELAXED_DEADZONE, SELF_ACTION_GRACE,
    STRICT_DEADZONE,
};
use kalino_agent::settings::Settings;
use serde_json::json;

#[test]
fn initial_move_establishes_anchor_without_false_trigger() {
    // Regression test for legacy (-1e9, -1e9) initial coordinate causing first deadzone miss.
    let mut g = MotionGuard::new(MouseGuard::Relaxed);
    assert_eq!(g.anchor(), None);
    assert_eq!(g.on_move((500.0, 300.0), 1.0), MotionOutcome::Ignore);
    assert_eq!(g.anchor(), Some((500.0, 300.0)));

    let mut strict = MotionGuard::new(MouseGuard::Strict);
    assert_eq!(strict.on_move((120.0, 240.0), 1.0), MotionOutcome::Ignore);
    assert_eq!(strict.anchor(), Some((120.0, 240.0)));
}

#[test]
fn relaxed_euclidean_deadzone_keeps_fixed_anchor_without_drift() {
    let mut g = MotionGuard::new(MouseGuard::Relaxed);
    g.set_anchor((100.0, 100.0));

    // Repeated 4-pixel nudges back and forth inside the 10 DIP radius must never drift anchor or fire.
    for i in 0..20 {
        let t = 1.0 + i as f64 * 0.1;
        let offset = if i % 2 == 0 { 6.0 } else { -6.0 };
        assert_eq!(g.on_move((100.0 + offset, 100.0 + offset), t), MotionOutcome::Ignore);
        assert_eq!(g.anchor(), Some((100.0, 100.0)));
    }

    // Diagonal point (7, 7) has Euclidean distance ~9.899 <= 10.0 -> still ignored.
    assert!((7.0_f64).hypot(7.0) <= RELAXED_DEADZONE);
    assert_eq!(g.on_move((107.0, 107.0), 5.0), MotionOutcome::Ignore);
    assert_eq!(g.anchor(), Some((100.0, 100.0)));

    // Diagonal point (8, 7) has Euclidean distance ~10.63 > 10.0 -> triggers PointerMove and updates anchor.
    assert!((8.0_f64).hypot(7.0) > RELAXED_DEADZONE);
    assert_eq!(g.on_move((108.0, 107.0), 5.1), MotionOutcome::PointerMove);
    assert_eq!(g.anchor(), Some((108.0, 107.0)));
}

#[test]
fn throttle_does_not_drop_displacement_or_drift_anchor() {
    let mut g = MotionGuard::new(MouseGuard::Relaxed);
    g.set_anchor((100.0, 100.0));

    assert_eq!(g.on_move((120.0, 100.0), 1.0), MotionOutcome::PointerMove);
    assert_eq!(g.anchor(), Some((120.0, 100.0)));

    // Within MOVE_THROTTLE: ignored and anchor remains at (120, 100).
    assert_eq!(g.on_move((150.0, 100.0), 1.0 + MOVE_THROTTLE * 0.5), MotionOutcome::Ignore);
    assert_eq!(g.anchor(), Some((120.0, 100.0)));

    // After MOVE_THROTTLE: still evaluated against (120, 100), so it fires cleanly.
    assert_eq!(g.on_move((150.0, 100.0), 1.0 + MOVE_THROTTLE + 0.01), MotionOutcome::PointerMove);
    assert_eq!(g.anchor(), Some((150.0, 100.0)));
}

#[test]
fn click_only_ignores_all_moves_but_takes_over_on_click() {
    let mut g = MotionGuard::new(MouseGuard::ClickOnly);
    g.set_anchor((100.0, 100.0));

    assert_eq!(g.on_move((900.0, 900.0), 1.0), MotionOutcome::Ignore);
    assert_eq!(g.on_move((0.0, 0.0), 2.0), MotionOutcome::Ignore);

    // Click or wheel immediately takes over even in ClickOnly mode.
    assert_eq!(g.on_press(Some((400.0, 400.0)), 2.5), MotionOutcome::Takeover);
    assert_eq!(g.anchor(), Some((400.0, 400.0)));
}

#[test]
fn strict_uses_legacy_3_dip_deadzone() {
    let mut g = MotionGuard::new(MouseGuard::Strict);
    g.set_anchor((200.0, 200.0));

    assert_eq!(STRICT_DEADZONE, 3.0);
    assert_eq!(g.on_move((202.0, 202.0), 1.0), MotionOutcome::Ignore); // hypot = 2.828 <= 3.0
    assert_eq!(g.on_move((203.0, 201.0), 1.1), MotionOutcome::PointerMove); // hypot = 3.162 > 3.0
}

#[test]
fn self_action_grace_suppresses_stray_moves_but_never_clicks() {
    let mut g = MotionGuard::new(MouseGuard::Strict);
    g.set_anchor((50.0, 50.0));

    g.begin_action(10.0);
    // During an active agent action, stray unmarked moves are ignored.
    assert_eq!(g.on_move((80.0, 80.0), 10.05), MotionOutcome::Ignore);
    // User clicks during an active action MUST still trigger Takeover immediately.
    assert_eq!(g.on_press(Some((80.0, 80.0)), 10.06), MotionOutcome::Takeover);

    g.end_action(Some((300.0, 300.0)), 10.1);
    assert_eq!(g.anchor(), Some((300.0, 300.0)));

    // Within grace window after end_action, stray moves are ignored.
    assert_eq!(
        g.on_move((320.0, 320.0), 10.1 + SELF_ACTION_GRACE * 0.5),
        MotionOutcome::Ignore
    );
    // After grace window expires, user moves are detected normally.
    assert_eq!(
        g.on_move((320.0, 320.0), 10.1 + SELF_ACTION_GRACE + 0.05),
        MotionOutcome::PointerMove
    );
}

#[test]
fn settings_persists_mouse_guard_with_coexist_default() {
    let default_s = Settings::of(&json!({}));
    assert_eq!(default_s.mouse_guard, MouseGuard::Coexist);

    for (raw, expected) in [
        ("coexist", MouseGuard::Coexist),
        ("click_only", MouseGuard::ClickOnly),
        ("relaxed", MouseGuard::Relaxed),
        ("strict", MouseGuard::Strict),
        ("unknown_value", MouseGuard::Coexist),
    ] {
        let s = Settings::of(&json!({"mouse_guard": raw}));
        assert_eq!(s.mouse_guard, expected);
        let roundtrip = Settings::of(&s.json());
        assert_eq!(roundtrip.mouse_guard, expected);
    }
}

#[test]
fn coexist_ignores_all_moves_and_clicks_and_enables_cursor_borrow() {
    let mut g = MotionGuard::new(MouseGuard::Coexist);
    g.set_anchor((100.0, 100.0));

    assert_eq!(MouseGuard::default(), MouseGuard::Coexist);
    assert!(MouseGuard::Coexist.borrows_cursor());
    assert!(MouseGuard::ClickOnly.borrows_cursor());
    assert!(!MouseGuard::Relaxed.borrows_cursor());
    assert!(!MouseGuard::Strict.borrows_cursor());

    // Free mouse moves anywhere on screen never pause or trigger WaitForRest.
    assert_eq!(g.on_move((1200.0, 800.0), 1.0), MotionOutcome::Ignore);
    assert_eq!(g.on_move((10.0, 20.0), 2.0), MotionOutcome::Ignore);

    // User clicks / scrolls elsewhere never pause SkyVox in Coexist mode.
    assert_eq!(g.on_press(Some((600.0, 400.0)), 2.5), MotionOutcome::Ignore);
    assert_eq!(g.anchor(), Some((600.0, 400.0)));
    assert_eq!(g.on_press(None, 3.0), MotionOutcome::Ignore);
}

#[test]
fn coexist_keyboard_yields_only_while_agent_types_and_escape_always_stops() {
    let mut g = MotionGuard::new(MouseGuard::Coexist);

    // Typing in another window while SkyVox is not injecting keys does not abort SkyVox.
    assert!(!g.keyboard_active());
    assert_eq!(g.on_key(false, 1.0), MotionOutcome::Ignore);

    // Esc ALWAYS triggers Takeover/stop immediately even when idle in Coexist mode.
    assert_eq!(g.on_key(true, 1.1), MotionOutcome::Takeover);

    // While SkyVox is actively typing/sending combos, user typing yields politely.
    g.begin_keyboard_action();
    assert!(g.keyboard_active());
    assert_eq!(g.on_key(false, 1.2), MotionOutcome::Takeover);
    assert_eq!(g.on_key(true, 1.3), MotionOutcome::Takeover);

    g.end_keyboard_action();
    assert!(!g.keyboard_active());
    assert_eq!(g.on_key(false, 1.4), MotionOutcome::Ignore);

    // Legacy modes always treat non-modifier key presses as takeover.
    for mode in [MouseGuard::ClickOnly, MouseGuard::Relaxed, MouseGuard::Strict] {
        let mut legacy = MotionGuard::new(mode);
        assert_eq!(legacy.on_key(false, 2.0), MotionOutcome::Takeover);
        assert_eq!(legacy.on_key(true, 2.1), MotionOutcome::Takeover);
    }
}

#[cfg(windows)]
#[test]
fn polite_drag_yield_waits_for_release_respects_cancel_and_never_interrupts_long_drag() {
    use kalino_agent::win::input::{wait_while_mouse_held, DRAG_YIELD_PATIENCE};
    use std::time::Duration;

    // 1. Not held -> immediate pass with zero sleeps.
    let mut sleeps = 0usize;
    wait_while_mouse_held(
        DRAG_YIELD_PATIENCE,
        Duration::from_millis(10),
        || false,
        || Ok(()),
        |_| sleeps += 1,
    )
    .unwrap();
    assert_eq!(sleeps, 0);

    // 2. User holds mouse button for 50ms then releases -> waits politely then proceeds.
    let mut polls = 0usize;
    let mut slept = Duration::ZERO;
    wait_while_mouse_held(
        DRAG_YIELD_PATIENCE,
        Duration::from_millis(10),
        || {
            polls += 1;
            polls <= 5
        },
        || Ok(()),
        |d| slept += d,
    )
    .unwrap();
    assert_eq!(slept, Duration::from_millis(50));

    // 3. Takeover cancellation interrupts the drag-wait immediately.
    let takeover = kalino_agent::takeover::Takeover::new();
    let gen = takeover.generation();
    let mut checks = 0usize;
    let err = wait_while_mouse_held(
        DRAG_YIELD_PATIENCE,
        Duration::from_millis(10),
        || true,
        || {
            checks += 1;
            if checks >= 3 {
                takeover.bump();
            }
            takeover.check_input(gen)
        },
        |_| {},
    )
    .unwrap_err();
    assert!(format!("{err:?}").contains(kalino_agent::takeover::INTERRUPTED));

    // 4. User drags continuously beyond 1500ms -> politely gives up without interrupting drag.
    let mut total_wait = Duration::ZERO;
    let timeout_err = wait_while_mouse_held(
        DRAG_YIELD_PATIENCE,
        Duration::from_millis(10),
        || true,
        || Ok(()),
        |d| total_wait += d,
    )
    .unwrap_err();
    assert_eq!(total_wait, DRAG_YIELD_PATIENCE);
    assert!(format!("{timeout_err:?}").contains("interrupting a drag"));
}

#[test]
fn named_aliases_and_tray_activation_plans_wake_background_apps() {
    use kalino_agent::named::{
        is_auxiliary_window_class, is_single_instance_tray_app, normalize_target, plan_activation,
        window, ActivationPlan, HiddenCandidate, Seen,
    };

    // Conversational background/tray prefix normalization
    assert_eq!(normalize_target("后台微信"), "微信");
    assert_eq!(normalize_target("后台的微信"), "微信");
    assert_eq!(normalize_target("已经打开了的微信"), "微信");
    assert_eq!(normalize_target("托盘里的微信"), "微信");
    assert_eq!(normalize_target("  T3  "), "t3");

    // Visible alias matching: 微信 <-> WeChat/Weixin, T3 <-> T3 Code, Edge <-> msedge, 资源管理器 <-> explorer
    let visible = [
        Seen { exe: "weixin", app: "WeChat", title: "微信", minimized: false },
        Seen { exe: "t3-code", app: "T3 Code", title: "SkyVox - T3 Code", minimized: false },
        Seen { exe: "msedge", app: "Microsoft Edge", title: "GitHub", minimized: false },
        Seen { exe: "explorer", app: "File Explorer", title: "Downloads", minimized: false },
    ];
    assert_eq!(window("微信", &visible), Some(0));
    assert_eq!(window("后台微信", &visible), Some(0));
    assert_eq!(window("WeChat", &visible), Some(0));
    assert_eq!(window("Weixin", &visible), Some(0));
    assert_eq!(window("T3", &visible), Some(1));
    assert_eq!(window("T3 Code", &visible), Some(1));
    assert_eq!(window("Edge", &visible), Some(2));
    assert_eq!(window("资源管理器", &visible), Some(3));

    // Hidden tray main window (WeChat minimized to tray: IsWindowVisible == false)
    // Auxiliary windows (IME, TrayIconMessageWindow) must be ignored in favor of WeChatMainWndForPC.
    assert!(is_auxiliary_window_class("Default IME"));
    assert!(is_auxiliary_window_class("MSCTFIME UI"));
    assert!(is_auxiliary_window_class("TrayIconMessageWindow"));
    assert!(is_single_instance_tray_app("weixin"));
    assert!(is_single_instance_tray_app("wechat"));
    assert!(is_single_instance_tray_app("qq"));
    assert!(is_single_instance_tray_app("feishu"));
    assert!(is_single_instance_tray_app("dingtalk"));

    let hidden_wechat = [
        HiddenCandidate {
            exe: "wechat",
            app: "WeChat",
            title: "Default IME",
            class: "Default IME",
            path: r"C:\Program Files\Tencent\WeChat\WeChat.exe",
            visible: false,
            minimized: false,
            has_owner: true,
            area: 0,
        },
        HiddenCandidate {
            exe: "wechat",
            app: "WeChat",
            title: "",
            class: "TrayIconMessageWindow",
            path: r"C:\Program Files\Tencent\WeChat\WeChat.exe",
            visible: false,
            minimized: false,
            has_owner: true,
            area: 0,
        },
        HiddenCandidate {
            exe: "wechat",
            app: "WeChat",
            title: "微信",
            class: "WeChatMainWndForPC",
            path: r"C:\Program Files\Tencent\WeChat\WeChat.exe",
            visible: false,
            minimized: false,
            has_owner: false,
            area: 960 * 640,
        },
    ];
    assert_eq!(
        plan_activation("后台微信", &[], &hidden_wechat),
        ActivationPlan::HiddenWindow(2)
    );

    // New Weixin 4.x closed to tray with main window destroyed -> only message-only window remains ->
    // re-invoke the exact running exe path (single-instance activation, never launches a duplicate).
    let destroyed_main_weixin = [HiddenCandidate {
        exe: "weixin",
        app: "",
        title: "",
        class: "Chrome_MessageWindow",
        path: r"C:\Program Files\Tencent\Weixin\Weixin.exe",
        visible: false,
        minimized: false,
        has_owner: true,
        area: 0,
    }];
    assert_eq!(
        plan_activation("已经打开了的微信", &[], &destroyed_main_weixin),
        ActivationPlan::SingleInstanceRelaunch {
            exe_path: r"C:\Program Files\Tencent\Weixin\Weixin.exe".to_string(),
        }
    );

    // Weixin 4.x with hidden mmui::MainWindow -> direct HiddenWindow wake.
    let mmui_weixin = [HiddenCandidate {
        exe: "weixin",
        app: "Weixin",
        title: "微信",
        class: "mmui::MainWindow",
        path: r"C:\Program Files\Tencent\Weixin\Weixin.exe",
        visible: false,
        minimized: false,
        has_owner: false,
        area: 1000 * 700,
    }];
    assert_eq!(
        plan_activation("微信", &[], &mmui_weixin),
        ActivationPlan::HiddenWindow(0)
    );

    // Not running at all -> LaunchFallback.
    assert_eq!(plan_activation("飞书", &[], &hidden_wechat), ActivationPlan::LaunchFallback);
}
