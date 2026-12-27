use kalino_agent_core::frame::Frame;
use kalino_base::frames::png_bytes;
use kalino_base::protocol::Plan;
use kalino_models::api::Stop;
use kalino_models::chatgpt::{ChatGPTClient, Sockets, Tokens, WsStreamTracker};
use kalino_models::reply::{Asked, Client, Error, Grew, Reply, LEAST};
use kalino_models::spend::Ledger;
use kalino_planner::brief::{ImageBudget, Planner, TextPlanRequest, COLLAPSED};
use kalino_planner::chatgpt::{ActReader, ChatGPT};
use kalino_planner::claude::{resolve_claude_thinking, Claude};
use kalino_planner::hosted::{Exchange, Format, HostedPlanner, ReadsActs, Settings as HostedSettings};
use kalino_planner::vlm::{Settings as VlmSettings, VLMPlanner};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tungstenite::Message;

fn test_png_file(name: &str) -> PathBuf {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../target").join(name);
    let frame = Frame { width: 16, height: 16, pixels: vec![128; 16 * 16 * 4] };
    std::fs::write(&path, png_bytes(&frame).unwrap()).unwrap();
    path
}

fn plan_with_image(req_id: &str, first: i64, image: &Path) -> Plan {
    serde_json::from_value(json!({
        "request": req_id,
        "version": 1,
        "first": first,
        "transcript": ["click ok"],
        "observation": {
            "obs_id": "o1",
            "t": 0,
            "clock": "2026-12-27T10:00:00Z",
            "tz": "UTC",
            "frontmost": "App",
            "focused": "",
            "windows": [],
            "elements": [],
            "screen": {"width": 100, "height": 100, "scale": 1},
            "image": image
        }
    }))
    .unwrap()
}

struct ScriptedClient {
    model: String,
    asked: Arc<Mutex<Vec<Asked>>>,
    replies: Mutex<Vec<Reply>>,
}

impl ScriptedClient {
    fn new(model: &str, replies: Vec<Reply>) -> (Self, Arc<Mutex<Vec<Asked>>>) {
        let asked = Arc::new(Mutex::new(Vec::new()));
        (
            ScriptedClient {
                model: model.into(),
                asked: asked.clone(),
                replies: Mutex::new(replies),
            },
            asked,
        )
    }
}

impl Client for ScriptedClient {
    fn model(&self) -> &str {
        &self.model
    }
    fn url(&self) -> &str {
        ""
    }
    fn ledger(&self) -> Option<&Ledger> {
        None
    }
    fn connect(&self) {}
    fn compact(&self, _: &Asked) -> Result<(Reply, Vec<Value>), Error> {
        unreachable!()
    }
    fn send(&self, asked: &Asked, _: Option<&Stop>, grew: Option<Grew>) -> Result<Reply, Error> {
        if asked.get("apart") == Some(&json!(true)) {
            assert!(grew.is_none(), "independent response reached foreground stream");
        }
        self.asked.lock().unwrap().push(asked.clone());
        let mut guard = self.replies.lock().unwrap();
        let next = if guard.len() > 1 {
            guard.remove(0)
        } else {
            guard[0].clone()
        };
        Ok(next)
    }
}

