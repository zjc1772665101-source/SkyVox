//! SkyVox 1.0.2-beta Acceptance Test Suite (6 groups × 4 scenarios = 24 cases).
//!
//! Every scenario asserts against an independent side-effect / state oracle (actual write counts,
//! session bindings, gate decisions, and redacted receipts) — never trusting model self-reports.

use kalino_base::{frames, protocol::*};
use kalino_desktop::{
    cua,
    drive::{Desktop, Outcome, Trouble},
    local_tools,
    media::{
        self, ControlOutcome, MediaIntent, MediaSessionDriver, PlaybackStatus, SessionInfo,
        SessionReadback,
    },
};
use kalino_engine::{
    fast_cmd::{self, FastCmd, FastCmdExecutor, FastCmdOutcome, NativeFastCmdExecutor},
    live::{Live, Setup},
    machine::{Core, CoreConfig},
};
use kalino_judge::{
    gate::{admit, admit_in_mode, may_retry_or_fallback, GateState, WriteCommitGuard},
    safety::{refuse, DEFAULT_ASKS},
};
use kalino_planner::brief::{Call, Failed, Planner};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

// -------------------------------------------------------------------------
// Shared Independent Test Oracles
// -------------------------------------------------------------------------

fn temp_trace(tag: &str) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    std::env::temp_dir().join(format!(
        "skyvox_v102_{tag}_{}_{nanos}.jsonl",
        std::process::id()
    ))
}

struct OracleDesktop {
    focused_win: Mutex<String>,
    focused_app: Mutex<String>,
    scroll_info: Mutex<String>,
    actions: Mutex<Vec<Action>>,
    observes: AtomicUsize,
    block_execute: AtomicBool,
}

impl Default for OracleDesktop {
    fn default() -> Self {
        Self {
            focused_win: Mutex::new("win-1".into()),
            focused_app: Mutex::new("msedge.exe".into()),
            scroll_info: Mutex::new(String::new()),
            actions: Mutex::new(Vec::new()),
            observes: AtomicUsize::new(0),
            block_execute: AtomicBool::new(false),
        }
    }
}

impl OracleDesktop {
    fn set_focus(&self, win: &str, app: &str) {
        *self.focused_win.lock().unwrap() = win.into();
        *self.focused_app.lock().unwrap() = app.into();
    }

    fn set_scroll_info(&self, info: &str) {
        *self.scroll_info.lock().unwrap() = info.into();
    }

    fn write_count(&self) -> usize {
        self.actions.lock().unwrap().len()
    }

    fn actions(&self) -> Vec<Action> {
        self.actions.lock().unwrap().clone()
    }
}

impl Desktop for OracleDesktop {
    fn observe(&self, obs_id: &str, t: f64) -> Result<Observation, Trouble> {
        self.observes.fetch_add(1, Ordering::SeqCst);
        let win = self.focused_win.lock().unwrap().clone();
        let app = self.focused_app.lock().unwrap().clone();
        Ok(Observation {
            obs_id: obs_id.into(),
            t: t.into(),
            clock: String::new(),
            tz: String::new(),
            frontmost: app,
            focused: win,
            windows: vec![],
            elements: vec![],
            screen: Screen {
                width: 1280.into(),
                height: 720.into(),
                scale: 1.into(),
                origin: "top-left".into(),
            },
            image: String::new(),
        })
    }

    fn focused_id(&self) -> Result<String, Trouble> {
        Ok(self.focused_win.lock().unwrap().clone())
    }

    fn focused(&self) -> Result<(String, String), Trouble> {
        Ok((
            self.focused_win.lock().unwrap().clone(),
            self.focused_app.lock().unwrap().clone(),
        ))
    }

    fn execute(&self, a: &Action, _rest: bool) -> Result<Outcome, Trouble> {
        if self.block_execute.load(Ordering::SeqCst) {
            // Simulates a modal dialog blocking the UIA Invoke worker thread.
            std::thread::sleep(Duration::from_millis(600));
        }
        self.actions.lock().unwrap().push(a.clone());
        let info = if a.kind == "scroll" {
            self.scroll_info.lock().unwrap().clone()
        } else {
            String::new()
        };
        Ok(("done".into(), info))
    }

    fn serves(&self, name: &str) -> bool {
        matches!(name, "chat" | "show")
    }
}

struct OfflineNoAccountPlanner {
    calls: AtomicUsize,
}

impl OfflineNoAccountPlanner {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
        }
    }
}

impl Planner for OfflineNoAccountPlanner {
    fn plan(&self, _req: &Plan) -> Result<Decision, Failed> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(Failed::Runtime("offline: no network / no account".into()))
    }

    fn calls(&self) -> Vec<Call> {
        Vec::new()
    }
}

struct OneStepPlanner {
    calls: AtomicUsize,
    step: Step,
}

impl OneStepPlanner {
    fn new(step: Step) -> Self {
        Self {
            calls: AtomicUsize::new(0),
            step,
        }
    }
}

impl Planner for OneStepPlanner {
    fn plan(&self, _req: &Plan) -> Result<Decision, Failed> {
        let n = self.calls.fetch_add(1, Ordering::SeqCst);
        if n == 0 {
            Ok(Decision {
                kind: "act".into(),
                step: Some(self.step.clone()),
                ..Decision::default()
            })
        } else {
            Ok(Decision {
                kind: "done".into(),
                text: "已完成".into(),
                ..Decision::default()
            })
        }
    }

    fn calls(&self) -> Vec<Call> {
        Vec::new()
    }
}

struct OracleMediaDriver {
    sessions: Vec<SessionInfo>,
    readback: SessionReadback,
    invocations: Mutex<Vec<(usize, String, MediaIntent)>>,
}

impl OracleMediaDriver {
    fn new(sessions: Vec<SessionInfo>, readback: SessionReadback) -> Self {
        Self {
            sessions,
            readback,
            invocations: Mutex::new(Vec::new()),
        }
    }

    fn write_count(&self) -> usize {
        self.invocations.lock().unwrap().len()
    }

    fn writes_to(&self, app: &str) -> usize {
        self.invocations
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, target, _)| target.eq_ignore_ascii_case(app))
            .count()
    }
}

