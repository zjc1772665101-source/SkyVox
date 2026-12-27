//! Browser actions use a separate packed session. Never fall back to the foreground,
//! an existing profile, caller JavaScript or arbitrary CDP.
use crate::cua::{compact, CuaCapabilities, CuaSessionClient, CuaTransport};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::{Duration, Instant},
};

const UNSUPPORTED: &str = "unsupported_in_driver_version";
#[cfg(test)]
#[path = "browser_scope_tests.rs"]
mod tests;
fn dangerous(s: &str) -> bool {
    let text = s
        .to_lowercase()
        .chars()
        .filter(|c| c.is_alphanumeric())
        .collect::<String>();
    [
        "password",
        "passwd",
        "pwd",
        "passcode",
        "otp",
        "creditcard",
        "cvv",
        "secret",
        "token",
        "支付",
        "付款",
        "转账",
        "购买",
        "下单",
        "密码",
        "口令",
        "验证码",
        "删除",
        "移除",
        "清空",
        "销毁",
        "格式化",
        "抹掉",
        "delete",
        "remove",
        "erase",
        "wipe",
        "format",
        "diskpart",
        "checkout",
        "purchase",
        "buy",
        "pay",
        "transfer",
        "placeorder",
        "destroy",
        "truncate",
        "dropdatabase",
        "rmrf",
    ]
    .iter()
    .any(|w| text.contains(w))
}
fn origin(url: &str) -> Result<&str, String> {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .ok_or("HTTP(S) required")?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let host = if let Some((host, port)) = authority.split_once(':') {
        if !matches!(port.parse::<u16>(), Ok(1..)) {
            return Err("invalid port".into());
        }
        host
    } else {
        authority
    };
    if host.len() > 253
        || host.split('.').any(|part| {
            part.is_empty()
                || part.len() > 63
                || part.starts_with('-')
                || part.ends_with('-')
                || !part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        || url.len() > 2048
        || url.contains('\\')
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err("invalid origin".into());
    }
    Ok(&url[..url.len() - rest.len() + authority.len()])
}
fn navigation(url: &str) -> Result<Value, String> {
    origin(url)?;
    if dangerous(url) || url.contains('%') {
        return Err("unsafe navigation".into());
    }
    Ok(json!({"navigate":url}))
}

#[derive(Debug)]
pub struct IsolatedBatch {
    pub profile_id: String,
    pub manifest_safe_view: bool,
    args: Value,
}
impl IsolatedBatch {
    pub fn arguments(&self) -> &Value {
        &self.args
    }
}
pub fn isolated_request(
    caps: &CuaCapabilities,
    url: &str,
    profile_id: &str,
    steps: &[Value],
) -> Result<IsolatedBatch, String> {
    if !caps.packed_isolated_browser {
        return Err(format!(
            "{UNSUPPORTED}: select WindowlessUia or IsolatedDesktop"
        ));
    }
    if !(1..=64).contains(&profile_id.len())
        || !profile_id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
        || steps.len() > 19
    {
        return Err("invalid temporary profile or step count".into());
    }
    let mut wire = vec![navigation(url)?];
    let mut query = None;
    for (i, step) in steps.iter().enumerate() {
        let obj = step.as_object().ok_or("invalid step")?;
        let op = step["op"].as_str().ok_or("missing op")?;
        let fields: &[&str] = match op {
            "navigate" => &["op", "url"],
            "click" | "wait_for" => &["op", "selector"],
            "set_value" | "select" => &["op", "selector", "value"],
            "extract" => &["op", "query"],
            _ => return Err("unsupported browser step".into()),
        };
        if obj.len() != fields.len()
            || fields.iter().any(|k| {
                step[*k].as_str().is_none_or(|s| {
                    s.is_empty()
                        || s.len() > 1024
                        || dangerous(s)
                        || s.chars().any(char::is_control)
                })
            })
        {
            return Err("unsafe browser step".into());
        }
        let selector = step["selector"].as_str().unwrap_or_default();
        if !selector.is_empty()
            && !selector
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"#._- ".contains(&b))
        {
            return Err("use a simple CSS selector".into());
        }
        let args = match op {
            "navigate" => navigation(step["url"].as_str().unwrap())?,
            "click" => json!({"click":{"selector":selector}}),
            "set_value" => {
                if selector.len() > 900 {
                    return Err("selector too long".into());
                }
                let guarded=format!("{selector}:is(textarea,input:not([type]),input[type=text],input[type=search],input[type=email]):not([autocomplete*=password i])");
                json!({"type":{"selector":guarded,"text":step["value"],"replace":true}})
            }
            "extract" => {
                if i + 1 != steps.len() || step["query"].as_str().unwrap().len() > 256 {
                    return Err("extract must be a final short query".into());
                }
                query = Some(step["query"].clone());
                continue;
            }
            "select" => json!({"select":{"selector":selector,"value":step["value"]}}),
            _ => json!({"wait_for":{"selector":selector}}),
        };
        if !caps.browser_steps.iter().any(|k| args.get(k).is_some()) {
            return Err(format!("{UNSUPPORTED}: {op}"));
        }
        wire.push(args);
    }
    // 'isolated:<id>' would persist a named profile. Keep correlation IDs local.
    // The pinned view is implicit. Additional wire properties are forbidden.
    let mut args = json!({"profile":"isolated","steps":wire,"image":false});
    if let Some(q) = query {
        args["query"] = q
    }
    Ok(IsolatedBatch {
        profile_id: profile_id.into(),
        manifest_safe_view: true,
        args,
    })
}
fn receipt(mut reply: Value, expected: usize) -> Result<Value, String> {
    compact(&mut reply, None);
    let meta = &reply["_meta"]["ai.cua/live"];
    let done = meta["completed"]
        .as_u64()
        .filter(|n| *n <= expected as u64)
        .ok_or("missing browser receipt")?;
    let ok = reply["isError"] == false
        && reply["error"].is_null()
        && meta["error"].is_null()
        && meta["missing_receipt"] == false
        && meta["requested"] == expected
        && done == expected as u64;
    let mut lines = vec![];
    if ok {
        if let Some(text) = reply["content"]
            .as_array()
            .and_then(|a| a.last())
            .filter(|v| v["type"] == "text")
            .and_then(|v| v["text"].as_str())
        {
            let body = text.split_once("\nText:\n").map_or(text, |(_, body)| body);
            for line in body.lines().map(str::trim).take(128) {
                if line.is_empty() || ["Tabs:", "URL:", "Title:", "Scroll:", "Accessibility:", "RootWebArea", "Text:", "Focused:", "Controls:", "(no page changes)", "(no changes)", "Loading…", "正在加载…", "No matches for "]
                    .iter().any(|prefix| line.starts_with(prefix)) {
                    continue;
                }
                if line.len() <= 512
                    && !dangerous(line)
                    && !line.contains("base64")
                    && !line.contains("://")
                    && !line.contains("Focused:")
                    && !line.contains("@(")
                    && !line.contains(['{', '}'])
                {
                    lines.push(line)
                }
                if lines.len() == 64 {
                    break;
                }
            }
        }
    }
    Ok(json!({"ok":ok,"completed":done,"view":lines}))
}
pub fn run_isolated_browser_steps(
    url: &str,
    profile_id: &str,
    steps: &[Value],
) -> Result<Value, String> {
    run_job(url, profile_id, steps, Arc::default())
}
pub fn run_job(
    url: &str,
    profile_id: &str,
    steps: &[Value],
    stop: Arc<AtomicBool>,
) -> Result<Value, String> {
    let client = CuaSessionClient::new_global(CuaTransport {
        allow_cli_fallback: false,
        ..Default::default()
    });
    run_session(&client, url, profile_id, steps, stop)
}
pub(crate) fn run_session(
    client: &CuaSessionClient,
    url: &str,
    profile_id: &str,
    steps: &[Value],
    stop: Arc<AtomicBool>,
) -> Result<Value, String> {
    if stop.load(std::sync::atomic::Ordering::Acquire) {
        return Err("cancelled".into());
    }
    let caps = client.capabilities()?;
    let batch = isolated_request(&caps, url, profile_id, steps)?;
    let reply = client.packed_call(&batch.args, stop.clone())?;
    let search = url.strip_prefix("https://www.bing.com/search?q=")
        .filter(|q| q.chars().all(|c| c.is_alphanumeric() || "+.-_".contains(c)))
        .map(|q| q.replace('+', " "));
    let verified_view = |reply:Value, expected| -> Result<Value,String> {
        let has_body = reply["content"].as_array().and_then(|a|a.last())
            .and_then(|v|v["text"].as_str()).is_some_and(|s|s.lines().any(|line|line.trim()=="Text:"));
        let mut result = receipt(reply, expected)?;
        if let Some(query) = &search {
            let lines = result["view"].as_array().unwrap();
            let snippet = has_body && lines.iter().filter_map(Value::as_str)
                .any(|text| text.chars().count() >= 20 && !query.eq_ignore_ascii_case(text));
            if !snippet { result["view"] = json!([]); }
        }
        Ok(result)
    };
    let mut result = verified_view(reply, batch.args["steps"].as_array().unwrap().len())?;
    // A navigation receipt can precede the document. Refresh the same isolated tab, never replay a step.
    if steps.is_empty() && result["ok"] == true {
        for delay in [450, 900, 1500, 2500] {
            if result["view"].as_array().is_some_and(|a| !a.is_empty()) { break; }
            for _ in 0..delay/50 {
                if stop.load(std::sync::atomic::Ordering::Acquire) { return Err("cancelled".into()); }
                std::thread::sleep(Duration::from_millis(50));
            }
            let mut args = json!({"profile":"isolated","image":false});
            if delay >= 1500 {
                if let Some(term) = search.as_ref().and_then(|q|q.split_whitespace().next()) { args["query"] = json!(term); }
            }
            let snapshot = client.packed_call(&args,stop.clone())?;
            let view = verified_view(snapshot, 0)?;
            if view["ok"] != true { return Err("invalid browser snapshot".into()); }
            result["view"] = view["view"].clone();
        }
    }
    if steps.is_empty() && result["view"].as_array().is_none_or(Vec::is_empty) {
        return Err("no verified web text".into());
    }
    Ok(result)
}