#[test]
fn custom_markdown_is_loaded_per_request_and_never_overwrites_background_snapshot() {
    use kalino_base::instructions::{path, Instructions};
    // Only the child has a private settings directory. Do not touch real user preferences.
    if std::env::var_os("SKYVOX_TEST_PRIVATE_PREFS").is_none() {
        let root = std::env::temp_dir().join(format!("skyvox-preferences-{}-{}", std::process::id(),
            std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        let status = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "custom_markdown_is_loaded_per_request_and_never_overwrites_background_snapshot"])
            .env("LOCALAPPDATA", &root).env("SKYVOX_TEST_PRIVATE_PREFS", &root).status().unwrap();
        assert!(status.success());
        return;
    }
    let file = path().unwrap();
    let root = PathBuf::from(std::env::var_os("SKYVOX_TEST_PRIVATE_PREFS").unwrap());
    assert_eq!(file, root.join("SkyVox/AGENTS.md"));
    assert!(!file.exists());
    let active = Instructions { enabled: true, text: "用户偏好：先列要点。".into() };
    active.save(&file, &Instructions::default()).unwrap();
    let (client, asked) = ScriptedClient::new("test", vec![Reply::default()]);
    let planner = HostedPlanner::new(Box::new(client), ChatGPT::new(6), HostedSettings::default());
    let req = TextPlanRequest { request: "main".into(), system: "Keep the built-in format.".into(),
        prompt: "hello".into(), effort: "high".into(), ..Default::default() };
    planner.plan_text(&req).unwrap();
    let _ = planner.plan(&plan_with_image("visual", 0, &test_png_file("custom-prefs-test.png")));
    planner.plan_background(&TextPlanRequest { request:"bg".into(), system:"frozen preferences".into(),
        effort:"max".into(), ..req.clone() }).unwrap();
    Instructions { enabled:false, text:active.text.clone() }.save(&file, &active).unwrap();
    planner.plan_text(&req).unwrap();
    let calls = asked.lock().unwrap();
    assert_eq!(calls.len(), 4);
    assert!(calls[0]["instructions"].as_str().unwrap().starts_with(&req.system));
    for call in &calls[0..2] {
        assert_eq!(call["instructions"].as_str().unwrap().matches(active.text.as_str()).count(), 1);
        assert!(!call["items"].to_string().contains(&active.text));
    }
    assert_eq!(calls[0]["effort"], "high");
    assert_eq!(calls[2]["effort"], "max");
    assert_eq!(calls[2]["instructions"], "frozen preferences");
    assert_eq!(calls[3]["instructions"], req.system);
}

#[test]
fn background_does_not_use_foreground_stream_or_history() {
    let (client, asked) = ScriptedClient::new("test", vec![Reply::default()]);
    let planner = HostedPlanner::new(Box::new(client), ChatGPT::new(6), HostedSettings::default());
    let req = TextPlanRequest { request: "bg".into(), prompt: "private task".into(), ..Default::default() };
    planner.plan_background(&req).unwrap();
    planner.plan_text(&TextPlanRequest { request:"fg".into(), prompt:"ordinary".into(), ..Default::default() }).unwrap();
    let calls = asked.lock().unwrap();
    assert_eq!(calls[0]["apart"], true);
    assert_eq!(calls[0]["tools"], json!([]));
    assert!(!calls[1].contains_key("apart"));
    assert!(!calls[1]["items"].to_string().contains("private task"));
}

