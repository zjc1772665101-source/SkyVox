use kalino_models::chat::{request_body, ChatClient};
use kalino_models::chatgpt::{ChatGPTClient, Sockets, Tokens, WsStreamTracker};
use kalino_models::claude::claude_effort_resolution;
use kalino_models::reply::{
    measure_conversation_images, resolve_effort, Asked, Client, Error, Piece, RequestMetrics, LEAST,
};
use serde_json::{json, Value};
use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;
use tungstenite::Message;

struct Grant;
impl Tokens for Grant {
    fn token(&self) -> Result<String, Error> {
        Ok("mock-token-secret".into())
    }
    fn refresh(&self, _: &str) -> Result<String, Error> {
        panic!("unexpected refresh")
    }
}

fn mock_ws(model: &str, script: Vec<Vec<Value>>) -> (ChatGPTClient, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(4))).unwrap();
        let mut ws = tungstenite::accept(stream).unwrap();
        let mut received = vec![];
        for events in script {
            let msg = ws.read().unwrap();
            received.push(serde_json::from_str(msg.to_text().unwrap()).unwrap());
            for e in events {
                ws.send(Message::text(e.to_string())).unwrap();
            }
        }
        received
    });
    let mut client = ChatGPTClient::new(model, Arc::new(Grant), Arc::new(Sockets::new(&url, 1)));
    client.timeout = 2.0;
    (client, server)
}

fn mock_http_chat(responses: Vec<(u16, &'static str, String)>) -> (String, thread::JoinHandle<Vec<Value>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let server = thread::spawn(move || {
        let mut received = Vec::new();
        for (status, content_type, body) in responses {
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
            received.push(req_body);
            let reason = if status == 200 { "OK" } else { "Bad Request" };
            let reply = format!(
                "HTTP/1.1 {status} {reason}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).unwrap();
        }
        received
    });
    (url, server)
}

#[test]
fn ws_stream_correlates_call_id_and_parallel_tool_names() {
    let events = vec![
        json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc_1", "call_id": "call_a", "name": "act", "arguments": ""}
        }),
        json!({
            "type": "response.output_item.added",
            "output_index": 1,
            "item": {"type": "function_call", "id": "fc_2", "call_id": "call_b", "name": "zoom", "arguments": ""}
        }),
        json!({
            "type": "response.function_call_arguments.delta",
            "item_id": "fc_1",
            "output_index": 0,
            "delta": "{\"actions\":["
        }),
        json!({
            "type": "response.function_call_arguments.delta",
            "call_id": "call_b",
            "delta": "{\"x0\":0,\"y0\":0,\"x1\":100,\"y1\":100}"
        }),
        json!({
            "type": "response.function_call_arguments.delta",
            "call_id": "call_a",
            "delta": "{\"action\":\"click\",\"x\":10,\"y\":20,\"name\":\"OK\"}]}"
        }),
        json!({
            "type": "response.output_item.done",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc_1", "call_id": "call_a", "name": "act",
                     "arguments": "{\"actions\":[{\"action\":\"click\",\"x\":10,\"y\":20,\"name\":\"OK\"}]}"}
        }),
        json!({
            "type": "response.output_item.done",
            "output_index": 1,
            "item": {"type": "function_call", "id": "fc_2", "call_id": "call_b", "name": "zoom",
                     "arguments": "{\"x0\":0,\"y0\":0,\"x1\":100,\"y1\":100}"}
        }),
        json!({
            "type": "response.completed",
            "response": {"id": "resp_1", "model": "gpt-5.4-mini", "status": "completed"}
        }),
    ];
    let (client, server) = mock_ws("gpt-5.4-mini", vec![events]);
    let seen: Arc<Mutex<Vec<(String, usize, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let capture = seen.clone();
    let grew = move |p: Piece| {
        let mut s = capture.lock().unwrap();
        match p {
            Piece::Text(t) => s.push(("text".into(), 0, t.into())),
            Piece::Tool(at, name) => s.push(("tool".into(), at, name.into())),
            Piece::Call(at, args) => s.push(("call".into(), at, args.into())),
        }
    };
    let reply = client.send(&Asked::new(), None, Some(&grew)).unwrap();
    let _ = server.join().unwrap();

    let pieces = seen.lock().unwrap();
    assert_eq!(pieces[0], ("tool".into(), 0, "act".into()));
    assert_eq!(pieces[1], ("tool".into(), 1, "zoom".into()));
    assert_eq!(pieces[2], ("call".into(), 0, "{\"actions\":[".into()));
    assert_eq!(pieces[3], ("call".into(), 1, "{\"x0\":0,\"y0\":0,\"x1\":100,\"y1\":100}".into()));
    assert_eq!(pieces[4], ("call".into(), 0, "{\"action\":\"click\",\"x\":10,\"y\":20,\"name\":\"OK\"}]}".into()));
    assert_eq!(reply.content.len(), 2);
}