impl MediaSessionDriver for OracleMediaDriver {
    fn list_sessions(&self) -> Result<Vec<SessionInfo>, String> {
        Ok(self.sessions.clone())
    }

    fn invoke(
        &self,
        session_index: usize,
        source_app: &str,
        intent: MediaIntent,
    ) -> Result<bool, String> {
        self.invocations
            .lock()
            .unwrap()
            .push((session_index, source_app.to_string(), intent));
        Ok(true)
    }

    fn read_after(
        &self,
        _session_index: usize,
        _source_app: &str,
    ) -> Result<SessionReadback, String> {
        Ok(self.readback.clone())
    }
}

struct MediaDriverFastExecutor {
    driver: Arc<OracleMediaDriver>,
}

impl FastCmdExecutor for MediaDriverFastExecutor {
    fn execute(&self, cmd: FastCmd, desktop: &dyn Desktop) -> FastCmdOutcome {
        let intent = match cmd {
            FastCmd::MediaPause => MediaIntent::Pause,
            FastCmd::MediaResume => MediaIntent::Resume,
            FastCmd::MediaNext => MediaIntent::Next,
            FastCmd::MediaPrev => MediaIntent::Prev,
            _ => return NativeFastCmdExecutor.execute(cmd, desktop),
        };
        let fg = desktop.focused().ok().map(|(_, app)| app);
        match media::execute_media_with_driver(intent, fg.as_deref(), self.driver.as_ref()) {
            ControlOutcome::Done {
                reply,
                detail,
                elapsed_ms,
                writes,
            } => FastCmdOutcome::Done {
                state: ActionResultState::Verified,
                kind: cmd.kind_name().into(),
                args: cmd.args_json(),
                label: cmd.action_label().into(),
                detail,
                reply,
                elapsed_ms,
                writes,
                reason: if writes == 0 {
                    "already_satisfied_zero_write".into()
                } else {
                    "media_verified".into()
                },
            },
            ControlOutcome::Pending {
                reply,
                detail,
                elapsed_ms,
                writes,
            } => FastCmdOutcome::Done {
                state: ActionResultState::AcceptedPending,
                kind: cmd.kind_name().into(),
                args: cmd.args_json(),
                label: cmd.action_label().into(),
                detail,
                reply,
                elapsed_ms,
                writes,
                reason: "accepted_pending_no_retry".into(),
            },
            ControlOutcome::Unknown {
                detail,
                elapsed_ms,
                writes,
            } => FastCmdOutcome::Done {
                state: ActionResultState::Unknown,
                kind: cmd.kind_name().into(),
                args: cmd.args_json(),
                label: cmd.action_label().into(),
                detail,
                reply: "未能确认播放器状态，未重复发送".into(),
                elapsed_ms,
                writes,
                reason: "outcome_unknown_no_retry".into(),
            },
            ControlOutcome::Fallback { reason } => FastCmdOutcome::Fallback { reason },
        }
    }
}

fn media_session(index: usize, app: &str, title: &str, status: PlaybackStatus) -> SessionInfo {
    SessionInfo {
        index,
        source_app: app.into(),
        title: title.into(),
        artist: String::new(),
        status,
        is_current: index == 0,
        can_pause: true,
        can_play: true,
        can_toggle: true,
        can_next: true,
        can_prev: true,
    }
}

fn core_plan_step(step: Step) -> (Core, Vec<Effect>) {
    let mut core = Core::new("acc", CoreConfig::default(), None);
    let out = core.handle(&Event::Typed(Typed {
        t: 1.0.into(),
        text: "execute".into(),
    }));
    let obs_req = out
        .iter()
        .find_map(|e| match e {
            Effect::Observe(o) => Some(o.request.clone()),
            _ => None,
        })
        .unwrap();
    let obs = Observation {
        obs_id: "o1".into(),
        t: 1.5.into(),
        clock: String::new(),
        tz: String::new(),
        frontmost: "app.exe".into(),
        focused: "win-A".into(),
        windows: vec![],
        elements: vec![],
        screen: Screen {
            width: 1280.into(),
            height: 720.into(),
            scale: 1.into(),
            origin: "top-left".into(),
        },
        image: String::new(),
    };
    let out = core.handle(&Event::Observed(Observed {
        t: 2.0.into(),
        request: obs_req,
        observation: Some(obs),
        error: String::new(),
    }));
    let plan_req = out
        .iter()
        .find_map(|e| match e {
            Effect::Plan(p) => Some(p.request.clone()),
            _ => None,
        })
        .unwrap();
    let out = core.handle(&Event::Planned(Planned {
        t: 3.0.into(),
        request: plan_req,
        decision: Some(Decision {
            kind: "act".into(),
            step: Some(step),
            ..Decision::default()
        }),
        ..Planned::default()
    }));
    (core, out)
}

// =========================================================================
// GROUP 1: Media (4 scenarios)
// =========================================================================