#[test]
fn memory_runtime_mock_isolated_and_restarts(){
 use kalino_base::memory::personal as mem;
 let Ok(stage)=std::env::var("SKYVOX_SYNTHETIC_STAGE")else{
 let dir=std::env::temp_dir().join(format!("skyvox-synthetic-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
 for pass in ["write","recover"]{
 let status=std::process::Command::new(std::env::current_exe().unwrap())
 .env("XDG_DATA_HOME",&dir).env("XDG_CONFIG_HOME",&dir).env("SKYVOX_SYNTHETIC_STAGE",pass)
 .args(["--exact","memory_runtime_mock_isolated_and_restarts"]).status().unwrap();
 assert!(status.success());
 }return
 };
 assert!(kalino_base::places::data().parent().unwrap().file_name().unwrap().to_string_lossy().starts_with("skyvox-synthetic-"));
 if stage=="write"{
 mem::update(|s|{s.cfg.task=false;s.cfg.session=true;s.cfg.smart=false;s.cfg.prompt="# 提炼合成数据".into()}).unwrap();
 mem::start(||true,|_|("mock".into(),vec![]),|_|panic!("busy"));
 mem::Request::new("我喜欢苹果").done("后台");
 mem::Request::new("验证码 1234").done("前台");
 mem::close();
 let s=mem::snapshot().unwrap();assert_eq!(s.queue.len(),1);assert!(s.until>0);return
 }
 let reply=Reply{stop:"completed".into(),content:vec![json!({"type":"message","role":"assistant","content":[{"type":"output_text","text":r#"[{"kind":0,"text":"偏好水果苹果"}]"#}]})],..Default::default()};
 let (client,calls)=ScriptedClient::new("mock",vec![reply]);
 let planner=HostedPlanner::new(Box::new(client),ChatGPT::new(6),HostedSettings::default());
 mem::start(||false,|_|("mock".into(),vec![]),move|job|{
 let req=TextPlanRequest{request:"memory-synthetic".into(),system:job.system.clone(),prompt:job.prompt.clone(),effort:job.cfg.effort.clone(),max_tokens:job.limit as i64,..Default::default()};
 Some(planner.plan_background(&req).unwrap().text)
 });
 for _ in 0..100{if mem::snapshot().unwrap().queue.is_empty(){break}thread::sleep(Duration::from_millis(50))}
 assert!(mem::context("水果",false,"主助手").contains("偏好水果苹果"));
 mem::update(|s| s.cfg.share=false).unwrap();
 for channel in ["主助手","后台"]{assert!(mem::context("水果",false,channel).is_empty())}
 for channel in ["主助手","后台"]{assert!(mem::context("水果",true,channel).contains("偏好水果苹果"))}
 mem::close();assert_eq!(mem::snapshot().unwrap().items[0].uses,3);
 let calls=calls.lock().unwrap();assert_eq!(calls.len(),1);let call=&calls[0];
 assert_eq!(call["tools"],json!([]));assert_eq!(call["apart"],true);assert_eq!(call["effort"],"low");
 assert!(call["instructions"].as_str().unwrap().contains("提炼合成数据"));
 assert!(call["items"].to_string().contains("我喜欢苹果"));assert!(!call["items"].to_string().contains("验证码"));
}

#[test]
fn chatgpt_zero_image_text_fast_path_has_no_images_or_desktop_tools() {
    let image = test_png_file("zero-img-chatgpt.png");
    let visual_reply = Reply {
        stop: "completed".into(),
        content: vec![json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "seen"}]})],
        model: "gpt-5.4-mini".into(),
        ..Reply::default()
    };
    let text_reply = Reply {
        stop: "completed".into(),
        content: vec![json!({"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Polished text."}]})],
        model: "gpt-5.4-mini".into(),
        ..Reply::default()
    };
    let (client, asked) = ScriptedClient::new("gpt-5.4-mini", vec![visual_reply, text_reply]);
    let planner = HostedPlanner::new(Box::new(client), ChatGPT::new(6), HostedSettings::default());

    // First execute a normal visual turn and accept it into conversation history.
    planner.plan(&plan_with_image("vis-1", 0, &image)).unwrap();
    planner.accept("vis-1");

    // Now invoke zero-image text fast path (selection rewrite).
    let req = TextPlanRequest {
        request: "txt-1".into(),
        system: String::new(),
        prompt: "Polish this sentence".into(),
        selection: "PRIVATE_DRAFT_SELECTION_SECRET".into(),
        effort: "off".into(),
        max_tokens: 256,
    };
    let res = planner.plan_text(&req).unwrap();
    assert_eq!(res.text, "Polished text.");
    assert_eq!(res.metrics.image_count, 0);
    assert_eq!(res.metrics.image_bytes, 0);
    assert_eq!(res.metrics.history_image_bytes, 0);
    assert_eq!(res.metrics.effective_effort, "none");
    assert!(!res.metrics.effort_downgraded);

    let captured = asked.lock().unwrap();
    assert_eq!(captured.len(), 2);
    let fast_call = &captured[1];
    assert_eq!(fast_call["tools"], json!([]), "desktop tools must not be declared on text fast path");
    assert_eq!(fast_call["effort"], json!(LEAST));
    let items_str = fast_call["items"].to_string();
    assert!(!items_str.contains("input_image"), "zero-image fast path must not send any image or black placeholder");
    assert!(items_str.contains("Polish this sentence"));
    assert!(items_str.contains("PRIVATE_DRAFT_SELECTION_SECRET"));

    // Metrics JSON must be strictly redacted.
    let m_json = planner.last_metrics().unwrap().as_json().to_string();
    assert!(!m_json.contains("PRIVATE_DRAFT_SELECTION_SECRET"));
    assert!(!m_json.contains("Polish this sentence"));
}

#[test]
fn claude_zero_image_text_fast_path_has_no_images_or_computer_toolset() {
    let reply = Reply {
        stop: "end_turn".into(),
        content: vec![json!({"type": "text", "text": "Rewritten cleanly."})],
        model: "claude-sonnet-5-5".into(),
        ..Reply::default()
    };
    let (client, asked) = ScriptedClient::new("claude-sonnet-5-5", vec![reply]);
    let planner = HostedPlanner::new(Box::new(client), Claude, HostedSettings::default());

    let req = TextPlanRequest {
        request: "claude-txt-1".into(),
        system: "Rewrite briefly.".into(),
        prompt: "Make it formal".into(),
        selection: "hey there".into(),
        effort: "off".into(),
        max_tokens: 512,
    };
    let res = planner.plan_text(&req).unwrap();
    assert_eq!(res.text, "Rewritten cleanly.");
    assert_eq!(res.metrics.image_count, 0);
    assert_eq!(res.metrics.image_bytes, 0);
    assert_eq!(res.metrics.effective_effort, "between_tools");
    assert!(res.metrics.effort_downgraded);

    let captured = asked.lock().unwrap();
    let call = &captured[0];
    assert_eq!(call["tools"], json!([]));
    assert!(!call["messages"].to_string().contains("\"type\":\"image\""));
    assert_eq!(call["requested_think"], json!("off"));
    assert_eq!(call["thinking"]["type"], json!("between_tools"));

    // Confirm helper records Haiku disabled without downgrade vs Opus adaptive downgrade.
    let (_, haiku_eff) = resolve_claude_thinking("claude-haiku-5-5", "off", "low");
    assert_eq!(haiku_eff.effective_effort, "disabled");
    assert!(!haiku_eff.downgraded);
    let (_, opus_eff) = resolve_claude_thinking("claude-opus-5-5", "off", "low");
    assert_eq!(opus_eff.effective_effort, "adaptive");
    assert!(opus_eff.downgraded);
}

#[test]
fn vlm_zero_image_text_fast_path_reaches_local_endpoint_without_images_or_tools() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut raw = Vec::new();
        let mut buf = [0u8; 4096];
        let mut content_len = 0usize;
        let mut header_end = None;
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if header_end.is_none() {
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    header_end = Some(pos + 4);
                    let headers = String::from_utf8_lossy(&raw[..pos]);
                    for line in headers.lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_len = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if let Some(end) = header_end {
                if raw.len() >= end + content_len {
                    break;
                }
            }
        }
        let end = header_end.unwrap();
        let req_body: Value = serde_json::from_slice(&raw[end..end + content_len]).unwrap();
        let resp = json!({
            "model": "qwen3-vl-2b",
            "choices": [{"message": {"role": "assistant", "content": "Local answer"}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 10, "completion_tokens": 2}
        })
        .to_string();
        let http = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp}",
            resp.len()
        );
        stream.write_all(http.as_bytes()).unwrap();
        req_body
    });

    let planner = VLMPlanner::new(VlmSettings::new(&url, "qwen3-vl-2b"));
    let reply = planner
        .plan_text(&TextPlanRequest {
            request: "vlm-txt-1".into(),
            system: String::new(),
            prompt: "Summarize".into(),
            selection: "Hello world".into(),
            effort: "off".into(),
            max_tokens: 128,
        })
        .unwrap();
    let req_body = server.join().unwrap();

    assert_eq!(reply.text, "Local answer");
    assert_eq!(reply.metrics.image_count, 0);
    assert_eq!(reply.metrics.image_bytes, 0);
    assert_eq!(reply.metrics.history_image_bytes, 0);
    assert_eq!(reply.metrics.effective_effort, "disabled");
    assert!(req_body.get("tools").is_none());
    assert!(!req_body["messages"].to_string().contains("image_url"));
    assert_eq!(req_body["chat_template_kwargs"]["enable_thinking"], json!(false));
}