#[test]
fn ws_stream_buffers_out_of_order_deltas_and_rejects_partial_json() {
    let mut tracker = WsStreamTracker::new();
    let seen: Arc<Mutex<Vec<(String, usize, String)>>> = Arc::new(Mutex::new(Vec::new()));
    let cap = seen.clone();
    let grew = move |p: Piece| {
        let mut s = cap.lock().unwrap();
        match p {
            Piece::Text(t) => s.push(("text".into(), 0, t.into())),
            Piece::Tool(at, name) => s.push(("tool".into(), at, name.into())),
            Piece::Call(at, args) => s.push(("call".into(), at, args.into())),
        }
    };

    // Unidentified orphan delta must never be forwarded as Call(0, ...).
    tracker.on_event(&json!({"type": "response.function_call_arguments.delta", "delta": "{\"x\":1"}), Some(&grew));
    assert!(seen.lock().unwrap().is_empty());

    // Out-of-order delta arriving before output_item.added is buffered until tool name arrives.
    tracker.on_event(
        &json!({"type": "response.function_call_arguments.delta", "call_id": "call_late", "delta": "{\"x\":10"}),
        Some(&grew),
    );
    assert!(seen.lock().unwrap().is_empty());
    assert!(tracker.completed_calls().is_empty());

    // Once output_item.added supplies the tool name, Tool is emitted first followed by buffered Call delta.
    tracker.on_event(
        &json!({
            "type": "response.output_item.added",
            "output_index": 0,
            "item": {"type": "function_call", "id": "fc_late", "call_id": "call_late", "name": "click"}
        }),
        Some(&grew),
    );
    assert_eq!(tracker.tool_name_for_call("call_late"), Some("click"));
    assert_eq!(tracker.tool_name_for_item("fc_late"), Some("click"));
    {
        let s = seen.lock().unwrap();
        assert_eq!(s[0], ("tool".into(), 0, "click".into()));
        assert_eq!(s[1], ("call".into(), 0, "{\"x\":10".into()));
    }

    // Half-written JSON is never released as a completed call even if a broken done event arrives.
    tracker.on_event(
        &json!({"type": "response.function_call_arguments.done", "call_id": "call_late", "arguments": "{\"x\":10"}),
        Some(&grew),
    );
    assert!(tracker.completed_calls().is_empty());
    assert!(tracker.all_calls()[0].parsed_arguments().is_none());

    // Completing valid JSON object marks the call ready.
    tracker.on_event(
        &json!({"type": "response.function_call_arguments.done", "call_id": "call_late", "arguments": "{\"x\":10,\"y\":20}"}),
        Some(&grew),
    );
    let ready = tracker.completed_calls();
    assert_eq!(ready.len(), 1);
    assert_eq!(ready[0].name, "click");
    assert_eq!(ready[0].parsed_arguments().unwrap()["y"], 20);
}

