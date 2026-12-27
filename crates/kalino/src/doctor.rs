//! Read-only local diagnostics. Never print provider configs, tokens or raw responses.
use crate::providers;
use kalino_base::{places, vault};
use kalino_desktop::{agent, cua, link::Link};
use serde_json::{json, Value};
use std::{fs, path::Path, time::Duration};

fn writable(dir: &Path) -> bool {
    if fs::read_dir(dir).is_err() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Ask for FILE_ADD_FILE on the directory without leaving a probe file.
        fs::OpenOptions::new()
            .access_mode(2)
            .custom_flags(0x02000000)
            .open(dir)
            .is_ok()
    }
    #[cfg(not(windows))]
    {
        fs::metadata(dir).is_ok_and(|m| !m.permissions().readonly())
    }
}
fn oauth(g: &Value, now: f64) -> (bool, &'static str) {
    if g["saved_at"].as_f64().is_some_and(|t| t > now + 60.) {
        return (
            false,
            "令牌保存时间超前超过 60 秒，请同步系统时钟后重新登录",
        );
    }
    if g["access_token"].as_str().is_none_or(|s| s.is_empty()) {
        return (
            false,
            "未检测到 ChatGPT 登录。如需使用，请运行 skyvox login chatgpt（时钟容差 60 秒）",
        );
    }
    if g["expires_at"].as_f64().is_none_or(|t| t <= now + 60.) {
        return (
            false,
            "令牌已过期或将在 60 秒内到期，请检查自动刷新和系统时间，必要时重新登录",
        );
    }
    (true, "令牌有效期超过 60 秒，未发现保存时间异常")
}
pub fn report() -> Value {
    let mut checks = vec![];
    let mut add =
        |name: &str, ok: bool, tip: &str| checks.push(json!({"name":name,"ok":ok,"message":tip}));
    for (name, path) in [("data", places::data()), ("config", places::config())] {
        let ok = writable(&path);
        add(
            name,
            ok,
            if ok {
                "目录可读写"
            } else {
                "请检查目录是否存在以及当前用户的读取和新建文件权限"
            },
        );
    }
    let store = providers::providers_file();
    let grant = kalino_models::chatgpt::store();
    let kind = providers::use_of(&store).unwrap_or_default();
    let cfg = providers::saved(&kind, &store).unwrap_or_default();
    let missing = providers::gaps(&kind, &cfg, &grant, &store);
    let model = providers::provider(&kind, &store).ok().flatten().is_some()
        && missing
            .as_ref()
            .is_ok_and(|v| !v.iter().any(|s| s == "model" || s == "url"));
    add(
        "model",
        model,
        if model {
            "模型配置已找到"
        } else {
            "请检查 providers.json 或运行 skyvox login 选择模型"
        },
    );
    let key = model && missing.is_ok_and(|v| v.is_empty());
    add(
        "credentials",
        key,
        if key {
            "所选模型的必填配置完整"
        } else {
            "请检查所选服务的密钥环境变量或重新登录"
        },
    );
    let (ok, tip) = oauth(
        &vault::read_secret(&grant).unwrap_or_default(),
        chrono::Utc::now().timestamp() as f64,
    );
    add("chatgpt_oauth", ok, tip);
    let mut options = crate::session::Options::default();
    let voice = providers::speech(&store, &mut options).is_ok()
        && options.local_asr.model_dir.as_ref().is_none_or(|p| {
            fs::read_dir(p).is_ok_and(|mut files| {
                files.any(|f| f.is_ok_and(|f| f.path().extension().is_some_and(|e| e == "onnx")))
            })
        })
        && kalino_voice::hear::models(
            options.local_asr.model_dir.is_some() || !options.stt.url.is_empty(),
        )
        .iter()
        .all(|m| {
            m.files.iter().all(|(name, size, _)| {
                m.snapshot(name)
                    .metadata()
                    .is_ok_and(|s| s.is_file() && s.len() == *size as u64)
            })
        });
    add(
        "voice",
        voice,
        if voice {
            "本地语音文件检查通过"
        } else {
            "请检查语音模型目录和缓存文件，或启动语音模式补齐模型"
        },
    );
    let isolation = kalino_desktop::background_session::isolated_desktop_supported();
    add(
        "isolated_desktop_supported",
        isolation.is_ok(),
        isolation
            .as_ref()
            .err()
            .map(String::as_str)
            .unwrap_or("可创建隐藏桌面和受限作业对象"),
    );
    let driver = cua::available(true);
    add(
        "cua",
        driver,
        if driver {
            "CUA 驱动响应正常"
        } else {
            "请检查 cua-driver.exe 路径和驱动服务，或使用 --no-cua"
        },
    );
    let token = fs::read_to_string(places::agent_token()).unwrap_or_default();
    let port = if crate::start::running() {
        places::read_private(&places::data().join("agent-port.json"))
            .ok()
            .and_then(|v| v["port"].as_u64()?.try_into().ok())
    } else {
        None
    }
    .unwrap_or(places::AGENT_PORT);
    let health = Link::new(
        "http://127.0.0.1",
        port,
        token.trim(),
        Duration::from_millis(750),
    )
    .call("GET", "/health", None)
    .and_then(|a| a.success()?.json());
    match health {
        Ok(h) if h.contains_key("platform") || h.contains_key("routes") => {
            add("agent", true, "本地代理 /health 已响应");
            let missing = agent::lacks(&h, true);
            add(
                "agent_permissions",
                missing.is_empty(),
                if missing.is_empty() {
                    "代理未报告缺少权限"
                } else {
                    "请检查麦克风、屏幕捕获和辅助功能权限"
                },
            );
        }
        _ => add(
            "agent",
            false,
            "本地代理未运行或未通过健康检查，请检查代理端口和配对令牌",
        ),
    }
    let caps = cua::probe_capabilities();
    let features = browser_features(&caps);
    let ready = |flag| if flag { "就绪" } else { "不可用" };
    add(
        "cua_driver_version",
        caps.version.is_some(),
        caps.version.as_deref().unwrap_or("未识别驱动版本"),
    );
    add(
        "cua_087_features",
        caps.packed_isolated_browser && caps.exact_scope && caps.background_tab_switch,
        &format!(
            "隔离浏览器{}，产品级实时撤权{}，精确域授权{}，后台切标签{}",
            ready(caps.packed_isolated_browser),
            ready(caps.scoped_browser_grants),
            ready(caps.exact_scope),
            ready(caps.background_tab_switch)
        ),
    );
    json!({"checks":checks,"cua_driver_version":caps.version,"cua_087_features":features})
}
fn browser_features(c: &cua::CuaCapabilities) -> Value {
    json!({"packed_isolated_browser":c.packed_isolated_browser,"scoped_browser_grants":c.scoped_browser_grants,
        "exact_scope":c.exact_scope,"background_tab_switch":c.background_tab_switch,
        "gpu_jpeg_desktop_state":c.gpu_jpeg_desktop_state,"run_steps_continue_after_close":c.run_steps_continue_after_close})
}
pub fn run(as_json: bool) -> i32 {
    let result = report();
    if as_json {
        println!("{result}")
    } else {
        for c in result["checks"].as_array().unwrap() {
            println!(
                "{} {}  {}",
                if c["ok"] == true { "通过" } else { "提示" },
                c["name"].as_str().unwrap(),
                c["message"].as_str().unwrap()
            )
        }
    }
    0
}
#[test]
fn distinguishes_product_and_exact_grants() {
    let tools = [json!("browser_prepare"), json!("browser")];
    let old = browser_features(&cua::CuaCapabilities::parse("0.86.0", &tools));
    assert!(old.as_object().unwrap().values().all(|v| v == false));
    let current = browser_features(&cua::CuaCapabilities::parse("0.87.0", &tools));
    assert_eq!(current["scoped_browser_grants"], true);
    assert_eq!(current["exact_scope"], false);
    assert_eq!(current["packed_isolated_browser"], true);
}
#[test]
fn checks_clock_and_expiry() {
    let mut grant = json!({"access_token":"test","saved_at":1061,"expires_at":2000});
    assert!(!oauth(&grant, 1000.).0);
    grant["saved_at"] = json!(1060);
    assert!(oauth(&grant, 1000.).0);
    assert!(!oauth(&grant, 1940.).0);
}