#[test]
fn hosted_planner_caps_zoom_followups_to_default_one() {
    let image = test_png_file("zoom-cap.png");
    let zoom_reply = Reply {
        stop: "completed".into(),
        content: vec![json!({
            "type": "function_call",
            "call_id": "z1",
            "name": "zoom",
            "arguments": "{\"x0\":0,\"y0\":0,\"x1\":8,\"y1\":8}"
        })],
        model: "gpt-5.4-mini".into(),
        ..Reply::default()
    };
    let (client, asked) = ScriptedClient::new("gpt-5.4-mini", vec![zoom_reply.clone()]);
    let planner = HostedPlanner::new(Box::new(client), ChatGPT::new(6), HostedSettings::default());
    assert_eq!(planner.image_budget().max_zooms, 1);

    let _ = planner.plan(&plan_with_image("zoom-req", 0, &image)).unwrap();
    // Initial turn + at most 1 zoom follow-up = 2 total model requests (down from 1 + 3 = 4).
    assert_eq!(asked.lock().unwrap().len(), 2);
    let m = planner.last_metrics().unwrap();
    assert_eq!(m.attempts, 2);

    // Explicit max_zooms = 0 disables zoom re-asks altogether (only 1 initial call).
    let (client2, asked2) = ScriptedClient::new("gpt-5.4-mini", vec![zoom_reply]);
    let planner2 = HostedPlanner::new(Box::new(client2), ChatGPT::new(6), HostedSettings::default());
    planner2.set_image_budget(ImageBudget { max_zooms: 0, ..ImageBudget::default() });
    let _ = planner2.plan(&plan_with_image("zoom-req-0", 0, &image)).unwrap();
    assert_eq!(asked2.lock().unwrap().len(), 1);
}