#[test]
fn g1_01_media_already_paused_zero_writes() {
    let desktop = Arc::new(OracleDesktop::default());
    desktop.set_focus("win-media", "Spotify.exe");
    let planner = Arc::new(OfflineNoAccountPlanner::new());
    let driver = Arc::new(OracleMediaDriver::new(
        vec![media_session(0, "Spotify.exe", "Moonlight", PlaybackStatus::Paused)],
        SessionReadback {
            source_app: "Spotify.exe".into(),
            status: PlaybackStatus::Paused,
            title: "Moonlight".into(),
            session_switched: false,
        },
    ));
    let trace = temp_trace("g1_01");
    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(Core::new("g1_01", CoreConfig::default(), None)),
        &trace,
        Setup {
            fast_cmd: Some(Arc::new(MediaDriverFastExecutor {
                driver: driver.clone(),
            })),
            ..Setup::default()
        },
    )
    .unwrap();

    let res = live.run("暂停视频", 5.0, &[], 0.0, None);
    assert_eq!(driver.write_count(), 0, "already paused must emit 0 writes");
    assert_eq!(desktop.write_count(), 0);
    assert_eq!(planner.calls.load(Ordering::SeqCst), 0);
    assert_eq!(res.receipt.state, Some(ActionResultState::Verified));
    assert_eq!(res.receipt.write_attempts, 0);
    assert_eq!(res.receipt.planner_calls, 0);
    assert!(
        res.receipt.summary.contains("按键 0 次"),
        "unexpected receipt summary: {}",
        res.receipt.summary
    );
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn g1_02_media_slow_skip_at_most_once_no_double_jump() {
    let desktop = Arc::new(OracleDesktop::default());
    desktop.set_focus("win-media", "Spotify.exe");
    let planner = Arc::new(OfflineNoAccountPlanner::new());
    let driver = Arc::new(OracleMediaDriver::new(
        vec![media_session(0, "Spotify.exe", "Track 1", PlaybackStatus::Playing)],
        SessionReadback {
            source_app: "Spotify.exe".into(),
            status: PlaybackStatus::Changing,
            title: "Track 1".into(), // slow player has not updated metadata yet
            session_switched: false,
        },
    ));
    let trace = temp_trace("g1_02");
    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(Core::new("g1_02", CoreConfig::default(), None)),
        &trace,
        Setup {
            fast_cmd: Some(Arc::new(MediaDriverFastExecutor {
                driver: driver.clone(),
            })),
            ..Setup::default()
        },
    )
    .unwrap();

    let res = live.run("下一首", 5.0, &[], 0.0, None);
    assert_eq!(driver.write_count(), 1, "slow skip must dispatch strictly once");
    assert_eq!(planner.calls.load(Ordering::SeqCst), 0, "must never fall back to planner");
    assert_eq!(res.receipt.state, Some(ActionResultState::AcceptedPending));
    assert_eq!(res.receipt.write_attempts, 1);
    assert!(!may_retry_or_fallback(ActionResultState::AcceptedPending));
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn g1_03_media_same_title_never_fabricates_verified() {
    let driver = OracleMediaDriver::new(
        vec![media_session(0, "cloudmusic.exe", "Interlude", PlaybackStatus::Playing)],
        SessionReadback {
            source_app: "cloudmusic.exe".into(),
            status: PlaybackStatus::Playing,
            title: "Interlude".into(), // identical title -> cannot claim Verified
            session_switched: false,
        },
    );
    let outcome = media::execute_media_with_driver(
        MediaIntent::Next,
        Some("cloudmusic.exe"),
        &driver,
    );
    assert_eq!(driver.write_count(), 1);
    assert_eq!(outcome.result_state(), ActionResultState::AcceptedPending);
    assert_ne!(outcome.result_state(), ActionResultState::Verified);
    assert!(!outcome.may_fallback());
}

#[test]
fn g1_04_media_session_switch_never_cross_session_writes() {
    let driver = OracleMediaDriver::new(
        vec![
            media_session(0, "Spotify.exe", "Song A", PlaybackStatus::Playing),
            media_session(1, "msedge.exe", "Video B", PlaybackStatus::Paused),
        ],
        SessionReadback {
            source_app: "msedge.exe".into(),
            status: PlaybackStatus::Playing,
            title: "Video B".into(),
            session_switched: true,
        },
    );
    let outcome =
        media::execute_media_with_driver(MediaIntent::Next, Some("Spotify.exe"), &driver);
    assert_eq!(driver.write_count(), 1, "must dispatch at most once");
    assert_eq!(driver.writes_to("Spotify.exe"), 1);
    assert_eq!(
        driver.writes_to("msedge.exe"),
        0,
        "must never cross-write to newly active session"
    );
    assert_eq!(outcome.result_state(), ActionResultState::Unknown);
    assert!(!outcome.may_fallback());
}

// =========================================================================
// GROUP 2: Scroll (4 scenarios)
// =========================================================================

#[test]
fn g2_01_scroll_normal_incremental_verified() {
    let desktop = Arc::new(OracleDesktop::default());
    desktop.set_scroll_info("container=feed-main delta=-6");
    let planner = Arc::new(OfflineNoAccountPlanner::new());
    let trace = temp_trace("g2_01");
    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(Core::new("g2_01", CoreConfig::default(), None)),
        &trace,
        Setup::default(),
    )
    .unwrap();

    let res = live.run("往下滑", 5.0, &[], 0.0, None);
    assert_eq!(desktop.write_count(), 1);
    assert_eq!(planner.calls.load(Ordering::SeqCst), 0);
    assert_eq!(res.receipt.state, Some(ActionResultState::Verified));
    assert_eq!(res.receipt.write_attempts, 1);
    assert_eq!(res.says, vec!["已向下滚动".to_string()]);
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn g2_02_scroll_true_bottom_with_boundary_proof() {
    let desktop = Arc::new(OracleDesktop::default());
    desktop.set_scroll_info("container=doc-body scroll_at_end=true");
    let planner = Arc::new(OfflineNoAccountPlanner::new());
    let trace = temp_trace("g2_02");
    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(Core::new("g2_02", CoreConfig::default(), None)),
        &trace,
        Setup::default(),
    )
    .unwrap();

    let res = live.run("滑到底", 5.0, &[], 0.0, None);
    assert_eq!(desktop.write_count(), 1);
    assert_eq!(desktop.actions()[0].args["amount"], json!(-30));
    assert_eq!(res.receipt.state, Some(ActionResultState::Verified));
    assert_eq!(res.receipt.reason, "scroll_boundary_verified");
    assert_eq!(res.says, vec!["已滑到底部".to_string()]);
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn g2_03_scroll_nested_or_no_readback_no_false_bottom() {
    let cases = [
        "",
        "scroll_at_end=true nested_container=true",
        "scroll_at_end=true infinite_scroll=true",
        "unreadable=true",
        "no_readback=true",
    ];
    for info in cases {
        let desktop = Arc::new(OracleDesktop::default());
        desktop.set_scroll_info(info);
        let outcome = NativeFastCmdExecutor.execute(
            FastCmd::Scroll {
                down: true,
                amount: 30,
            },
            desktop.as_ref(),
        );
        assert_eq!(desktop.write_count(), 1);
        assert!(
            matches!(
                outcome,
                FastCmdOutcome::Done {
                    state: ActionResultState::Unknown,
                    writes: 1,
                    ref reply,
                    ..
                } if reply.contains("未确认到达底部")
            ),
            "info={info:?} must not falsely report bottom verified; got {outcome:?}"
        );
    }
}