#[derive(Clone, Debug)]
pub struct ScopedBrowserGrant {
    pub grant_id: String,
    pub host_origin: String,
    pub tab_id_opt: Option<String>,
    pub pid: u32,
    pub window_id: u64,
    pub granted_at: Instant,
    pub expires_at_opt: Option<Instant>,
    pub active: bool,
}
/// Only use a host that checks the actual origin and tab atomically with dispatch.
/// Stock product-wide CLI grants are deliberately insufficient.
pub struct BrowserGrantManager {
    client: Arc<CuaSessionClient>,
    caps: CuaCapabilities,
    grants: Mutex<HashMap<String, ScopedBrowserGrant>>,
}
impl BrowserGrantManager {
    pub fn new(client: Arc<CuaSessionClient>) -> Result<Self, String> {
        let caps = client.capabilities()?;
        Ok(Self {
            client,
            caps,
            grants: Mutex::default(),
        })
    }
    fn send(&self, tool: &str, args: Value) -> Result<Value, String> {
        let raw = self
            .client
            .dispatch(tool, &args, Duration::from_secs(5))
            .map_err(|_| "scope request failed")?;
        let mut response: Value =
            serde_json::from_str(&raw).map_err(|_| "invalid scope response")?;
        if response["isError"] == true
            || !response["error"].is_null()
            || !response["structuredContent"]["error"].is_null()
            || response["structuredContent"]["ok"] != true
        {
            return Err("scope denied".into());
        }
        Ok(response["structuredContent"].take())
    }
    pub fn grant_scope(
        &self,
        host: &str,
        tab: Option<&str>,
        pid: u32,
        window: u64,
        ttl: Duration,
    ) -> Result<ScopedBrowserGrant, String> {
        if !self.caps.exact_scope {
            return Err(UNSUPPORTED.into());
        }
        if origin(host)? != host
            || pid == 0
            || window == 0
            || tab.is_some_and(|t| t.is_empty() || t.len() > 128 || t.chars().any(char::is_control))
            || !(1..=86400).contains(&ttl.as_secs())
        {
            return Err("invalid grant scope".into());
        }
        let mut grants = self.grants.lock().unwrap();
        let now = Instant::now();
        let scope = json!({"host_origin":host,"tab_id":tab,"pid":pid,"window_id":window,"ttl_seconds":ttl.as_secs()});
        let result = self.send("browser_grant_scope", scope.clone())?;
        let id = result["grant_id"]
            .as_str()
            .filter(|id| !id.is_empty() && !grants.contains_key(*id))
            .ok_or("invalid grant id")?;
        if result["scope"] != scope {
            let _ = self.send("browser_revoke_grant", json!({"grant_id":id}));
            return Err("scope mismatch".into());
        }
        let grant = ScopedBrowserGrant {
            grant_id: id.into(),
            host_origin: host.into(),
            tab_id_opt: tab.map(str::to_owned),
            pid,
            window_id: window,
            granted_at: now,
            expires_at_opt: Some(now + Duration::from_secs(ttl.as_secs())),
            active: true,
        };
        grants.insert(id.into(), grant.clone());
        Ok(grant)
    }
    pub fn authorize_action(
        &self,
        host: &str,
        tab: Option<&str>,
        window: u64,
    ) -> Result<ScopedBrowserGrant, String> {
        self.grants
            .lock()
            .unwrap()
            .values()
            .find(|g| {
                g.active
                    && g.window_id == window
                    && host == g.host_origin
                    && g.tab_id_opt.as_deref().is_none_or(|t| Some(t) == tab)
                    && g.expires_at_opt.is_none_or(|e| Instant::now() < e)
            })
            .cloned()
            .ok_or("browser scope denied".into())
    }
    pub fn switch_tab(&self, host: &str, tab: &str, window: u64) -> Result<(), String> {
        let grant = self.authorize_action(host, Some(tab), window)?;
        let action = self.caps.cua_tab_switch(grant.pid, window, tab)?;
        self.send(
            "browser_scoped_action",
            json!({"grant_id":grant.grant_id,"host_origin":host,"action":action}),
        )?;
        Ok(())
    }
    pub fn revoke_grant(&self, id: &str) -> Result<(), String> {
        self.revoke(Some(id))
    }
    pub fn revoke_all(&self) -> Result<(), String> {
        self.revoke(None)
    }
    fn revoke(&self, id: Option<&str>) -> Result<(), String> {
        let mut grants = self.grants.lock().unwrap();
        if id.is_some_and(|i| !grants.contains_key(i)) {
            return Err("unknown grant".into());
        }
        let mut pending = vec![];
        for grant in grants
            .values_mut()
            .filter(|g| id.is_none_or(|i| g.grant_id == i))
        {
            grant.active = false;
            pending.push((grant.grant_id.clone(), grant.window_id));
        }
        drop(grants);
        for (_, window) in &pending {
            self.client.invalidate_window(*window)
        }
        let mut status = Ok(());
        for (id, _) in pending {
            match self.send("browser_revoke_grant", json!({"grant_id":id})) {
                Err(e) => status = Err(e),
                Ok(_) => {
                    self.grants.lock().unwrap().remove(&id);
                }
            }
        }
        status
    }
}