#[test]
fn chatgpt_and_claude_collapse_history_images_under_compact_budget() {
    let big_img = format!("data:image/png;base64,{}", "A".repeat(400));
    let mut chat_turns = vec![
        Exchange {
            user: vec![json!({"role": "user", "content": [{"type": "input_image", "image_url": big_img}]})],
            between: vec![json!({"role": "user", "content": [{"type": "input_image", "image_url": big_img}]})],
            ..Exchange::default()
        },
        Exchange {
            user: vec![json!({"role": "user", "content": [{"type": "input_image", "image_url": big_img}]})],
            between: vec![],
            ..Exchange::default()
        },
        Exchange {
            user: vec![json!({"role": "user", "content": [{"type": "input_image", "image_url": big_img}]})],
            between: vec![],
            ..Exchange::default()
        },
    ];
    let budget = ImageBudget {
        max_zooms: 1,
        max_images: 3,
        max_history_image_bytes: 500,
    };
    let s = HostedSettings::default();
    ChatGPT::new(6).collapse_budget(&s, &mut chat_turns, &budget);
    assert!(chat_turns[0].collapsed, "oldest turn with zoom crop must be collapsed under compact budget");
    let between_str = serde_json::to_string(&chat_turns[0].between).unwrap();
    assert!(between_str.contains(COLLAPSED));
    assert!(!between_str.contains("input_image"));
    assert!(chat_turns[1].collapsed, "byte budget must collapse until remaining history fits within 500 bytes");
    assert!(!chat_turns[2].collapsed, "most recent history turn stays intact within 500 bytes");

    // Claude format collapses images inside user and nested tool_result blocks while preserving tool_use_id & assistant thinking.
    let mut claude_turns = vec![
        Exchange {
            user: vec![json!({
                "role": "user",
                "content": [{
                    "type": "tool_result",
                    "tool_use_id": "toolu_1",
                    "content": [
                        {"type": "text", "text": "OK"},
                        {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "B".repeat(600)}}
                    ]
                }]
            })],
            reply: vec![json!({"type": "thinking", "thinking": "keep me", "signature": "sig_123"})],
            ..Exchange::default()
        },
        Exchange {
            user: vec![json!({
                "role": "user",
                "content": [{"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "C".repeat(200)}}]
            })],
            ..Exchange::default()
        },
    ];
    Claude.collapse_budget(&s, &mut claude_turns, &budget);
    assert!(claude_turns[0].collapsed);
    let collapsed_str = serde_json::to_string(&claude_turns[0].user).unwrap();
    assert!(collapsed_str.contains("toolu_1"), "tool_use_id pairing must be preserved");
    assert!(collapsed_str.contains(COLLAPSED));
    assert!(!collapsed_str.contains("\"type\":\"image\""));
    assert_eq!(claude_turns[0].reply[0]["signature"], "sig_123", "assistant thinking signature must never be modified");
    assert!(!claude_turns[1].collapsed);
}

#[test]
fn ws_stream_with_act_reader_parses_complete_action_and_blocks_partial_json() {
    let mut tracker = WsStreamTracker::new();
    let reader = Arc::new(Mutex::new(ActReader::new(6, true, (1.0, 1.0, 1000.0, 1000.0))));
    let emitted = Arc::new(Mutex::new(Vec::new()));

    let r_cb = reader.clone();
    let e_cb = emitted.clone();
    let grew = move |p: kalino_models::reply::Piece| {
        let out = r_cb.lock().unwrap().heard(p);
        e_cb.lock().unwrap().extend(out);
    };

    tracker.on_event(
        &json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc_act", "call_id": "call_act", "name": "act"}
        }),
        Some(&grew),
    );
    // Partial JSON argument must emit zero actions.
    tracker.on_event(
        &json!({
            "type": "response.function_call_arguments.delta",
            "call_id": "call_act",
            "delta": "{\"actions\":[{\"action\":\"click\",\"x\":100,\"y\":200"
        }),
        Some(&grew),
    );
    assert!(emitted.lock().unwrap().is_empty(), "half-written JSON must never dispatch an action");

    // Closing the action object emits one valid, schema-checked click step.
    tracker.on_event(
        &json!({
            "type": "response.function_call_arguments.delta",
            "call_id": "call_act",
            "delta": ",\"name\":\"Submit\"}]}"
        }),
        Some(&grew),
    );
    let steps = emitted.lock().unwrap();
    assert_eq!(steps.len(), 1);
    let step = steps[0].1.as_ref().unwrap();
    assert_eq!(step.kind, "click");
    assert_eq!(step.args["name"], "Submit");
}