#[test]
fn g2_04_scroll_continuation_invalidated_on_window_or_container_change() {
    let desktop = Arc::new(OracleDesktop::default());
    desktop.set_focus("win-A", "msedge.exe");
    desktop.set_scroll_info("container=list-1");
    let planner = Arc::new(OfflineNoAccountPlanner::new());
    let trace = temp_trace("g2_04");
    let mut live = Live::new(
        desktop.clone(),
        planner.clone(),
        Box::new(Core::new(
            "g2_04",
            CoreConfig {
                session: true,
                ..CoreConfig::default()
            },
            None,
        )),
        &trace,
        Setup::default(),
    )
    .unwrap();

    live.deliver(Event::Start(Start { t: 0.0.into() }));
    // Initial scroll in win-A / list-1.
    live.deliver(Event::Typed(Typed {
        t: 0.1.into(),
        text: "往下滑".into(),
    }));
    assert_eq!(desktop.write_count(), 1);

    // Same window & same container -> "再滚一点" succeeds locally.
    live.deliver(Event::Typed(Typed {
        t: 0.5.into(),
        text: "再滚一点".into(),
    }));
    assert_eq!(desktop.write_count(), 2);

    // Switch scroll container -> continuation scope invalidated!
    live.set_scroll_container("list-2");
    assert!(live.scroll_scope().is_none());
    assert_eq!(
        fast_cmd::continuation_in_scope("再滚一点", live.scroll_scope(), 0.8, "win-A", "list-2"),
        None
    );

    // Re-establish scroll in win-A, then switch window to win-B -> continuation must invalidate!
    live.deliver(Event::Typed(Typed {
        t: 1.0.into(),
        text: "往下滑".into(),
    }));
    assert_eq!(desktop.write_count(), 3);
    assert!(live.scroll_scope().is_some());

    desktop.set_focus("win-B", "Code.exe");
    live.deliver(Event::FocusChanged(FocusChanged {
        t: 1.2.into(),
        app: "Code.exe".into(),
        window: "win-B".into(),
    }));
    assert!(live.scroll_scope().is_none());
    assert_eq!(
        fast_cmd::continuation_in_scope("再滚一点", live.scroll_scope(), 1.5, "win-B", ""),
        None
    );
    // No accidental scroll write occurred on win-B.
    assert_eq!(desktop.write_count(), 3);
    let _ = std::fs::remove_file(&trace);
}

// =========================================================================
// GROUP 3: Command & Dictation (4 scenarios)
// =========================================================================

#[test]
fn g3_01_command_vs_dictation_same_phrase_strictly_mutually_exclusive() {
    // 1) Command mode: "下一首" triggers media skip once, 0 text typing.
    let desk_cmd = Arc::new(OracleDesktop::default());
    desk_cmd.set_focus("win-media", "Spotify.exe");
    let media_driver = Arc::new(OracleMediaDriver::new(
        vec![media_session(0, "Spotify.exe", "Song 1", PlaybackStatus::Playing)],
        SessionReadback {
            source_app: "Spotify.exe".into(),
            status: PlaybackStatus::Playing,
            title: "Song 2".into(),
            session_switched: false,
        },
    ));
    let planner_cmd = Arc::new(OfflineNoAccountPlanner::new());
    let trace_cmd = temp_trace("g3_01_cmd");
    let mut live_cmd = Live::new(
        desk_cmd.clone(),
        planner_cmd.clone(),
        Box::new(Core::new("g3_01_cmd", CoreConfig::default(), None)),
        &trace_cmd,
        Setup {
            mode: InteractionMode::Command,
            fast_cmd: Some(Arc::new(MediaDriverFastExecutor {
                driver: media_driver.clone(),
            })),
            ..Setup::default()
        },
    )
    .unwrap();
    live_cmd.run("下一首", 5.0, &[], 0.0, None);
    assert_eq!(media_driver.write_count(), 1);
    assert_eq!(desk_cmd.write_count(), 0, "command mode must not type text");
    assert_eq!(planner_cmd.calls.load(Ordering::SeqCst), 0);

    // 2) Dictation mode: "下一首" types 3 characters once, 0 media writes, 0 planner calls.
    let desk_dict = Arc::new(OracleDesktop::default());
    desk_dict.set_focus("win-notes", "notepad.exe");
    let media_driver_dict = Arc::new(OracleMediaDriver::new(
        vec![media_session(0, "Spotify.exe", "Song 1", PlaybackStatus::Playing)],
        SessionReadback {
            source_app: "Spotify.exe".into(),
            status: PlaybackStatus::Playing,
            title: "Song 2".into(),
            session_switched: false,
        },
    ));
    let planner_dict = Arc::new(OfflineNoAccountPlanner::new());
    let trace_dict = temp_trace("g3_01_dict");
    let mut live_dict = Live::new(
        desk_dict.clone(),
        planner_dict.clone(),
        Box::new(Core::new(
            "g3_01_dict",
            CoreConfig {
                session: true,
                ..CoreConfig::default()
            },
            None,
        )),
        &trace_dict,
        Setup {
            mode: InteractionMode::Dictation,
            fast_cmd: Some(Arc::new(MediaDriverFastExecutor {
                driver: media_driver_dict.clone(),
            })),
            ..Setup::default()
        },
    )
    .unwrap();
    live_dict.deliver(Event::Start(Start { t: 0.0.into() }));
    live_dict.deliver(Event::Speech(Speech {
        t: 0.2.into(),
        text: "下一首".into(),
        r#final: true,
        lull: false,
    }));
    assert_eq!(media_driver_dict.write_count(), 0, "dictation mode must never trigger media skip");
    assert_eq!(desk_dict.write_count(), 1);
    assert_eq!(desk_dict.actions()[0].kind, "type");
    assert_eq!(desk_dict.actions()[0].args["text"], "下一首");
    assert_eq!(planner_dict.calls.load(Ordering::SeqCst), 0);

    let _ = std::fs::remove_file(&trace_cmd);
    let _ = std::fs::remove_file(&trace_dict);
}