#[test]
fn effort_resolution_distinguishes_none_minimal_low_and_downgrades() {
    for model in ["gpt-5.4-mini", "gpt-6.1-terra", "custom"] {
        for level in kalino_models::reply::EFFORTS {
            assert_eq!(resolve_effort("chatgpt", model, level, false).effective_effort, level);
        }
    }
    assert_eq!(resolve_effort("chat", "custom", "minimal", true).effective_effort, "minimal");
    let gpt54 = resolve_effort("chatgpt", "gpt-5.4-mini", LEAST, false);
    assert_eq!(gpt54.effective_effort, "none");
    assert!(!gpt54.downgraded);

    let gemini38 = resolve_effort("chat", "gemini-3.8-flash", "off", false);
    assert_eq!(gemini38.requested_effort, "off");
    assert_eq!(gemini38.effective_effort, "low");
    assert!(gemini38.downgraded);
    assert_eq!(gemini38.reason, "gemini_3_8_minimum_low");

    let gemini35 = resolve_effort("chat", "gemini-3.5-flash-lite", "off", false);
    assert_eq!(gemini35.effective_effort, "minimal");
    assert!(gemini35.downgraded);

    let deepseek = resolve_effort("chat", "deepseek-flash", LEAST, true);
    assert_eq!(deepseek.effective_effort, "disabled");
    assert!(!deepseek.downgraded);

    let haiku = claude_effort_resolution("claude-haiku-5-5", &json!({"type": "disabled"}), "low", Some("off"));
    assert_eq!(haiku.effective_effort, "disabled");
    assert!(!haiku.downgraded);

    let sonnet = claude_effort_resolution("claude-sonnet-5-5", &json!({"type": "between_tools"}), "low", Some("off"));
    assert_eq!(sonnet.effective_effort, "between_tools");
    assert!(sonnet.downgraded);
    assert!(!sonnet.reason.is_empty());

    let opus = claude_effort_resolution("claude-opus-5-5", &json!({"type": "adaptive"}), "low", Some("off"));
    assert_eq!(opus.effective_effort, "adaptive");
    assert!(opus.downgraded);
}

#[test]
fn chatgpt_ws_effort_downgrade_and_metrics_are_recorded_transparently() {
    // Model refuses "minimal" and lists 'low' and 'medium'; client retries and records downgrade honestly.
    let script = vec![
        vec![json!({
            "type": "error",
            "status": 400,
            "error": {
                "param": "reasoning.effort",
                "message": "Unsupported value: 'minimal'. Supported values are: 'low', 'medium', and 'high'."
            }
        })],
        vec![
            json!({"type": "response.output_item.added", "output_index": 0, "item": {"type": "message", "role": "assistant"}}),
            json!({"type": "response.output_text.delta", "delta": "ok"}),
            json!({"type": "response.completed", "response": {"id": "r1", "model": "legacy-reasoning", "status": "completed"}}),
        ],
    ];
    let (client, server) = mock_ws("legacy-reasoning", script);
    let mut asked = Asked::new();
    asked.insert("effort".into(), json!("minimal"));
    asked.insert(
        "items".into(),
        json!([
            {"role": "user", "content": [{"type": "input_image", "image_url": "data:image/png;base64,OLD_IMAGE_DATA"}]},
            {"role": "user", "content": [{"type": "input_image", "image_url": "data:image/png;base64,NEW_IMG"}]}
        ]),
    );
    let reply = client.send(&asked, None, None).unwrap();
    let reqs = server.join().unwrap();

    assert_eq!(reqs.len(), 2);
    assert_eq!(reqs[0]["reasoning"]["effort"], "minimal");
    assert_eq!(reqs[1]["reasoning"]["effort"], "low");

    let eff = reply.effort.as_ref().unwrap();
    assert_eq!(eff.requested_effort, "minimal");
    assert_eq!(eff.effective_effort, "low");
    assert!(eff.downgraded);
    assert_eq!(eff.reason, "provider_refused_effort_fallback");

    let metrics = reply.metrics.as_ref().unwrap();
    assert_eq!(metrics.attempts, 2);
    assert!(metrics.request_bytes > 0);
    assert_eq!(metrics.image_count, 2);
    assert_eq!(metrics.history_image_bytes, "data:image/png;base64,OLD_IMAGE_DATA".len());
    assert_eq!(
        metrics.image_bytes,
        "data:image/png;base64,OLD_IMAGE_DATA".len() + "data:image/png;base64,NEW_IMG".len()
    );
    assert_eq!(metrics.effective_effort, "low");
    assert!(metrics.effort_downgraded);
}