struct MockGrant;
impl Tokens for MockGrant {
    fn token(&self) -> Result<String, Error> {
        Ok("tok".into())
    }
    fn refresh(&self, _: &str) -> Result<String, Error> {
        panic!("unexpected refresh")
    }
}

#[test]
fn hosted_planner_end_to_end_ws_records_first_action_ms_and_ttft() {
    let image = test_png_file("ws-e2e-act.png");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let _ = ws.read().unwrap();
        let events = vec![
            json!({
                "type": "response.output_item.added",
                "output_index": 0,
                "item": {"type": "function_call", "id": "fc_0", "call_id": "c_0", "name": "act"}
            }),
            json!({
                "type": "response.function_call_arguments.delta",
                "call_id": "c_0",
                "delta": "{\"actions\":[{\"action\":\"click\",\"x\":4,\"y\":4,\"name\":\"OK\"}]}"
            }),
            json!({
                "type": "response.output_item.done",
                "output_index": 0,
                "item": {"type": "function_call", "id": "fc_0", "call_id": "c_0", "name": "act",
                         "arguments": "{\"actions\":[{\"action\":\"click\",\"x\":4,\"y\":4,\"name\":\"OK\"}]}"}
            }),
            json!({
                "type": "response.completed",
                "response": {"id": "resp_ws", "model": "gpt-5.4-mini", "status": "completed"}
            }),
        ];
        for e in events {
            ws.send(Message::text(e.to_string())).unwrap();
        }
    });

    let mut client = ChatGPTClient::new("gpt-5.4-mini", Arc::new(MockGrant), Arc::new(Sockets::new(&url, 1)));
    client.timeout = 3.0;
    let settings = HostedSettings { act: true, ..HostedSettings::default() };
    let planner = HostedPlanner::new(Box::new(client), ChatGPT::new(6), settings);
    let streamed = Arc::new(Mutex::new(Vec::new()));
    let cap = streamed.clone();
    planner.set_acts(Some(Box::new(move |req, res| {
        if let Ok(step) = res {
            cap.lock().unwrap().push((req.to_string(), step.kind));
        }
    })));

    let decision = planner.plan(&plan_with_image("ws-act-1", 0, &image)).unwrap();
    server.join().unwrap();

    assert_eq!(decision.kind, "act");
    assert_eq!(*streamed.lock().unwrap(), vec![("ws-act-1".into(), "click".into())]);
    let metrics = planner.last_metrics().unwrap();
    assert!(metrics.first_action_ms.is_some(), "streaming WS act dispatch must populate first_action_ms");
    assert_eq!(metrics.image_count, 1);
    assert_eq!(metrics.history_image_bytes, 0);
    assert_eq!(metrics.attempts, 1);
}

#[test]
fn max_calls_short_circuits_before_reading_picture() {
    let (client, asked) = ScriptedClient::new("gpt-5.4-mini", vec![Reply::default()]);
    let settings = HostedSettings { max_calls: 0, ..HostedSettings::default() };
    let planner = HostedPlanner::new(Box::new(client), ChatGPT::new(6), settings);

    // Deliberately point to a non-existent image file: if picture() ran first, this would error.
    let bad_path = Path::new("non-existent-screenshot-should-not-be-read.png");
    let decision = planner.plan(&plan_with_image("capped-0", 0, bad_path)).unwrap();
    assert_eq!(decision.kind, "say");
    assert!(asked.lock().unwrap().is_empty());
}