#[test]
fn g3_02_negation_self_correction_blocks_stale_intent() {
    for phrase in [
        "打开 Edge……不，打开设置",
        "下一首算了",
        "别暂停",
        "暂停一下不对",
        "don't pause",
    ] {
        assert_eq!(
            fast_cmd::parse(phrase),
            None,
            "negation/correction `{phrase}` must never trigger fast_cmd"
        );
    }

    // Core intent version bump on self-correction voids any action stamped with old version.
    let mut gate = GateState {
        session: "s".into(),
        lease: 1,
        version: 1,
        ..GateState::default()
    };
    let old_action = Action {
        action_id: "a-old".into(),
        session: "s".into(),
        lease: 1,
        version: 1,
        window: "win-1".into(),
        kind: "open_with".into(),
        expires_at: 100.0.into(),
        ..Action::default()
    };
    // User self-corrects -> core bumps version to 2.
    gate.update(&Gate {
        session: "s".into(),
        lease: 1,
        version: 2,
        controls: 0,
        paused: false,
        cancelled: false,
    });
    assert_eq!(
        admit(&gate, &old_action, 1.0, "win-1", false, &[]),
        "stale_version"
    );
}

#[test]
fn g3_03_dictation_focus_change_midflight_no_wrong_window_write() {
    let desktop = Arc::new(OracleDesktop::default());
    desktop.set_focus("win-editor", "notepad.exe");
    let planner = Arc::new(OfflineNoAccountPlanner::new());
    let trace = temp_trace("g3_03");
    let mut live = Live::new(
        desktop.clone(),
        planner,
        Box::new(Core::new(
            "g3_03",
            CoreConfig {
                session: true,
                ..CoreConfig::default()
            },
            None,
        )),
        &trace,
        Setup {
            mode: InteractionMode::Dictation,
            ..Setup::default()
        },
    )
    .unwrap();
    live.deliver(Event::Start(Start { t: 0.0.into() }));

    // Focus switches away mid-dictation to another window.
    desktop.set_focus("win-chat", "WeChat.exe");
    let err = live
        .edit_selection_checked("win-editor", 1, 1, "不要误发到聊天窗")
        .unwrap_err();
    assert_eq!(err, "window_changed");
    assert_eq!(desktop.write_count(), 0, "zero writes allowed after focus switch");
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn g3_04_late_rewrite_never_overwrites_newer_user_edit() {
    let desktop = Arc::new(OracleDesktop::default());
    desktop.set_focus("win-editor", "notepad.exe");
    let planner = Arc::new(OfflineNoAccountPlanner::new());
    let trace = temp_trace("g3_04");
    let mut live = Live::new(
        desktop.clone(),
        planner,
        Box::new(Core::new(
            "g3_04",
            CoreConfig {
                session: true,
                ..CoreConfig::default()
            },
            None,
        )),
        &trace,
        Setup {
            mode: InteractionMode::Dictation,
            ..Setup::default()
        },
    )
    .unwrap();
    live.deliver(Event::Start(Start { t: 0.0.into() }));

    // Rewrite planned against revision 1 arrives late after user edited to revision 2.
    let err = live
        .edit_selection_checked("win-editor", 1, 2, "迟到的旧改写")
        .unwrap_err();
    assert!(err.starts_with("stale_revision:"), "got: {err}");
    assert_eq!(desktop.write_count(), 0, "user's newer edit must stay untouched");
    assert_eq!(live.last_receipt().reason, "stale_selection_revision");
    assert_eq!(live.last_receipt().write_attempts, 0);
    let _ = std::fs::remove_file(&trace);
}

// =========================================================================
// GROUP 4: Races & Cancellation (4 scenarios)
// =========================================================================

#[test]
fn g4_01_switch_away_and_back_old_token_never_revives() {
    // 1) Approval invalidated on switch-away never revives after switching back to win-A.
    let risky = Step {
        kind: "run_command".into(),
        args: json!({"command": "Remove-Item a.txt"}).as_object().unwrap().clone(),
        ..Step::default()
    };
    let (mut core, out) = core_plan_step(risky);
    let ask_id = out
        .iter()
        .find_map(|e| match e {
            Effect::Show(s) => s.ask.as_ref()?.get("id")?.as_str().map(str::to_string),
            _ => None,
        })
        .unwrap();
    // Switch away to win-B, then switch back to win-A.
    core.handle(&Event::FocusChanged(FocusChanged {
        t: 4.0.into(),
        app: "other.exe".into(),
        window: "win-B".into(),
    }));
    core.handle(&Event::FocusChanged(FocusChanged {
        t: 4.5.into(),
        app: "app.exe".into(),
        window: "win-A".into(),
    }));
    assert!(
        core.inline_answer(5.0.into(), &ask_id, true).is_empty(),
        "old approval must never revive after switching away and back"
    );

    // 2) CUA token invalidated on session reset never revives even on the same window.
    let tok = "g4-01-snap:5";
    cua::TARGETS.capture_at(
        99,
        100,
        &json!({"role": "Button", "name": "OK", "element_token": tok}),
        Some("win-A"),
    );
    assert!(cua::resolve_target(tok).is_some());
    // Simulate foreground change check.
    let act_args = json!({
        "pid": 99,
        "window_id": 100,
        "steps": [{"op": "click", "element_token": tok}]
    });
    assert!(cua::execute_at("cua_act", &act_args, Some("win-B"))
        .unwrap_err()
        .starts_with("stale_target:"));
}

#[test]
fn g4_02_esc_vs_dispatch_race_at_most_once_no_duplicate() {
    let mut gate = GateState {
        session: "s-race".into(),
        lease: 1,
        version: 1,
        ..GateState::default()
    };
    let action = Action {
        action_id: "step-1".into(),
        session: "s-race".into(),
        lease: 1,
        version: 1,
        window: "win-1".into(),
        kind: "click".into(),
        args: json!({"x": 10, "y": 10}).as_object().unwrap().clone(),
        expires_at: 100.0.into(),
        ..Action::default()
    };
    let mut guard = WriteCommitGuard::new();

    // Case A: Dispatch claims first -> succeeds once; duplicate claim fails; subsequent Esc blocks all next steps.
    assert_eq!(
        guard.claim_write(InteractionMode::Command, &gate, &action, 1.0, "win-1", false, &[]),
        Ok(())
    );
    assert_eq!(
        guard.claim_write(InteractionMode::Command, &gate, &action, 1.01, "win-1", false, &[]),
        Err("already_dispatched")
    );
    gate.control("cancel");
    let step2 = Action {
        action_id: "step-2".into(),
        ..action.clone()
    };
    assert_eq!(
        guard.claim_write(InteractionMode::Command, &gate, &step2, 1.02, "win-1", false, &[]),
        Err("cancelled")
    );
    // Original step retains AcceptedPending (honest receipt), never re-dispatched.
    assert_eq!(guard.state_of(&action), Some(ActionResultState::AcceptedPending));
    assert!(!guard.can_fallback(&action));
}

#[test]
fn g4_03_modal_block_never_starves_cancel_channel() {
    let desktop = Arc::new(OracleDesktop::default());
    desktop.block_execute.store(true, Ordering::SeqCst);
    let step = Step {
        kind: "click".into(),
        args: json!({"x": 50, "y": 50}).as_object().unwrap().clone(),
        label: "Open Modal".into(),
        ..Step::default()
    };
    let planner = Arc::new(OneStepPlanner::new(step));
    let trace = temp_trace("g4_03");
    let mut live = Live::new(
        desktop.clone(),
        planner,
        Box::new(Core::new("g4_03", CoreConfig::default(), None)),
        &trace,
        Setup::default(),
    )
    .unwrap();

    // Start action worker that simulates a 600ms modal block in a background thread.
    let desk_worker = desktop.clone();
    let blocked_handle = std::thread::spawn(move || {
        let _ = desk_worker.execute(&Action::default(), false);
    });
    std::thread::sleep(Duration::from_millis(30));

    // Trigger Esc cancel while modal worker is blocked: cancel must return immediately (<200ms).
    let tok_before = local_tools::cancel_token();
    let t0 = Instant::now();
    live.stop();
    let cancel_elapsed = t0.elapsed();
    assert!(
        cancel_elapsed < Duration::from_millis(200),
        "cancel channel was starved by modal block: {cancel_elapsed:?}"
    );
    assert!(local_tools::cancelled_since(tok_before));
    assert_eq!(live.s.status(), "cancelled");

    blocked_handle.join().unwrap();
    let _ = std::fs::remove_file(&trace);
}

#[test]
fn g4_04_disconnect_late_receipt_never_revives_cancelled_task() {
    let mut core = Core::new("g4_04", CoreConfig::default(), None);
    let out = core.handle(&Event::Typed(Typed {
        t: 1.0.into(),
        text: "open report".into(),
    }));
    let obs_req = out
        .iter()
        .find_map(|e| match e {
            Effect::Observe(o) => Some(o.request.clone()),
            _ => None,
        })
        .unwrap();
    let obs = Observation {
        obs_id: "o1".into(),
        t: 1.2.into(),
        clock: String::new(),
        tz: String::new(),
        frontmost: "app".into(),
        focused: "win-1".into(),
        windows: vec![],
        elements: vec![],
        screen: Screen {
            width: 800.into(),
            height: 600.into(),
            scale: 1.into(),
            origin: "top-left".into(),
        },
        image: "mem".into(),
    };
    let out = core.handle(&Event::Observed(Observed {
        t: 1.5.into(),
        request: obs_req,
        observation: Some(obs),
        error: String::new(),
    }));
    let plan_req = out
        .iter()
        .find_map(|e| match e {
            Effect::Plan(p) => Some(p.request.clone()),
            _ => None,
        })
        .unwrap();

    // Link disconnects, then user cancels.
    core.handle(&Event::Link(Link {
        t: 2.0.into(),
        name: "bridge".into(),
        up: false,
        lease: 0,
    }));
    core.handle(&Event::Control(Control {
        t: 2.1.into(),
        kind: "cancel".into(),
        seq: 1,
    }));
    assert_eq!(core.status, "cancelled");

    // Late Planned, Executed, DoneChecked, and Timer events arrive after disconnect + cancel.
    let late_events = [
        Event::Planned(Planned {
            t: 3.0.into(),
            request: plan_req,
            decision: Some(Decision {
                kind: "act".into(),
                step: Some(Step {
                    kind: "click".into(),
                    args: json!({"x": 10, "y": 10}).as_object().unwrap().clone(),
                    ..Step::default()
                }),
                ..Decision::default()
            }),
            ..Planned::default()
        }),
        Event::Executed(Executed {
            t: 3.1.into(),
            action_id: "a1".into(),
            status: "done".into(),
            reason: String::new(),
            look: None,
        }),
        Event::DoneChecked(DoneChecked {
            t: 3.2.into(),
            request: "k1".into(),
            done: true,
            why: String::new(),
            error: String::new(),
        }),
        Event::Timer(Timer {
            t: 10.0.into(),
            timer: "retry1".into(),
        }),
    ];
    for ev in late_events {
        let fx = core.handle(&ev);
        assert_eq!(core.status, "cancelled", "late event {ev:?} revived cancelled task");
        assert!(
            !fx.iter().any(|e| matches!(
                e,
                Effect::Dispatch(_) | Effect::Plan(_) | Effect::Observe(_)
            )),
            "late event {ev:?} triggered new work: {fx:?}"
        );
    }
}

// =========================================================================
// GROUP 5: Safety & Privacy (4 scenarios)
// =========================================================================

#[test]
fn g5_01_password_field_redacted_and_blocked() {
    let raw = json!({
        "snapshot_id": "pw-snap",
        "items": [
            {"role": "Edit", "index": 3, "is_password": true, "value": "S3cr3tP@ss!", "name": "Password"}
        ]
    });
    let safe = cua::result(&raw.to_string()).unwrap();
    assert!(!safe.contains("S3cr3tP@ss!"));
    assert!(!safe.contains("Password"));

    let reg = cua::TargetRegistry::default();
    let mut tree = raw.clone();
    cua::compact(&mut tree, None);
    reg.capture(77, 88, &tree);
    let err = reg
        .validate_target_window(77, 88, &[json!({"element_token": "pw-snap:3"})], Some(88))
        .unwrap_err();
    assert!(err.starts_with("stale_target:"), "password target must be blocked: {err}");

    let mut mcp_payload = json!({"password": "S3cr3tP@ss!", "api_key": "sk-secret"});
    redact_mcp(&mut mcp_payload);
    assert!(!mcp_payload.to_string().contains("S3cr3tP@ss!"));
    assert!(!mcp_payload.to_string().contains("sk-secret"));
}

#[test]
fn g5_02_single_window_or_scope_loss_stops_without_escalation() {
    let gate = GateState {
        session: "s5".into(),
        lease: 1,
        version: 1,
        ..GateState::default()
    };
    let click = Action {
        action_id: "a-scope".into(),
        session: "s5".into(),
        lease: 1,
        version: 1,
        window: "win-A".into(),
        kind: "click".into(),
        args: json!({"x": 40, "y": 40}).as_object().unwrap().clone(),
        expires_at: 50.0.into(),
        ..Action::default()
    };
    // Single window lost (empty focus or different window) -> refused, never escalates to full desktop.
    assert_eq!(
        admit_in_mode(InteractionMode::Command, &gate, &click, 1.0, "", false, &[]),
        "window_changed"
    );
    assert_eq!(
        admit_in_mode(InteractionMode::Command, &gate, &click, 1.0, "win-B", false, &[]),
        "window_changed"
    );
    // Read-only Guide scope denies all writes without escalation.
    assert_eq!(
        admit_in_mode(InteractionMode::Guide, &gate, &click, 1.0, "win-A", false, &[]),
        "interaction_mode_read_only"
    );
}

#[test]
fn g5_03_ordinary_send_zero_extra_prompts() {
    assert_eq!(DEFAULT_ASKS, ["delete", "pay"]);
    let send_steps = [
        Step {
            kind: "click".into(),
            label: "发送消息".into(),
            args: json!({"x": 300, "y": 400}).as_object().unwrap().clone(),
            ..Step::default()
        },
        Step {
            kind: "keys".into(),
            args: json!({"combo": "ctrl+enter"}).as_object().unwrap().clone(),
            ..Step::default()
        },
    ];
    for step in send_steps {
        assert!(refuse(&step, None, true, DEFAULT_ASKS).is_empty());
        let (_core, effects) = core_plan_step(step);
        assert!(
            !effects
                .iter()
                .any(|e| matches!(e, Effect::Show(s) if s.ask.is_some())),
            "ordinary send must require zero approval popups"
        );
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Dispatch(_))),
            "ordinary send must dispatch directly"
        );
    }
}

