use kalino_base::{frames, memory::*, protocol::*};
use kalino_desktop::{
    cua,
    drive::{Desktop, Outcome, Trouble},
    media,
};
use kalino_engine::{
    fast_cmd::*,
    live::{Live, Setup},
    machine::{Core, CoreConfig},
    workflow::{Assertion, Operation, Step as RecipeStep, Workflow},
};
use kalino_judge::{
    gate::mode_allows,
    safety::{refuse, same_step, DEFAULT_ASKS},
};
use kalino_planner::brief::{Call, Failed, Planner};
use serde_json::json;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Default)]
struct Desk(Mutex<Vec<Action>>);
fn observation() -> Observation {
    Observation {
        obs_id: "id".into(),
        t: 0.into(),
        clock: String::new(),
        tz: String::new(),
        frontmost: "chrome.exe".into(),
        focused: "1".into(),
        windows: vec![],
        elements: vec![Element {
            r#ref: "box".into(),
            selected: true,
            value: "0".into(),
            ..Default::default()
        }],
        screen: Screen {
            width: 1280.into(),
            height: 720.into(),
            scale: 1.into(),
            origin: "top-left".into(),
        },
        image: String::new(),
    }
}
impl Desktop for Desk {
    fn observe(&self, _: &str, _: f64) -> Result<Observation, Trouble> {
        Ok(observation())
    }
    fn focused_id(&self) -> Result<String, Trouble> {
        Ok("1".into())
    }
    fn focused(&self) -> Result<(String, String), Trouble> {
        Ok(("1".into(), "chrome.exe".into()))
    }
    fn execute(&self, a: &Action, _: bool) -> Result<Outcome, Trouble> {
        self.0.lock().unwrap().push(a.clone());
        Ok(("done".into(), String::new()))
    }
    fn serves(&self, _: &str) -> bool {
        false
    }
}
struct NoModel;
impl Planner for NoModel {
    fn plan(&self, _: &Plan) -> Result<Decision, Failed> {
        panic!("model should not be called")
    }
    fn calls(&self) -> Vec<Call> {
        vec![]
    }
}
#[test]
fn five_states_and_pending_skip() {
    use ActionResultState::*;
    for (s, name) in [
        (NotSent, "not_sent"),
        (AcceptedPending, "accepted_pending"),
        (Verified, "verified"),
        (Failed, "failed"),
        (Unknown, "unknown"),
    ] {
        assert_eq!(json!(s), name);
        assert_eq!(
            serde_json::from_value::<ActionResultState>(json!(name)).unwrap(),
            s
        )
    }
    assert!(!media::track_changed("A", "A"));
    assert!(!media::track_changed("A", ""));
    assert!(media::track_changed("A", "B"));
    assert!(matches!(
        media::pending_skip(42),
        media::ControlOutcome::Pending { elapsed_ms: 42, .. }
    ));
    for status in [
        media::PlaybackStatus::Changing,
        media::PlaybackStatus::Playing,
    ] {
        assert!(matches!(
            media::skip_outcome("A", "A", status, 40),
            Some(media::ControlOutcome::Pending { .. })
        ));
    }
    assert!(matches!(
        media::skip_outcome("A", "A", media::PlaybackStatus::Closed, 40),
        Some(media::ControlOutcome::Unknown { .. })
    ));
    assert!(media::skip_outcome("A", "B", media::PlaybackStatus::Playing, 40).is_none());
}
#[test]
fn scroll_requires_directional_proof() {
    use ActionResultState::*;
    for info in [
        "",
        "scroll_at_top=true",
        "not_scroll_at_end=true",
        "scroll_at_end=trueish",
    ] {
        assert_eq!(scroll_state(true, 30, info), Unknown)
    }
    assert_eq!(scroll_state(true, 30, "scroll_at_end=true"), Verified);
    assert_eq!(scroll_state(false, 30, "scroll_at_top=true"), Verified);
    let result = NativeFastCmdExecutor.execute(
        FastCmd::Scroll {
            down: true,
            amount: 30,
        },
        &Desk::default(),
    );
    assert!(
        matches!(result,FastCmdOutcome::Done{state:Unknown,reply,..} if reply=="已向下滚动（未确认到达底部）")
    );
}
#[test]
fn target_identity_ttl_and_capacity() {
    let tree = json!({"element_token":"s:1","role":"Button","name":"Delete"});
    let steps = [json!({"element_token":"s:1"})];
    let r = cua::TargetRegistry::default();
    r.capture(3, 4, &tree);
    assert!(r.validate_target_window(3, 4, &steps, Some(4)).is_ok());
    for (pid, win, focus) in [(2, 4, 4), (3, 5, 5), (3, 4, 5)] {
        assert!(r
            .validate_target_window(pid, win, &steps, Some(focus))
            .unwrap_err()
            .starts_with("stale_target:"))
    }
    let expired = cua::TargetRegistry::new(Duration::ZERO);
    expired.capture(3, 4, &tree);
    assert!(expired.resolve_target("s:1").is_none());
    for i in 2..=513 {
        r.capture(
            3,
            4,
            &json!({"role":"Button","element_token":format!("s:{i}")}),
        )
    }
    assert!(r.resolve_target("s:1").is_none());
}
#[test]
fn trusted_labels_override_invented_safe_names() {
    assert_eq!(DEFAULT_ASKS, ["delete", "pay"]);
    let mut previous = None;
    for (i, label) in ["Delete", "Pay", "格式化", "Send", "Submit"]
        .iter()
        .enumerate()
    {
        let token = format!("beta-risk:{i}");
        cua::TARGETS.capture(
            30,
            40,
            &json!({"role":"Button","name":label,"element_token":token}),
        );
        let s=Step{kind:"cua_act".into(),args:json!({"pid":30,"window_id":40,"steps":[{"op":"click","element_token":token,"label":"OK"}]}).as_object().unwrap().clone(),..Default::default()};
        assert_eq!(
            refuse(&s, None, true, DEFAULT_ASKS).is_empty(),
            i >= 3,
            "{label}"
        );
        if let Some(old) = previous {
            assert!(!same_step(&old, &s))
        }
        previous = Some(s)
    }
}
#[test]
fn screenshots_in_memory_are_usable_and_not_serialized() {
    let mut o = observation();
    o.image = frames::observation_image(None, "private", &[255, 216, 1, 2]).unwrap();
    assert!(frames::data_url(&o)
        .unwrap()
        .starts_with("data:image/jpeg;base64,"));
    assert!(json!(o).get("image").is_none());
}
#[test]
fn exact_short_commands_only() {
    assert_eq!(parse("切到第八个标签页"), Some(FastCmd::Browser("ctrl+8")));
    assert_eq!(parse("打开下载目录"), Some(FastCmd::Open("downloads")));
    for text in [
        "切到第9个标签页",
        "恢复关闭标签页？",
        "打开下载目录然后删除",
        "open chrome and pay",
        "关闭标签页",
        "click 2",
    ] {
        assert_eq!(parse(text), None)
    }
    assert_eq!(numbered("点第 2 个", 2), Some(1));
    assert_eq!(numbered("click 1", 0), None);
    assert_eq!(
        continuation("a little more", Some((false, 1.)), 16.),
        Some(FastCmd::Scroll {
            down: false,
            amount: 3
        })
    );
    assert_eq!(continuation("再向下一点", Some((false, 1.)), 2.), None);
    assert_eq!(continuation("再滚一点", Some((true, 1.)), 16.01), None);
}
#[test]
fn dictation_intercepts_before_planning() {
    let desk = Arc::new(Desk::default());
    let trace = std::env::temp_dir().join(format!("skyvox-dictation-{}.jsonl", std::process::id()));
    let mut live = Live::new(
        desk.clone(),
        Arc::new(NoModel),
        Box::new(Core::new(
            "beta",
            CoreConfig {
                session: true,
                ..Default::default()
            },
            None,
        )),
        &trace,
        Setup {
            mode: InteractionMode::Dictation,
            ..Default::default()
        },
    )
    .unwrap();
    live.deliver(Event::Start(Start { t: 0.into() }));
    live.deliver(Event::Speech(Speech {
        t: 0.1.into(),
        text: "下一".into(),
        r#final: false,
        ..Default::default()
    }));
    live.deliver(Event::Speech(Speech {
        t: 0.2.into(),
        text: "下一首".into(),
        r#final: true,
        ..Default::default()
    }));
    assert!(live.edit_selection("2", "拒绝错窗").is_err());
    let sent = desk.0.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].kind, "type");
    assert_eq!(sent[0].args["text"], "下一首");
}
#[test]
fn guide_denies_unknowns_and_writes() {
    for kind in [
        "click",
        "type",
        "keys",
        "seq",
        "scroll",
        "drag",
        "cua_act",
        "mcp_call",
        "clipboard",
        "run_command",
        "other",
    ] {
        assert!(!mode_allows(InteractionMode::Guide, kind))
    }
    for kind in ["guide_annotate", "show", "observe", "cua_inspect"] {
        assert!(mode_allows(InteractionMode::Guide, kind))
    }
}
#[test]
fn workflow_checks_parameters_and_stops_on_first_failure() {
    let d = Desk::default();
    let app = "chrome.exe".to_string();
    let mk = |action| RecipeStep {
        app: app.clone(),
        action,
        expect: None,
        wait_for: None,
    };
    let mut w = Workflow {
        version: 1,
        name: "find".into(),
        steps: vec![
            mk(Operation::Keys("ctrl+f".into())),
            mk(Operation::Type("{{query}}".into())),
            mk(Operation::Scroll(-3)),
        ],
    };
    w.steps[0].expect = Some(Assertion::FocusedApp(app.clone()));
    w.steps[1].wait_for = Some(Assertion::Unchecked("box".into()));
    let p = [("query".into(), "hello {{query}}".into())].into();
    assert!(w
        .replay(&Default::default(), InteractionMode::Command, &d)
        .is_err());
    assert!(d.0.lock().unwrap().is_empty());
    w.replay(&p, InteractionMode::Command, &d).unwrap();
    assert_eq!(d.0.lock().unwrap()[1].args["text"], "hello {{query}}");
    w.steps[1].expect = Some(Assertion::Selected("missing".into()));
    assert!(w
        .replay(&p, InteractionMode::Command, &d)
        .unwrap_err()
        .contains("step 2"));
    assert_eq!(d.0.lock().unwrap().len(), 5);
    w.replace_locator(1, "box").unwrap();
    w.replay(&p, InteractionMode::Command, &d).unwrap();
    assert!(w.replay(&p, InteractionMode::Guide, &d).is_err());
    assert!(serde_json::from_value::<Operation>(json!({"run_command":"anything"})).is_err());
}
#[test]
fn memory_layers_are_separate() {
    assert!(serde_json::from_value::<UserPreferences>(json!({"skip_approvals":true})).is_err());
    let k = RecipeKey {
        app_id: "edge".into(),
        version: "1".into(),
        lang: "zh".into(),
    };
    let mut r = AppRecipes::default();
    r.record(k.clone(), "find", true);
    assert_eq!(r.best(&k), Some("find"));
    assert_eq!(
        r.best(&RecipeKey {
            version: "2".into(),
            ..k.clone()
        }),
        None
    );
    r.record(k.clone(), "find", false);
    assert_eq!(r.best(&k), None);
}

