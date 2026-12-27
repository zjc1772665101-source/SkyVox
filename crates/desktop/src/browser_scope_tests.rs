use super::*;

#[test]
#[ignore = "requires a local cua-driver with isolated browser support"]
fn local_isolated_page() {
    assert!(crate::cua::available(true), "the live engine would disable CUA");
    use std::{net::TcpListener, io::{Read, Write}, time::{Duration, Instant}};
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/",server.local_addr().unwrap());
    server.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let worker = std::thread::spawn(move || {
        let now = Instant::now();
        while !flag.load(std::sync::atomic::Ordering::Acquire) && now.elapsed().as_secs() < 65 {
            if let Ok((mut stream,_)) = server.accept() {
                stream.set_read_timeout(Some(Duration::from_millis(400))).unwrap();
                let _ = stream.read(&mut [0u8;4096]);
                let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nConnection: close\r\n\r\n<title>Fixture</title><h1>SkyVoxProof42</h1>");
            } else { std::thread::sleep(Duration::from_millis(10)); }
        }
    });
    let result = run_isolated_browser_steps(&url,"skyvox-proof",&[]);
    stop.store(true,std::sync::atomic::Ordering::Release);
    worker.join().unwrap();
    let result = result.unwrap();
    assert!(result["ok"] == true && result["view"].to_string().contains("SkyVoxProof42"),"{result}");
}
fn caps() -> CuaCapabilities {
    CuaCapabilities::parse("0.87.0", &[json!("browser")])
}
const URL: &str = "https://shop.example/search";
#[test]
fn fresh_profile_and_bounded_steps() {
    let batch = isolated_request(
        &caps(),
        URL,
        "job-1",
        &[
            json!({"op":"set_value","selector":"#city","value":"Paris"}),
            json!({"op":"click","selector":".search"}),
            json!({"op":"extract","query":"price"}),
        ],
    )
    .unwrap();
    assert!(batch.manifest_safe_view);
    assert_eq!(batch.args["profile"], "isolated");
    assert_eq!(batch.args["steps"][0]["navigate"], URL);
    assert!(batch.args["steps"][1]["type"]["selector"]
        .as_str()
        .unwrap()
        .contains(":not("));
    assert_eq!(batch.args["query"], "price");
    assert_eq!(batch.args["image"], false);
    assert!(isolated_request(&caps(), URL, "../x", &[]).is_err());
    assert!(isolated_request(
        &caps(),
        URL,
        "x",
        &vec![json!({"op":"click","selector":"a"}); 20]
    )
    .is_err());
}
#[test]
fn rejects_ambiguous_and_sensitive_input() {
    for url in [
        "file:///x",
        "https://a@b/",
        "http://x:0",
        "https://x/%64elete",
        "javascript:alert(1)",
        "https://x/pay",
        "https://x/格式化",
    ] {
        assert!(isolated_request(&caps(), url, "x", &[]).is_err(), "{url}")
    }
    for step in [
        json!({"op":"eval","value":"x"}),
        json!({"op":"set_value","selector":"#password","value":"x"}),
        json!({"op":"click","selector":"#Delete"}),
        json!({"op":"click","selector":"#支付"}),
        json!({"op":"click","selector":"a","cdp":"foo"}),
        json!({"op":"click","selector":"input,textarea"}),
    ] {
        assert!(isolated_request(&caps(), URL, "x", &[step]).is_err())
    }
}
#[test]
fn negotiated_sugar_never_falls_back_to_eval() {
    let mut c = caps();
    let steps = [
        json!({"op":"select","selector":"#region","value":"HK"}),
        json!({"op":"wait_for","selector":"#ready"}),
    ];
    assert!(isolated_request(&c, URL, "x", &steps).is_err());
    c.browser_steps.extend(["select".into(), "wait_for".into()]);
    let batch = isolated_request(&c, URL, "x", &steps).unwrap();
    assert_eq!(batch.args["steps"][2]["wait_for"]["selector"], "#ready");
    assert!(!batch.args.to_string().contains("eval"));
}
#[test]
fn only_verified_progress_and_filtered_view() {
    let mut v = json!({"isError":false,"_meta":{"ai.cua/live":{"requested":2,"completed":2,"missing_receipt":false}},"content":[{"type":"image","data":"private"},{"type":"text","text":"Password: private\nprice 50\nhttps://a/secret"}],"other":"private"});
    let result = receipt(v.clone(), 2).unwrap();
    assert_eq!(result, json!({"ok":true,"completed":2,"view":["price 50"]}));
    let mut empty = v.clone();
    empty["content"][1]["text"] = json!("Tabs: *t1\nURL: https://a/\nTitle: Rust lang\nScroll: 0/500\nAccessibility:\nRootWebArea Rust lang\n(no page changes)");
    assert_eq!(receipt(empty, 2).unwrap()["view"], json!([]));
    v["isError"] = json!(true);
    v["_meta"]["ai.cua/live"]["completed"] = json!(1);
    assert_eq!(
        receipt(v, 2).unwrap(),
        json!({"ok":false,"completed":1,"view":[]})
    );
    assert!(receipt(json!({"ok":true}), 2).is_err());
}
#[test]
fn product_only_driver_never_acquires_broader_access() {
    let m = BrowserGrantManager {
        client: Arc::new(CuaSessionClient::new_global(Default::default())),
        caps: caps(),
        grants: Mutex::default(),
    };
    assert_eq!(
        m.grant_scope("https://example.org", None, 1, 2, Duration::from_secs(1))
            .unwrap_err(),
        UNSUPPORTED
    );
    assert!(m.authorize_action(URL, None, 2).is_err());
}

#[test]
#[ignore = "network smoke check for isolated public search"]
fn isolated_search_smoke() {
    let page = run_isolated_browser_steps("https://www.bing.com/search?q=Rust+lang","search-proof",&[]).unwrap();
    let body = page["view"].to_string().to_lowercase();
    assert!(page["ok"]==true && body.contains("rust") && (body.contains("programming") || body.contains("memory") || body.contains("编程")), "{page}");
}