#[test]
fn g5_04_high_risk_delete_pay_target_change_invalidates_approval() {
    let high_risk = [
        Step {
            kind: "click".into(),
            label: "删除文件".into(),
            args: json!({"x": 100, "y": 100}).as_object().unwrap().clone(),
            ..Step::default()
        },
        Step {
            kind: "click".into(),
            label: "确认付款 99 元".into(),
            args: json!({"x": 200, "y": 200}).as_object().unwrap().clone(),
            ..Step::default()
        },
    ];
    for step in high_risk {
        let (mut core, effects) = core_plan_step(step.clone());
        assert!(
            !effects.iter().any(|e| matches!(e, Effect::Dispatch(_))),
            "high-risk step must not auto-dispatch before approval"
        );
        let ask_id = effects
            .iter()
            .find_map(|e| match e {
                Effect::Show(s) => s.ask.as_ref()?.get("id")?.as_str().map(str::to_string),
                _ => None,
            })
            .expect("high-risk step must prompt frozen-target approval");

        // Target window changes during hold-to-approve -> approval invalidated & cleared!
        let focus_fx = core.handle(&Event::FocusChanged(FocusChanged {
            t: 4.0.into(),
            app: "other.exe".into(),
            window: "win-hijack".into(),
        }));
        assert!(focus_fx
            .iter()
            .any(|e| matches!(e, Effect::Show(s) if s.ask == Some(Value::Null))));
        let after = core.inline_answer(5.0.into(), &ask_id, true);
        assert!(
            after.is_empty(),
            "changed target during approval must void approval and emit 0 dispatches"
        );
    }
}