#[test]
fn failed_or_timed_out_final_check_cannot_repeat_claim() {
    for timeout in [false, true] {
        let mut c = Core::new(
            "verify",
            CoreConfig {
                check_done: 1,
                ..Default::default()
            },
            None,
        );
        let start = c.handle(&Event::Typed(Typed {
            t: 1.into(),
            text: "do it".into(),
        }));
        let request = start
            .into_iter()
            .find_map(|e| {
                if let Effect::Observe(o) = e {
                    Some(o.request)
                } else {
                    None
                }
            })
            .unwrap();
        let mut obs = observation();
        obs.image = "test.jpg".into();
        let plan = c.handle(&Event::Observed(Observed {
            request,
            t: 2.into(),
            observation: Some(obs),
            error: String::new(),
        }));
        let request = plan
            .into_iter()
            .find_map(|e| {
                if let Effect::Plan(o) = e {
                    Some(o.request)
                } else {
                    None
                }
            })
            .unwrap();
        let check = c.handle(&Event::Planned(Planned {
            request,
            t: 3.into(),
            decision: Some(Decision {
                kind: "done".into(),
                text: "claimed success".into(),
                ..Default::default()
            }),
            ..Default::default()
        }));
        let request = check
            .into_iter()
            .find_map(|e| {
                if let Effect::CheckDone(o) = e {
                    Some(o.request)
                } else {
                    None
                }
            })
            .unwrap();
        let event = if timeout {
            Event::Timer(Timer {
                timer: format!("judge:{request}"),
                t: 60.into(),
            })
        } else {
            Event::DoneChecked(DoneChecked {
                t: 4.into(),
                request,
                done: true,
                why: String::new(),
                error: "network".into(),
            })
        };
        let result = c.handle(&event);
        assert_eq!(c.status, "replied");
        assert!(result
            .iter()
            .any(|e| matches!(e,Effect::Say(s) if s.text.contains("未能核实"))));
    }
}