#[test]
fn chat_client_omits_empty_tools_and_records_honest_ttft_and_effort() {
    // 1) Non-streaming Gemini 3.8 Flash with empty tools and effort="off":
    //    must omit "tools", send "low", mark downgraded=true, and keep ttft_ms=None (not fake it with total_ms).
    let body_non_stream = json!({
        "id": "chatcmpl-1",
        "model": "gemini-3.8-flash",
        "choices": [{"message": {"role": "assistant", "content": "done"}, "finish_reason": "stop"}],
        "usage": {"prompt_tokens": 12, "completion_tokens": 2}
    })
    .to_string();
    let (url, server) = mock_http_chat(vec![(200, "application/json", body_non_stream)]);
    let client = ChatClient::new("gemini-3.8-flash", "sk-secret-key", &url, None, 4.0, false);
    let mut asked = Asked::new();
    asked.insert("instructions".into(), json!("Be brief."));
    asked.insert("items".into(), json!([{"role": "user", "content": [{"type": "input_text", "text": "hi"}]}]));
    asked.insert("tools".into(), json!([]));
    asked.insert("effort".into(), json!("off"));
    let reply = client.send(&asked, None, None).unwrap();
    let reqs = server.join().unwrap();

    assert!(reqs[0].get("tools").is_none(), "empty tools should be omitted on text fast path");
    assert_eq!(reqs[0]["reasoning_effort"], "low");
    let metrics = reply.metrics.as_ref().unwrap();
    assert_eq!(metrics.ttft_ms, None, "non-streaming response must not spoof TTFT with total latency");
    assert_eq!(metrics.image_count, 0);
    assert_eq!(metrics.image_bytes, 0);
    assert_eq!(metrics.effective_effort, "low");
    assert!(metrics.effort_downgraded);
    assert_eq!(metrics.effort_reason, "gemini_3_8_minimum_low");

    // 2) Streaming DeepSeek switched client with effort=LEAST -> thinking.type=disabled, no downgrade, real ttft_ms.
    let sse = concat!(
        "data: {\"id\":\"ds-1\",\"model\":\"deepseek-flash\",\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
        "data: {\"id\":\"ds-1\",\"model\":\"deepseek-flash\",\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}],\"usage\":{\"prompt_tokens\":8,\"completion_tokens\":1}}\n\n",
        "data: [DONE]\n\n"
    )
    .to_string();
    let (url2, server2) = mock_http_chat(vec![(200, "text/event-stream", sse)]);
    let mut ds = ChatClient::new("deepseek-flash", "sk-secret-key", &url2, None, 4.0, true);
    ds.switch = true;
    asked.insert("effort".into(), json!(LEAST));
    let reply2 = ds.send(&asked, None, None).unwrap();
    let reqs2 = server2.join().unwrap();

    assert_eq!(reqs2[0]["thinking"]["type"], "disabled");
    assert!(reqs2[0].get("reasoning_effort").is_none());
    let m2 = reply2.metrics.as_ref().unwrap();
    assert_eq!(m2.effective_effort, "disabled");
    assert!(!m2.effort_downgraded);
    assert_eq!(m2.attempts, 1);

    // Also verify request_body directly omits empty tools.
    let raw = String::from_utf8(request_body("m", &[], &[], None, None, false)).unwrap();
    assert!(!raw.contains("\"tools\""));
}

#[test]
fn request_metrics_json_is_strictly_redacted() {
    let secret_prompt = "SUPER_SECRET_USER_PROMPT_98765";
    let secret_image = "data:image/png;base64,SENSITIVE_SCREENSHOT_PAYLOAD_XYZ";
    let items = vec![
        json!({"role": "user", "content": [{"type": "input_image", "image_url": secret_image}, {"type": "input_text", "text": secret_prompt}]}),
        json!({"role": "user", "content": [{"type": "input_text", "text": "follow up"}]}),
    ];
    let (img_bytes, hist_bytes, img_count) = measure_conversation_images(&items);
    assert_eq!(img_count, 1);
    assert_eq!(img_bytes, secret_image.len());
    assert_eq!(hist_bytes, secret_image.len());

    let metrics = RequestMetrics {
        request_bytes: 512,
        image_bytes: img_bytes,
        history_image_bytes: hist_bytes,
        image_count: img_count,
        ttft_ms: Some(120),
        first_action_ms: Some(185),
        total_ms: 240,
        attempts: 1,
        requested_effort: "off".into(),
        effective_effort: "low".into(),
        effort_downgraded: true,
        effort_reason: "gemini_3_8_minimum_low".into(),
    };
    let serialized = metrics.as_json().to_string();
    assert!(!serialized.contains(secret_prompt));
    assert!(!serialized.contains("SENSITIVE_SCREENSHOT_PAYLOAD"));
    assert!(!serialized.contains("sk-"));
    assert!(serialized.contains("\"image_count\":1"));
    assert!(serialized.contains("\"first_action_ms\":185"));
}