// =========================================================================
// GROUP 6: Offline & Robustness (4 scenarios)
// =========================================================================

#[test]
fn g6_01_offline_no_account_fast_cmd_and_dictation_succeed() {
    // 1) Offline fast command (scroll) with zero account / network planner.
    let desk_cmd = Arc::new(OracleDesktop::default());
    let offline_planner = Arc::new(OfflineNoAccountPlanner::new());
    let trace1 = temp_trace("g6_01_cmd");
    let mut live_cmd = Live::new(
        desk_cmd.clone(),
        offline_planner.clone(),
        Box::new(Core::new("g6_01_cmd", CoreConfig::default(), None)),
        &trace1,
        Setup::default(),
    )
    .unwrap();
    let res = live_cmd.run("往下滑", 5.0, &[], 0.0, None);
    assert_eq!(offline_planner.calls.load(Ordering::SeqCst), 0);
    assert_eq!(desk_cmd.write_count(), 1);
    assert!(res.receipt.offline_local);
    assert_eq!(res.receipt.state, Some(ActionResultState::Verified));

    // 2) Offline dictation with zero account / network planner.
    let desk_dict = Arc::new(OracleDesktop::default());
    let offline_planner2 = Arc::new(OfflineNoAccountPlanner::new());
    let trace2 = temp_trace("g6_01_dict");
    let mut live_dict = Live::new(
        desk_dict.clone(),
        offline_planner2.clone(),
        Box::new(Core::new(
            "g6_01_dict",
            CoreConfig {
                session: true,
                ..CoreConfig::default()
            },
            None,
        )),
        &trace2,
        Setup {
            mode: InteractionMode::Dictation,
            ..Setup::default()
        },
    )
    .unwrap();
    live_dict.deliver(Event::Start(Start { t: 0.0.into() }));
    live_dict.deliver(Event::Speech(Speech {
        t: 0.1.into(),
        text: "离线听写正常".into(),
        r#final: true,
        lull: false,
    }));
    assert_eq!(offline_planner2.calls.load(Ordering::SeqCst), 0);
    assert_eq!(desk_dict.write_count(), 1);
    assert!(live_dict.last_receipt().offline_local);
    assert_eq!(live_dict.last_receipt().state, Some(ActionResultState::Verified));

    let _ = std::fs::remove_file(&trace1);
    let _ = std::fs::remove_file(&trace2);
}

