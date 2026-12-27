use kalino_base::protocol::*;
use kalino_desktop::{
    background_session::{BackgroundJobSpec, JobState},
    drive::{Desktop, Outcome, Trouble},
};
use kalino_engine::{
    live::{Live, Setup},
    machine::{Core, CoreConfig},
};
use kalino_planner::brief::{Call, Failed, Planner, TextPlanReply, TextPlanRequest};
use std::{
    fs,
    sync::{
        atomic::{AtomicU64, Ordering::SeqCst},
        Arc, Mutex,
    },
};

#[derive(Default)]
struct Editor {
    focus: Mutex<String>,
    revision: AtomicU64,
    writes: Mutex<Vec<String>>,
    pictures: AtomicU64,
    text_calls: AtomicU64,
    efforts: Mutex<Vec<(String, String)>>,
    feedback: Mutex<Vec<serde_json::Value>>,
    cancelled: Mutex<Vec<String>>,
}
impl Desktop for Editor {
    fn feedback(&self, payload: serde_json::Value) {
        self.feedback.lock().unwrap().push(payload);
    }
    fn observe(&self, _: &str, _: f64) -> Result<Observation, Trouble> {
        self.pictures.fetch_add(1, SeqCst);
        panic!("unexpected screenshot")
    }
    fn focused_id(&self) -> Result<String, Trouble> {
        Ok(self.focus.lock().unwrap().clone())
    }
    fn execute(&self, a: &Action, _: bool) -> Result<Outcome, Trouble> {
        assert_eq!(a.kind, "type");
        assert_eq!(a.window, "editor");
        self.writes
            .lock()
            .unwrap()
            .push(a.args["text"].as_str().unwrap().into());
        Ok(("done".into(), String::new()))
    }
    fn serves(&self, _: &str) -> bool {
        false
    }
}
impl Planner for Editor {
    fn cancel(&self, id: &str) {
        self.cancelled.lock().unwrap().push(id.into());
    }
    fn plan(&self, _: &Plan) -> Result<Decision, Failed> {
        panic!("visual planner")
    }
    fn calls(&self) -> Vec<Call> {
        vec![]
    }
    fn plan_text(&self, r: &TextPlanRequest) -> Result<TextPlanReply, Failed> {
        self.efforts.lock().unwrap().push((r.prompt.clone(), r.effort.clone()));
        if r.system.contains("main assistant") {
            self.text_calls.fetch_add(1, SeqCst);
            return Ok(TextPlanReply { text:r#"{"delegate":true}"#.into(), ..Default::default() });
        }
        if r.selection.is_empty() {
            self.text_calls.fetch_add(1, SeqCst);
            if r.prompt == "慢任务" {
                let start = std::time::Instant::now();
                while self.cancelled.lock().unwrap().is_empty() && start.elapsed().as_secs()<2 {
                    std::thread::sleep(std::time::Duration::from_millis(2));
                }
            }
            return Ok(TextPlanReply { text:format!("answer:{}",r.prompt), ..Default::default() });
        }
        assert_eq!(r.selection, "private original");
        self.text_calls.fetch_add(1, SeqCst);
        match r.prompt.as_str() {
            "focus" => *self.focus.lock().unwrap() = "chat".into(),
            "edit" => {
                self.revision.fetch_add(1, SeqCst);
            }
            _ => {}
        }
        Ok(TextPlanReply {
            text: "private rewrite".into(),
            ..Default::default()
        })
    }
}
fn setup(mode: InteractionMode) -> (Live, Arc<Editor>) {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let e = Arc::new(Editor::default());
    *e.focus.lock().unwrap() = "editor".into();
    let trace = std::env::temp_dir().join(format!(
        "skyvox-bg-test-{}-{}.jsonl",
        std::process::id(),
        NEXT.fetch_add(1, SeqCst)
    ));
    let mut live = Live::new(
        e.clone(),
        e.clone(),
        Box::new(Core::new(
            "bg",
            CoreConfig {
                session: true,
                ..Default::default()
            },
            None,
        )),
        &trace,
        Setup {
            mode,
            ..Default::default()
        },
    )
    .unwrap();
    live.deliver(Event::Start(Start { t: 0.into() }));
    (live, e)
}
#[test]
fn zero_image_rewrite_or_draft() {
    for prompt in ["rewrite", "focus", "edit"] {
        let (live, e) = setup(InteractionMode::Dictation);
        let reply = live
            .edit_selection_with_planner(
                "editor",
                0,
                || e.revision.load(SeqCst),
                &TextPlanRequest {
                    selection: "private original".into(),
                    prompt: prompt.into(),
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(e.text_calls.load(SeqCst), 1);
        assert_eq!(e.pictures.load(SeqCst), 0);
        assert_eq!(reply.metrics.image_bytes, 0);
        assert_eq!(reply.metrics.history_image_bytes, 0);
        assert_eq!(reply.metrics.image_count, 0);
        assert_eq!(reply.receipt.planner_calls, 1);
        assert_eq!(live.last_receipt(), reply.receipt);
        assert!(!serde_json::to_string(&reply.receipt)
            .unwrap()
            .contains("private"));
        if prompt == "rewrite" {
            assert_eq!(reply.draft, None);
            assert_eq!(*e.writes.lock().unwrap(), ["private rewrite"]);
            assert_eq!(reply.receipt.write_attempts, 1);
        } else {
            assert_eq!(reply.draft.as_deref(), Some("private rewrite"));
            assert_eq!(reply.receipt.write_attempts, 0);
            assert!(e.writes.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn background_input_to_result_and_real_stop_event() {
    let (mut live, e) = setup(InteractionMode::Command);
    let result = live.run("后台帮我写周报", 3., &[], 0., None);
    assert!(result.says.iter().any(|s| s.contains("answer:写周报")), "{:?}", result.says);
    assert_eq!(e.text_calls.load(SeqCst),1);
    assert_eq!(e.pictures.load(SeqCst),0);
    let events = e.feedback.lock().unwrap();
    let updates:Vec<_> = events.iter().filter_map(|v| v["bg_jobs"].as_array()).map(Vec::len).collect();
    assert_eq!(updates,[1,0]);
    drop(events);

    let (mut live, e) = setup(InteractionMode::Command);
    live.deliver(Event::Speech(Speech{t:0.into(),text:"后台帮我慢任务".into(),lull:true,r#final:false}));
    assert!(live.bg_list().is_empty());
    live.deliver(Event::Speech(Speech{t:0.into(),text:"后台帮我慢任务".into(),lull:false,r#final:true}));
    let id = live.bg_list()[0].id.clone();
    live.s.inbox(&serde_json::json!({"kind":"bg_jobs_stop","all":true}));
    let result = live.run("", 3., &[], 0., None);
    assert_eq!(live.bg_status(&id).unwrap().state,JobState::Cancelled);
    assert!(e.cancelled.lock().unwrap().contains(&id));
    assert!(!result.says.iter().any(|s| s.contains("answer:")));
    assert_eq!(e.pictures.load(SeqCst),0);
    assert!(e.writes.lock().unwrap().is_empty());
}

#[test]
fn natural_speech_routes_to_a_pinned_model_and_stops_one_job() {
    let (mut live, primary) = setup(InteractionMode::Command);
    let second = Arc::new(Editor::default());
    live.s.use_background_planner(Some(second.clone()), "secondary");
    live.s.use_background_reasoning(Some("xhigh"));
    let speech = |text:&str, done| Event::Speech(Speech { t:0.into(), text:text.into(), lull:!done, r#final:done });
    live.deliver(speech("帮我写一份周报", false));
    assert!(live.bg_list().is_empty());
    live.deliver(speech("帮我写一份周报", true));
    live.s.use_background_reasoning(Some("off"));
    live.deliver(speech("后台帮我慢任务", true));
    live.s.use_background_planner(None, "");
    live.s.use_background_reasoning(None);
    live.deliver(speech("取消后台任务二号", true));
    live.deliver(speech("写一首诗，你自己在后台弄就行，别打扰我。", true));
    let result = live.run("", 2., &[], 0., None);
    assert!(result.says.iter().any(|s|s.contains("#1") && s.contains("secondary") && s.contains("answer:帮我写一份周报")), "{:?}",result.says);
    assert!(result.says.iter().any(|s|s.contains("#3") && s.contains("answer:写一首诗")), "{:?}",result.says);
    assert!(!result.says.iter().any(|s|s.contains("answer:慢任务")));
    assert_eq!(primary.text_calls.load(SeqCst),2);
    assert!(primary.efforts.lock().unwrap().iter().all(|(_,r)| r == "low"));
    assert!(second.efforts.lock().unwrap().contains(&("帮我写一份周报".into(), "xhigh".into())));
    assert_eq!(primary.pictures.load(SeqCst),0);
    assert_eq!(second.cancelled.lock().unwrap().len(),1);
    assert_eq!(live.bg_list().iter().filter(|j|j.state==JobState::Completed).count(),2);
}

#[test]
fn following_the_main_model_still_allows_a_separate_effort() {
    let (mut live, main) = setup(InteractionMode::Command);
    live.s.use_background_reasoning(Some("medium"));
    let result = live.run("帮我写一份周报", 3., &[], 0., None);
    assert!(result.says.iter().any(|s|s.contains("answer:帮我写一份周报")));
    assert_eq!(main.efforts.lock().unwrap().iter().map(|(_,r)|r.as_str()).collect::<Vec<_>>(), ["low","medium"]);
}

#[test]
fn new_voice_menu_routes_an_ordinary_utterance_once() {
    let (mut live, primary) = setup(InteractionMode::Command);
    let second = Arc::new(Editor::default());
    live.s.use_background_planner(Some(second.clone()), "voice-only");
    live.s.inbox(&serde_json::json!({"kind":"bg_voice"}));
    let result = live.run("", 3., &[], 0., Some(Box::new(|begin|{
        let mut speech=begin();
        (speech.heard)("拟三个",false,true);
        (speech.heard)("拟三个标题",true,false);
        (speech.done)(Default::default());
        Ok(())
    })));
    let events = primary.feedback.lock().unwrap();
    assert_eq!(events.iter().filter_map(|v|v["bg_voice"].as_bool()).collect::<Vec<_>>(), [true,false]);
    assert!(result.says.iter().any(|s|s.contains("voice-only") && s.contains("answer:拟三个标题")), "{:?}",result.says);
    assert_eq!(second.text_calls.load(SeqCst),1);
    assert_eq!(primary.text_calls.load(SeqCst),0);
    assert_eq!(primary.pictures.load(SeqCst),0);
}

#[test]
fn guide_and_dictation_never_delegate_or_fall_back() {
    let (mut live, e) = setup(InteractionMode::Command);
    live.set_initial_ui_mode(InteractionMode::Guide);
    live.deliver(Event::Typed(Typed{t:0.into(),text:"后台帮我写周报".into()}));
    assert!(live.bg_list().is_empty());
    live.s.inbox(&serde_json::json!({"kind":"interaction_mode","mode":"dictation"}));
    live.s.inbox(&serde_json::json!({"kind":"typed","text":"后台帮我写周报"}));
    live.run("", 2., &[], 0., None);
    assert_eq!(live.s.mode(),InteractionMode::Dictation);
    assert_eq!(*e.writes.lock().unwrap(),["后台帮我写周报"]);
    assert!(live.bg_list().is_empty());
    assert_eq!(e.pictures.load(SeqCst),0);
}
#[test]
fn background_artifacts_and_cancellation() {
    let (mut live, e) = setup(InteractionMode::Command);
    let h = live.bg_start(BackgroundJobSpec::Workspace).unwrap();
    assert_eq!(live.bg_status(&h.id).unwrap().state, JobState::Running);
    let dest = std::env::temp_dir().join(&h.id);
    fs::create_dir(&dest).unwrap();
    fs::write(h.work_dir.join("result.txt"), "private output").unwrap();
    let status = live.bg_status(&h.id).unwrap().json();
    assert_eq!(status["artifacts"][0], "result.txt");
    assert!(!status.to_string().contains("private output"));
    assert!(live.bg_handoff(&h.id, &dest.join("..")).is_err());
    assert!(live.bg_handoff("../invalid", &dest).is_err());
    let paths = live.bg_handoff(&h.id, &dest).unwrap();
    fs::write(h.work_dir.join("result.txt"), "new").unwrap();
    assert!(live.bg_handoff(&h.id, &dest).is_err());
    assert_eq!(fs::read_to_string(&paths[0]).unwrap(), "private output");
    live.bg_cancel(&h.id).unwrap();
    let next = live.bg_start(BackgroundJobSpec::Workspace).unwrap();
    live.stop();
    assert_eq!(live.bg_status(&next.id).unwrap().state, JobState::Cancelled);
    assert!(live
        .bg_list()
        .iter()
        .all(|j| j.state == JobState::Cancelled));
    assert!(e.writes.lock().unwrap().is_empty());
}
#[test]
fn safety_before_launch() {
    let (guide, _) = setup(InteractionMode::Guide);
    assert_eq!(
        guide.bg_start(BackgroundJobSpec::Workspace).unwrap_err(),
        "interaction_mode_read_only"
    );
    assert!(guide.bg_list().is_empty());
    let (live, _) = setup(InteractionMode::Command);
    for arg in [
        "Remove-Item secret",
        "del /s secret",
        "付款",
        "format Z:",
        "shutdown /s",
    ] {
        let spec = BackgroundJobSpec::IsolatedDesktop {
            program: "editor.exe".into(),
            args: vec![arg.into()],
        };
        assert_eq!(
            live.bg_start(spec).unwrap_err(),
            "approval_required",
            "{arg}"
        );
    }
    assert!(live.bg_list().is_empty());
    assert_eq!(kalino_judge::safety::DEFAULT_ASKS, ["delete", "pay"]);
}
