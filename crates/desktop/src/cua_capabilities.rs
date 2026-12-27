use super::*;

#[derive(Default, Clone, Debug)]
pub struct CuaCapabilities {
    pub version: Option<String>,
    pub packed_isolated_browser: bool,
    pub scoped_browser_grants: bool,
    pub gpu_jpeg_desktop_state: bool,
    pub run_steps_continue_after_close: bool,
    pub background_tab_switch: bool,
    /// Product-scoped CLI grants alone never satisfy this requirement.
    pub exact_scope: bool,
    pub browser_steps: Vec<String>,
}
impl CuaCapabilities {
    pub fn parse(version: &str, tools: &[Value]) -> Self {
        let mut caps = Self::default();
        let v = version
            .trim()
            .strip_prefix("cua-driver ")
            .unwrap_or(version.trim());
        let v = v.strip_prefix('v').unwrap_or(v);
        let Ok(parts) = v
            .split('.')
            .map(str::parse::<u32>)
            .collect::<Result<Vec<_>, _>>()
        else {
            return caps;
        };
        if parts.len() != 3 {
            return caps;
        }
        caps.version = Some(v.into());
        if parts[0] == 0 && parts[1] < 87 {
            return caps;
        }
        let has = |name: &str| {
            tools
                .iter()
                .any(|t| t.as_str() == Some(name) || t["name"] == name)
        };
        let browser = tools.iter().find(|t| t["name"] == "browser");
        if let Some(tool) = browser {
            let p = &tool["inputSchema"]["properties"];
            if let Some(variants) = p["steps"]["items"]["oneOf"].as_array() {
                for variant in variants {
                    if let Some(name) = variant["required"][0].as_str() {
                        caps.browser_steps.push(name.into())
                    }
                }
            }
            caps.packed_isolated_browser =
                p["profile"].is_object() && caps.browser_steps.iter().any(|s| s == "navigate");
            caps.background_tab_switch = p["tab"].is_object() && p["window_id"].is_object();
        } else {
            caps.packed_isolated_browser = has("browser") || has("packed_isolated_browser");
            caps.background_tab_switch = has("browser") || has("background_tab_switch");
            if caps.packed_isolated_browser {
                caps.browser_steps = vec!["navigate".into(), "click".into(), "type".into()]
            }
        }
        caps.exact_scope = has("browser_grant_scope")
            && has("browser_revoke_grant")
            && has("browser_scoped_action");
        caps.scoped_browser_grants =
            caps.exact_scope || has("scoped_browser_grants") || has("browser_prepare");
        caps.gpu_jpeg_desktop_state = has("get_desktop_state") || has("gpu_jpeg_desktop_state");
        caps.run_steps_continue_after_close =
            has("run_steps") || has("run_steps_continue_after_close");
        caps
    }
    pub fn desktop_jpeg(
        &self,
        dimension: u32,
        quality: u8,
    ) -> Result<(&'static str, Value), String> {
        if !self.gpu_jpeg_desktop_state {
            return Err("unsupported_in_driver_version".into());
        }
        if !(1..=4096).contains(&dimension) || !(1..=95).contains(&quality) {
            return Err("invalid JPEG options".into());
        }
        Ok((
            "get_desktop_state",
            json!({"max_image_dimension":dimension,"screenshot_format":"jpeg","screenshot_quality":quality,"display_only":true}),
        ))
    }
    /// Packed MCP is started without --foreground or --allow-foreground.
    pub fn cua_tab_switch(&self, pid: u32, window: u64, tab: &str) -> Result<Value, String> {
        if !self.background_tab_switch {
            return Err("unsupported_in_driver_version".into());
        }
        if pid == 0
            || window == 0
            || tab.is_empty()
            || tab.len() > 128
            || tab.chars().any(char::is_control)
        {
            return Err("invalid tab binding".into());
        }
        Ok(json!({"pid":pid,"window_id":window,"tab":tab,"image":false}))
    }
}
pub fn probe_capabilities() -> CuaCapabilities {
    let client = CuaSessionClient::new_global(CuaTransport::default());
    let mut caps = client.capabilities().unwrap_or_default();
    let version =
        bounded(hidden(&driver_program()).arg("--version"), INIT_TIMEOUT, 128).unwrap_or_default();
    let list = bounded(
        hidden(&driver_program()).arg("list-tools"),
        INIT_TIMEOUT,
        65536,
    )
    .unwrap_or_default();
    let names = list
        .lines()
        .filter_map(|l| l.split_once(':').map(|(name, _)| json!(name)))
        .collect::<Vec<_>>();
    let legacy = CuaCapabilities::parse(&version, &names);
    if caps.version.is_none() {
        return legacy;
    }
    if caps.version == legacy.version {
        caps.gpu_jpeg_desktop_state |= legacy.gpu_jpeg_desktop_state;
        caps.run_steps_continue_after_close |= legacy.run_steps_continue_after_close;
        caps.scoped_browser_grants |= legacy.scoped_browser_grants;
    }
    caps
}
#[test]
fn version_and_tool_negotiation() {
    let tools = json!([
        "browser",
        "get_desktop_state",
        "run_steps",
        "browser_prepare"
    ]);
    let parse = |v| CuaCapabilities::parse(v, tools.as_array().unwrap());
    for v in ["0.86.0", "0.87", "0.87.0-rc", "unknown"] {
        assert!(!parse(v).packed_isolated_browser)
    }
    let c = parse("cua-driver 0.87.0");
    assert!(
        c.packed_isolated_browser
            && c.background_tab_switch
            && c.scoped_browser_grants
            && c.run_steps_continue_after_close
    );
    assert!(!c.exact_scope);
    assert_eq!(
        c.desktop_jpeg(1200, 85).unwrap().1["screenshot_format"],
        "jpeg"
    );
    assert!(c.desktop_jpeg(0, 96).is_err());
    assert_eq!(
        c.cua_tab_switch(1, 2, "t").unwrap(),
        json!({"pid":1,"window_id":2,"tab":"t","image":false})
    );
    assert!(!CuaCapabilities::parse("1.0.0", &[]).packed_isolated_browser);
}