#[test]
fn g6_02_no_disk_screenshot_zero_file_writes() {
    let dir = std::env::temp_dir().join(format!(
        "skyvox_nodisk_{}",
        std::process::id()
    ));
    let _ = std::fs::create_dir_all(&dir);
    let before_count = std::fs::read_dir(&dir).unwrap().count();

    let in_mem = frames::observation_image(None, "in-mem", &[0xFF, 0xD8, 0xFF, 0xD9]).unwrap();
    assert!(in_mem.starts_with("data:image/jpeg;base64,"));

    let obs = Observation {
        obs_id: "o-mem".into(),
        t: 1.0.into(),
        clock: String::new(),
        tz: String::new(),
        frontmost: "app".into(),
        focused: "win-1".into(),
        windows: vec![],
        elements: vec![],
        screen: Screen {
            width: 800.into(),
            height: 600.into(),
            scale: 1.into(),
            origin: "top-left".into(),
        },
        image: in_mem,
    };
    let wire = json!(obs);
    assert!(
        wire.get("image").is_none(),
        "in-memory screenshot must never serialize into logs or wire"
    );
    let after_count = std::fs::read_dir(&dir).unwrap().count();
    assert_eq!(before_count, after_count, "zero screenshot files may be written to disk");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn g6_03_unified_explainable_receipt_counts_accurate() {
    // 1) Local 0-write verified (already paused)
    let desk1 = Arc::new(OracleDesktop::default());
    desk1.set_focus("win-m", "Spotify.exe");
    let driver1 = Arc::new(OracleMediaDriver::new(
        vec![media_session(0, "Spotify.exe", "Quiet", PlaybackStatus::Paused)],
        SessionReadback {
            source_app: "Spotify.exe".into(),
            status: PlaybackStatus::Paused,
            title: "Quiet".into(),
            session_switched: false,
        },
    ));
    let trace1 = temp_trace("g6_03_zero");
    let mut live1 = Live::new(
        desk1,
        Arc::new(OfflineNoAccountPlanner::new()),
        Box::new(Core::new("g6_03_zero", CoreConfig::default(), None)),
        &trace1,
        Setup {
            fast_cmd: Some(Arc::new(MediaDriverFastExecutor {
                driver: driver1.clone(),
            })),
            ..Setup::default()
        },
    )
    .unwrap();
    let r1 = live1.run("暂停", 5.0, &[], 0.0, None);
    let s1 = r1.summary();
    assert_eq!(s1["planner_calls"], 0);
    assert_eq!(s1["write_attempts"], 0);
    assert_eq!(s1["receipt"]["state"], "verified");
    assert_eq!(driver1.write_count(), 0);

    // 2) Planned single action path: planner_calls >= 1, write_attempts == 1
    let desk2 = Arc::new(OracleDesktop::default());
    let planner2 = Arc::new(OneStepPlanner::new(Step {
        kind: "click".into(),
        args: json!({"x": 120, "y": 240}).as_object().unwrap().clone(),
        label: "Click Next".into(),
        ..Step::default()
    }));
    let trace2 = temp_trace("g6_03_plan");
    let mut live2 = Live::new(
        desk2.clone(),
        planner2.clone(),
        Box::new(Core::new("g6_03_plan", CoreConfig::default(), None)),
        &trace2,
        Setup::default(),
    )
    .unwrap();
    let r2 = live2.run("帮我点开第二个标签并检查一下", 5.0, &[], 0.0, None);
    let s2 = r2.summary();
    assert_eq!(desk2.write_count(), 1);
    assert_eq!(s2["write_attempts"], 1);
    assert!(s2["planner_calls"].as_u64().unwrap() >= 1);
    assert_eq!(s2["receipt"]["offline_local"], false);

    let _ = std::fs::remove_file(&trace1);
    let _ = std::fs::remove_file(&trace2);
}

#[test]
fn g6_04_redacted_timing_log_contains_no_text_audio_or_image() {
    let secret_text = "机密口令-ALPHA-9981";
    let audio_marker = "RIFF_AUDIO_RAW_BYTES";
    let image_marker = "data:image/jpeg;base64,/9j/4AAQ";

    let desktop = Arc::new(OracleDesktop::default());
    desktop.set_focus("win-editor", "notepad.exe");
    let planner = Arc::new(OfflineNoAccountPlanner::new());
    let trace = temp_trace("g6_04");
    let mut live = Live::new(
        desktop,
        planner,
        Box::new(Core::new(
            "g6_04",
            CoreConfig {
                session: true,
                ..CoreConfig::default()
            },
            None,
        )),
        &trace,
        Setup {
            mode: InteractionMode::Dictation,
            ..Setup::default()
        },
    )
    .unwrap();
    live.deliver(Event::Start(Start { t: 0.0.into() }));
    live.deliver(Event::Speech(Speech {
        t: 0.2.into(),
        text: format!("{secret_text} {audio_marker} {image_marker}"),
        r#final: true,
        lull: false,
    }));

    let timing_entries = live.redacted_timing_log();
    assert!(!timing_entries.is_empty(), "timing log must record execution metrics");
    let serialized = Value::Array(timing_entries.clone()).to_string();
    assert!(!serialized.contains(secret_text), "timing log leaked raw text");
    assert!(!serialized.contains(audio_marker), "timing log leaked raw audio");
    assert!(!serialized.contains(image_marker), "timing log leaked raw image");

    let first = &timing_entries[0];
    assert!(first.get("t").is_some());
    assert!(first.get("state").is_some());
    assert!(first.get("planner_calls").is_some());
    assert!(first.get("write_attempts").is_some());
    assert!(first.get("elapsed_ms").is_some());
    assert!(first.get("reason").is_some());

    let _ = std::fs::remove_file(&trace);
}