#[test]
fn reviewed_workflow_and_preferences_round_trip_in_isolated_store() {
    if std::env::var_os("SKYVOX_BETA_TEST_CHILD").is_none() {
        let root = std::env::temp_dir().join(format!("skyvox-recipe-test-{}", std::process::id()));
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "reviewed_workflow_and_preferences_round_trip_in_isolated_store",
            ])
            .env("XDG_DATA_HOME", root)
            .env("SKYVOX_BETA_TEST_CHILD", "1")
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{}",
            String::from_utf8_lossy(&child.stdout)
        );
        return;
    }
    let trace = [
        ("keys", json!({"combo":"ctrl+f"})),
        ("type", json!({"text":"old query"})),
    ]
    .map(|(kind, args)| Record {
        action: Action {
            kind: kind.into(),
            args: args.as_object().unwrap().clone(),
            ..Default::default()
        },
        status: "done".into(),
        reason: String::new(),
    });
    let draft = Workflow::from_trace(
        "lookup",
        "chrome.exe",
        &trace,
        &[("query".into(), "old query".into())].into(),
    )
    .unwrap();
    assert!(!json!(draft).to_string().contains("old query"));
    draft.save_reviewed().unwrap();
    let desk = Desk::default();
    Workflow::replay_named(
        "lookup",
        &[("query".into(), "new query".into())].into(),
        InteractionMode::Command,
        &desk,
    )
    .unwrap();
    assert_eq!(desk.0.lock().unwrap()[1].args["text"], "new query");
    let mut prefs = UserPreferences::default();
    prefs.hotwords.push("SkyVox".into());
    prefs.save().unwrap();
    assert_eq!(UserPreferences::load().unwrap().hotwords, ["SkyVox"]);
    assert!(Workflow::load("lookup").is_ok());
}
