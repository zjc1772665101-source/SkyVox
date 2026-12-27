//! Expanded dark Control Hub (opened on click, never on hover): pure-logic state snapshot,
//! geometry layout, hit-testing, and inbox event builders for Brain & Controls sections.

use crate::hotkey::{HotkeyAction, HotkeyConfig};
use crate::island::RectF;
use crate::lang;
use crate::model_menu::{Act, Entry};
use std::sync::Arc;
use crate::motion::MouseGuard;
use crate::settings::{
    custom_stt_summary, AsrBackend, InteractionModeSetting, QwenIdlePolicy, UiSkin,
    DEFAULT_QWEN_IDLE_MINS,
};
use crate::wire::Json;
use serde_json::{json, Value};

/// Pre-formatted explainable execution receipt pushed via `POST /show {"receipt": {...}}`.
/// Pre-cached into `compact_line` before rendering so 120 fps frames allocate zero heap memory.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReceiptSummary {
    pub state: String,
    pub planner_calls: u32,
    pub write_attempts: u32,
    pub summary: String,
    pub reason: String,
    pub compact_line: String,
}

impl ReceiptSummary {
    /// Parse an `ExplainableReceipt` payload. Returns `None` on empty `{}` or `{"clear": true}`.
    pub fn from_value(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        if obj.is_empty() || obj.get("clear").and_then(Value::as_bool) == Some(true) {
            return None;
        }
        let state = obj
            .get("state")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let planner_calls = obj
            .get("planner_calls")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(u32::MAX as u64) as u32;
        let write_attempts = obj
            .get("write_attempts")
            .and_then(Value::as_u64)
            .unwrap_or(0)
            .min(u32::MAX as u64) as u32;
        let summary = obj
            .get("summary")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let reason = obj
            .get("reason")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();

        let zh = lang::code() == "zh";
        let state_norm = state.to_ascii_lowercase();
        let compact_line = if !summary.is_empty() && !reason.is_empty() {
            if summary.contains(&reason) {
                summary.clone()
            } else {
                format!("{summary} · {reason}")
            }
        } else if !summary.is_empty() {
            summary.clone()
        } else if !reason.is_empty() {
            reason.clone()
        } else if matches!(state_norm.as_str(), "localdone" | "local_done") {
            if zh {
                format!("本地完成 · 规划 {planner_calls} 次 · 按键 {write_attempts} 次")
            } else {
                format!("Local done · {planner_calls} plan · {write_attempts} input")
            }
        } else if matches!(state_norm.as_str(), "cancelled" | "canceled" | "aborted") {
            if zh { "已取消".into() } else { "Cancelled".into() }
        } else if !state.is_empty() {
            if zh {
                format!("{state} · 规划 {planner_calls} 次 · 按键 {write_attempts} 次")
            } else {
                format!("{state} · {planner_calls} plan · {write_attempts} input")
            }
        } else {
            return None;
        };

        Some(Self {
            state,
            planner_calls,
            write_attempts,
            summary,
            reason,
            compact_line,
        })
    }

    pub fn is_local_done(&self) -> bool {
        matches!(
            self.state.trim().to_ascii_lowercase().as_str(),
            "localdone" | "local_done" | "verified"
        )
        && self.planner_calls == 0
    }

    pub fn is_cancelled(&self) -> bool {
        matches!(
            self.state.trim().to_ascii_lowercase().as_str(),
            "cancelled" | "canceled" | "aborted" | "skipped"
        )
    }
}

/// Pre-formatted background shadow-worker jobs summary pushed via `POST /show {"bg_jobs": ...}`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BgJobsSummary {
    pub tasks: Vec<(u64, String)>,
    pub running: usize,
    pub label: String,
    pub first_job_id: Option<String>,
}

impl Default for BgJobsSummary {
    fn default() -> Self {
        Self {
            tasks: Vec::new(),
            running: 0,
            label: if lang::code() == "zh" {
                "后台分身：空闲".into()
            } else {
                "Background jobs: Idle".into()
            },
            first_job_id: None,
        }
    }
}

impl BgJobsSummary {
    pub fn from_value(v: &Value) -> Self {
        let zh = lang::code() == "zh";
        if v.is_null() {
            return Self::default();
        }
        let mut running = 0usize;
        let mut first_title = String::new();
        let mut first_job_id: Option<String> = None;

        let mut tasks = Vec::new();
        let mut inspect_list = |arr: &[Value],
                            running: &mut usize,
                            first_title: &mut String,
                            first_job_id: &mut Option<String>| {
            for item in arr {
                let status = item
                    .get("status")
                    .or_else(|| item.get("state"))
                    .and_then(Value::as_str)
                    .unwrap_or("running")
                    .trim()
                    .to_ascii_lowercase();
                let is_active = matches!(
                    status.as_str(),
                    "" | "running" | "active" | "queued" | "pending" | "working"
                );
                if is_active {
                    *running += 1;
                    if let (Some(number), Some(title)) = (item["number"].as_u64(), item["title"].as_str()) {
                        tasks.push((number,title.to_string()));
                    }
                    if first_title.is_empty() {
                        if let Some(t) = item
                            .get("title")
                            .or_else(|| item.get("summary"))
                            .or_else(|| item.get("label"))
                            .or_else(|| item.get("name"))
                            .and_then(Value::as_str)
                        {
                            *first_title = t.trim().to_string();
                        }
                    }
                    if first_job_id.is_none() {
                        if let Some(id) = item.get("id").and_then(Value::as_str) {
                            let id = id.trim();
                            if !id.is_empty() {
                                *first_job_id = Some(id.to_string());
                            }
                        }
                    }
                }
            }
        };

        if let Some(arr) = v.as_array() {
            inspect_list(arr, &mut running, &mut first_title, &mut first_job_id);
        } else if let Some(obj) = v.as_object() {
            if let Some(arr) = obj.get("jobs").and_then(Value::as_array) {
                inspect_list(arr, &mut running, &mut first_title, &mut first_job_id);
            }
            if running == 0 {
                running = obj.get("running").and_then(Value::as_u64).unwrap_or(0) as usize;
            }
            if first_title.is_empty() {
                if let Some(s) = obj
                    .get("summary")
                    .or_else(|| obj.get("status"))
                    .or_else(|| obj.get("label"))
                    .and_then(Value::as_str)
                {
                    first_title = s.trim().to_string();
                }
            }
            if first_job_id.is_none() {
                first_job_id = obj
                    .get("job_id")
                    .or_else(|| obj.get("id"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string);
            }
        }

        let label = if running == 0 {
            if zh {
                "后台分身：空闲".into()
            } else {
                "Background jobs: Idle".into()
            }
        } else if first_title.is_empty() {
            if zh {
                format!("后台分身：{running} 个运行中")
            } else {
                format!("Background jobs: {running} running")
            }
        } else if zh {
            format!("后台分身：{running} 个运行中 · {first_title}")
        } else {
            format!("Background jobs: {running} running · {first_title}")
        };

        Self {
            running,
            label,
            first_job_id,
            tasks,
        }
    }
}

/// Formats `diagnostics_snapshot()` JSON into a concise localized health summary line.
pub fn format_diagnostics_summary(diag: &Value) -> String {
    let zh = lang::code() == "zh";
    let mic = diag.get("microphone").and_then(Value::as_bool).unwrap_or(false);
    let uia = diag.get("uia_controls").and_then(Value::as_bool).unwrap_or(false);
    let monitors = diag.get("monitors_count").and_then(Value::as_u64).unwrap_or(1);
    let privacy = diag.get("privacy_blackout").and_then(Value::as_bool).unwrap_or(true);
    let single = diag.get("single_window_active").and_then(Value::as_bool).unwrap_or(false);

    let mut parts = Vec::with_capacity(5);
    if zh {
        parts.push(if mic { "麦克风正常".into() } else { "麦克风不可用".into() });
        parts.push(if uia { "UIA 就绪".into() } else { "UIA 未就绪".into() });
        parts.push(format!("多屏 {monitors} 块"));
        parts.push(if privacy { "隐私打码已开".into() } else { "隐私打码已关".into() });
        if single {
            parts.push("单窗已锁".into());
        }
    } else {
        parts.push(if mic { "Mic OK".into() } else { "Mic missing".into() });
        parts.push(if uia { "UIA ready".into() } else { "UIA offline".into() });
        parts.push(format!("{monitors} display(s)"));
        parts.push(if privacy { "Blackout on".into() } else { "Blackout off".into() });
        if single {
            parts.push("1-Window locked".into());
        }
    }
    parts.join(" · ")
}

pub use crate::model_menu::ReasoningLevel;

/// Snapshot of runtime & provider state rendered inside the Expanded Hub.
#[derive(Clone, PartialEq)]
pub struct HubSnapshot {
    pub nav: HubNav,
    pub models: Arc<Vec<Entry>>,
    pub island_shown: bool,
    pub available: [bool; 5],
    pub available_alt: [bool; 5],
    pub connected: bool,
    pub model_name: String,
    pub memory_status: &'static str,
    pub provider_id: String,
    pub account_note: String,
    pub reasoning: ReasoningLevel,
    pub fast: bool,
    pub supports_brain_tuning: bool,
    pub always: bool,
    pub listening: bool,
    pub mouse_guard: MouseGuard,
    pub hotkeys: HotkeyConfig,
    pub panel_shown: bool,
    pub asr_backend: AsrBackend,
    pub custom_stt_url: String,
    pub custom_stt_model: String,
    pub custom_stt_key: String,
    pub qwen_idle_policy: QwenIdlePolicy,
    pub qwen_directml: bool,
    pub qwen_idle_mins: u16,
    pub skin: UiSkin,
    pub glass_ocean: bool,
    pub interaction_mode: InteractionModeSetting,
    pub privacy_blackout: bool,
    pub no_shots: bool,
    pub earcons_enabled: bool,
    pub tts_enabled: bool,
    pub single_window_locked: bool,
    pub single_window_title: String,
    pub diagnostics_summary: String,
    pub last_receipt: Option<ReceiptSummary>,
    pub bg_jobs: BgJobsSummary,
    pub update_available: Option<String>,
}

impl Default for HubSnapshot {
    fn default() -> Self {
        Self {
            nav: HubNav::default(),
            models: Arc::default(),
            island_shown: true,
            available: [true; 5],
            available_alt: [true; 5],
            connected: false,
            model_name: String::new(),
            memory_status: "总结时间与隐私",
            provider_id: String::new(),
            account_note: String::new(),
            reasoning: ReasoningLevel::Low,
            fast: false,
            supports_brain_tuning: false,
            always: true,
            listening: false,
            mouse_guard: MouseGuard::default(),
            hotkeys: HotkeyConfig::default(),
            panel_shown: false,
            asr_backend: AsrBackend::default(),
            custom_stt_url: String::new(),
            custom_stt_model: String::new(),
            custom_stt_key: String::new(),
            qwen_idle_policy: QwenIdlePolicy::default(),
            qwen_directml: false,
            qwen_idle_mins: DEFAULT_QWEN_IDLE_MINS,
            skin: UiSkin::default(),
            glass_ocean: true,
            interaction_mode: InteractionModeSetting::default(),
            privacy_blackout: true,
            no_shots: false,
            earcons_enabled: true,
            tts_enabled: false,
            single_window_locked: false,
            single_window_title: String::new(),
            diagnostics_summary: String::new(),
            last_receipt: None,
            bg_jobs: BgJobsSummary::default(),
            update_available: None,
        }
    }
}

impl HubSnapshot {
    /// Derives the hub snapshot from core's `providers` status JSON plus local agent state.
    pub fn from_providers(
        providers: &Json,
        connected: bool,
        always: bool,
        listening: bool,
        mouse_guard: MouseGuard,
        hotkeys: HotkeyConfig,
        panel_shown: bool,
    ) -> Self {
        let mut snap = Self::from_cached(
            providers, Arc::new(crate::model_menu::entries(providers)), connected,
            always, listening, mouse_guard, hotkeys, panel_shown,
        );
        let mut seen = crate::hotkey::Bindings::default();
        snap.available = HotkeyAction::ALL.map(|a| {
            snap.hotkeys
                .parsed(a)
                .is_ok_and(|spec| seen.bind_slot(a, crate::hotkey::HotkeySlot::Primary, spec).is_ok())
        });
        snap.available_alt = HotkeyAction::ALL.map(|a| {
            match snap.hotkeys.parsed_slot(a, crate::hotkey::HotkeySlot::Secondary) {
                None => true,
                Some(Ok(spec)) => seen.bind_slot(a, crate::hotkey::HotkeySlot::Secondary, spec).is_ok(),
                Some(Err(_)) => false,
            }
        });
        snap
    }

    pub(crate) fn from_cached(
        st: &Json,
        models: Arc<Vec<Entry>>,
        connected: bool,
        always: bool,
        listening: bool,
        mouse_guard: MouseGuard,
        hotkeys: HotkeyConfig,
        panel_shown: bool,
    ) -> Self {
        let model_name = st
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let provider_id = st
            .get("use")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        let signed_in = st
            .get("account")
            .and_then(|a| a.get("signed_in"))
            .and_then(Value::as_bool)
            == Some(true);
        let account_note = if signed_in {
            st.get("account")
                .and_then(|a| a.get("email"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        } else {
            st.get("note")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string()
        };
        let reasoning_raw = st.get("reasoning").and_then(Value::as_str).unwrap_or("low");
        let fast = st.get("speed").and_then(Value::as_str) == Some("priority");
        // Show interactive tuning whenever ChatGPT is active & signed in, or provider exposes reasoning.
        let supports_brain_tuning =
            (provider_id == "chatgpt" && signed_in) || st.get("reasoning").is_some();

        Self {
            models,
            connected,
            model_name,
            provider_id,
            account_note,
            reasoning: ReasoningLevel::parse(reasoning_raw),
            fast,
            supports_brain_tuning,
            always,
            listening,
            mouse_guard,
            hotkeys,
            panel_shown,
            ..Self::default()
        }
    }

    pub fn display_model(&self) -> String {
        if !self.model_name.is_empty() {
            self.model_name.clone()
        } else if self.connected {
            lang::tr("No model selected", &[])
        } else {
            lang::tr("Core not connected", &[])
        }
    }
}

#[derive(Default, Clone, Copy, PartialEq, Eq, Debug)]
pub enum HubPage {
    #[default]
    Main,
    More,
    Models,
}

#[derive(Default, Clone, PartialEq)]
pub struct HubNav {
    pub page: HubPage,
    pub scroll: f64,
    path: Vec<(usize, String, f64)>,
    more_scroll: f64,
    from_main: bool,
}

impl HubNav {
    pub fn current_title(&self) -> Option<&str> {
        self.path.last().map(|p| p.1.as_str())
    }
}

pub fn guard_description(mode: MouseGuard) -> String {
    match mode {
        MouseGuard::Coexist => {
            if lang::code() == "zh" {
                "自由共用鼠标，操作时瞬借瞬还；仅按 Esc 或停止键中断。".into()
            } else {
                "Share the mouse freely; SkyVox borrows and returns it. Press Esc or Stop to halt."
                    .into()
            }
        }
        MouseGuard::ClickOnly => lang::tr("Movement is ignored. Click or press a key to take over.", &[]),
        MouseGuard::Relaxed => lang::tr("Small bumps are ignored. Move farther or click to take over.", &[]),
        MouseGuard::Strict => lang::tr("Any mouse movement pauses the agent and returns control.", &[]),
    }
}

pub fn hotkey_label(action: HotkeyAction) -> String {
    match action {
        HotkeyAction::Listen => lang::tr("Talk", &[]),
        HotkeyAction::AlwaysListen => lang::tr("Always listen", &[]),
        HotkeyAction::Stop => lang::tr("Stop", &[]),
        HotkeyAction::Panel => lang::tr("Chat panel", &[]),
        HotkeyAction::Quick => lang::tr("Text input", &[]),
    }
}

pub fn talk_hint() -> String {
    lang::tr("Tap to toggle or hold to talk · Click a shortcut to record", &[])
}

impl HubSnapshot {
    pub fn entries(&self) -> Option<&[Entry]> {
        let mut entries = self.models.as_slice();
        for (index, name, _) in &self.nav.path {
            match entries.get(*index) {
                Some(Entry::Sub { entries: child, title, .. }) if name == title => entries = child,
                _ => return None,
            }
        }
        Some(entries)
    }

    pub fn refresh_from(&mut self, mut fresh: Self) -> bool {
        let changed = !Arc::ptr_eq(&self.models, &fresh.models);
        fresh.nav = std::mem::take(&mut self.nav);
        if changed && fresh.entries().is_none() {
            fresh.nav.path.clear();
            fresh.nav.scroll = 0.0;
        }
        *self = fresh;
        changed
    }

    pub fn title(&self) -> String {
        match self.nav.page {
            HubPage::Main => {
                if lang::code() == "zh" {
                    "SkyVox 控制中心".into()
                } else {
                    "SkyVox Control Center".into()
                }
            }
            HubPage::More => lang::tr("More settings", &[]),
            HubPage::Models => self.nav.current_title().map(str::to_owned)
                .unwrap_or_else(|| lang::tr("Models and providers", &[])),
        }
    }

    pub fn navigate(&mut self, hit: HubHit) -> Option<Act> {
        use HubPage::*;
        let mut offset = 0.0;
        match (self.nav.page, hit) {
            (Main, HubHit::MoreMenu) => self.nav.page = More,
            (More, HubHit::Back) => self.nav.page = Main,
            (Main | More, HubHit::Models) => {
                self.nav.from_main = self.nav.page == Main;
                self.nav.more_scroll = self.nav.scroll;
                self.nav.page = Models;
            }
            (Models, HubHit::Back) => {
                if let Some((_, _, scroll)) = self.nav.path.pop() {
                    offset = scroll;
                } else {
                    self.nav.page = if self.nav.from_main { Main } else { More };
                    offset = self.nav.more_scroll;
                }
            }
            (Models, HubHit::Model(i)) => match self.entries()?.get(i)? {
                Entry::Sub { title, .. } => self.nav.path.push((i, title.clone(), self.nav.scroll)),
                Entry::Item { act, .. } => return act.clone(),
                _ => return None,
            },
            _ => return None,
        }
        self.nav.scroll = offset;
        None
    }
}

#[derive(Clone, Debug)]
pub struct SettingRow {
    pub rect: RectF,
    pub hit: Option<HubHit>,
    pub title: String,
    pub detail: String,
    pub checked: bool,
    pub warning: bool,
    pub is_note: bool,
}

pub struct SettingsLayout {
    skin: UiSkin,
    pub back: RectF,
    pub close: RectF,
    pub viewport: RectF,
    pub hint_bar: RectF,
    pub asr_segs: Option<[(AsrBackend, RectF); 4]>,
    pub qwen_idle_segs: Option<[(QwenIdlePolicy, RectF); 3]>,
    pub interaction_mode_segs: Option<[(InteractionModeSetting, RectF); 3]>,
    pub skin_segs: Option<[(UiSkin, RectF); 2]>,
    pub ocean_toggle: Option<RectF>,
    pub hotkey_alt_btns: Option<[(HotkeyAction, RectF); 5]>,
    pub rows: Vec<SettingRow>,
    pub max_scroll: f64,
    pub offset: f64,
}

fn settings_hint_bar(skin: UiSkin, width: f64, height: f64, viewport: RectF) -> RectF {
    let (pad_x, bottom_margin) = if skin == UiSkin::LiquidGlass {
        (22.0, 18.0)
    } else {
        (16.0, 12.0)
    };
    let h = 22.0;
    let y = height - bottom_margin - h;
    if y < viewport.y + 4.0 {
        RectF {
            x: pad_x,
            y: viewport.y,
            w: (width - pad_x * 2.0).max(0.0),
            h: 0.0,
        }
    } else {
        RectF {
            x: pad_x,
            y,
            w: (width - pad_x * 2.0).max(0.0),
            h,
        }
    }
}

const HOTKEY_ALT_W: f64 = 126.0;
const HOTKEY_ALT_GAP: f64 = 6.0;

pub fn shortcut_text(raw: &str) -> String {
    if raw.len() <= 17 { return raw.into(); }
    raw.replace("Backspace", "Bksp").replace("PageDown", "PgDn")
        .replace("PageUp", "PgUp").replace("Delete", "Del").replace("Insert", "Ins")
        .replace("Ctrl+", "C+").replace("Alt+", "A+").replace("Shift+", "S+").replace("Win+", "W+")
}

pub fn secondary_label(raw: &str, zh: bool, warn: bool) -> String {
    if raw.is_empty() {
        return if zh { "+ 副键".into() } else { "+ Secondary".into() };
    }
    if warn {
        return if zh { "⚠ 副键不可用".into() } else { "⚠ Unavailable".into() };
    }
    shortcut_text(raw)
}

impl SettingsLayout {
    pub fn compute(width: f64, height: f64, snap: &HubSnapshot) -> Self {
        let glass = snap.skin == UiSkin::LiquidGlass;
        let back = if glass { RectF { x: 17.0, y: 12.0, w: 68.0, h: 32.0 } } else { RectF { x: 16.0, y: 9.0, w: 76.0, h: 28.0 } };
        let close = HubLayout::compute(width).close_btn;
        let viewport = if glass {
            RectF { x: 22.0, y: 58.0, w: (width - 44.0).max(1.0), h: (height - 106.0).max(0.0) }
        } else {
            RectF { x: 16.0, y: 46.0, w: (width - 32.0).max(1.0), h: (height - 88.0).max(0.0) }
        };
        let hint_bar = settings_hint_bar(snap.skin, width, height, viewport);
        let mut rows = Vec::new();
        let mut asr_segs = None;
        let mut qwen_idle_segs = None;
        let mut interaction_mode_segs = None;
        let mut skin_segs = None;
        let mut ocean_toggle = None;
        let mut hotkey_alt_btns = None;
        let mut y = viewport.y;
        let add = |rows: &mut Vec<SettingRow>, y: &mut f64, hit, title: String, detail: String, checked, warning, is_note, h, gap| {
            let (h, gap) = if glass {
                match hit {
                    Some(HubHit::Models | HubHit::Memory | HubHit::EditInstructions) => (30.0, 6.0),
                    Some(HubHit::ResetHotkeys) => (24.0, 8.0),
                    Some(
                        HubHit::ToggleIsland
                        | HubHit::TogglePanel
                        | HubHit::ResetPosition
                        | HubHit::CheckUpdate
                        | HubHit::TogglePrivacyBlackout
                        | HubHit::ToggleNoShots
                        | HubHit::ToggleEarcons
                        | HubHit::ToggleTts
                        | HubHit::ToggleSingleWindow
                        | HubHit::RunDiagnostics
                        | HubHit::StopBgJobs,
                    ) => (26.0, 3.0),
                    _ if snap.nav.page == HubPage::Models => (h + 6.0, gap + 2.0),
                    _ => (h, gap),
                }
            } else { (h, gap) };
            let rect = RectF { x: viewport.x, y: *y, w: viewport.w, h };
            rows.push(SettingRow { rect, hit, title, detail, checked, warning, is_note });
            *y += h + gap;
        };
        use HubHit::*;
        match snap.nav.page {
            HubPage::More => {
                let zh = lang::code() == "zh";
                add(&mut rows, &mut y, Some(Models), lang::tr("Models and providers", &[]),
                    format!("{}  ›", snap.display_model()), false, false, false, 28.0, 3.0);
                add(&mut rows, &mut y, Some(Memory), if zh { "记忆与个性化".into() } else { "Memory & personalization".into() },
                    format!("{}  ›", snap.memory_status), false, false, false, 28.0, 3.0);
                add(&mut rows, &mut y, Some(EditInstructions), if zh { "自定义指令".into() } else { "Custom instructions".into() },
                    if zh { "主助手与后台分身共用  ›".into() } else { "Shared preferences  ›".into() }, false, false, false, 28.0, 3.0);
                add(&mut rows, &mut y, None, if zh { "语音识别与播报".into() } else { "Speech recognition and audio".into() },
                    String::new(), false, false, false, 18.0, 2.0);
                let seg_w = viewport.w / 4.0;
                let seg_h = if glass { 29.0 } else { 26.0 };
                asr_segs = Some([
                    (crate::settings::AsrBackend::XAsrOffline, RectF { x: viewport.x, y, w: seg_w, h: seg_h }),
                    (crate::settings::AsrBackend::XAsrStream, RectF { x: viewport.x + seg_w, y, w: seg_w, h: seg_h }),
                    (crate::settings::AsrBackend::Qwen3Torch, RectF { x: viewport.x + seg_w * 2.0, y, w: seg_w, h: seg_h }),
                    (crate::settings::AsrBackend::CustomApi, RectF { x: viewport.x + seg_w * 3.0, y, w: seg_w, h: seg_h }),
                ]);
                y += seg_h + 3.0;
                let qwen = snap.asr_backend == crate::settings::AsrBackend::Qwen3Torch && !snap.qwen_directml;
                let asr_info = if qwen {
                    if zh { "Qwen3 空闲显存".into() } else { "Qwen3 idle VRAM".into() }
                } else if snap.asr_backend == crate::settings::AsrBackend::Qwen3Torch {
                    if zh { "DirectML · 显存管理仅适用于 PyTorch".into() }
                    else { "DirectML · Idle controls require PyTorch".into() }
                } else if snap.asr_backend == crate::settings::AsrBackend::CustomApi {
                    custom_stt_summary(&snap.custom_stt_url, &snap.custom_stt_model, &snap.custom_stt_key)
                } else { snap.asr_backend.description().to_string() };
                add(&mut rows, &mut y, None, asr_info, String::new(), false, false, true, 22.0, if glass { 7.0 } else { 3.0 });
                if qwen {
                    let q_seg_w = viewport.w / 3.0;
                    qwen_idle_segs = Some([
                        (crate::settings::QwenIdlePolicy::KeepInVram, RectF { x: viewport.x, y, w: q_seg_w, h: seg_h }),
                        (crate::settings::QwenIdlePolicy::OffloadToRam, RectF { x: viewport.x + q_seg_w, y, w: q_seg_w, h: seg_h }),
                        (crate::settings::QwenIdlePolicy::FullUnload, RectF { x: viewport.x + q_seg_w * 2.0, y, w: q_seg_w, h: seg_h }),
                    ]);
                    y += seg_h + 3.0;
                    let mins_cta = if snap.qwen_idle_policy == crate::settings::QwenIdlePolicy::KeepInVram {
                        if zh { "不自动卸载".into() } else { "Always on".into() }
                    } else if zh {
                        format!("空闲 {} 分钟 ↻", snap.qwen_idle_mins)
                    } else {
                        format!("Idle {} min ↻", snap.qwen_idle_mins)
                    };
                    add(
                        &mut rows,
                        &mut y,
                        (snap.qwen_idle_policy != crate::settings::QwenIdlePolicy::KeepInVram).then_some(CycleQwenIdleMins),
                        snap.qwen_idle_policy.description(snap.qwen_idle_mins),
                        mins_cta,
                        false,
                        false,
                        true,
                        22.0,
                        3.0,
                    );
                }
                let pair_step = if glass { 29.0 } else { 27.0 };
                let row_audio_y = y;
                add(
                    &mut rows,
                    &mut y,
                    Some(ToggleEarcons),
                    if zh { "轻提示音".into() } else { "Soft earcons".into() },
                    String::new(),
                    snap.earcons_enabled,
                    false,
                    false,
                    24.0,
                    3.0,
                );
                y = row_audio_y;
                add(
                    &mut rows,
                    &mut y,
                    Some(ToggleTts),
                    if zh { "语音播报".into() } else { "Voice brief".into() },
                    String::new(),
                    snap.tts_enabled,
                    false,
                    false,
                    24.0,
                    3.0,
                );
                y = row_audio_y + pair_step;
                add(&mut rows, &mut y, None, lang::tr("Global hotkeys", &[]), String::new(), false, false, false, 18.0, 2.0);
                let hk_order = [
                    HotkeyAction::Listen,
                    HotkeyAction::AlwaysListen,
                    HotkeyAction::Stop,
                    HotkeyAction::Quick,
                    HotkeyAction::Panel,
                ];
                let primary_w = (viewport.w - HOTKEY_ALT_W - HOTKEY_ALT_GAP).max(120.0);
                let mut alt_rects = [(HotkeyAction::Listen, RectF { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }); 5];
                for (idx, action) in hk_order.into_iter().enumerate() {
                    let ok = snap.available[action as usize];
                    let state = if ok { lang::tr("Available", &[]) }
                        else if snap.hotkeys.parsed(action).ok().and_then(|spec| snap.hotkeys.conflict_for(action, spec)).is_some() {
                            lang::tr("Conflict", &[])
                        } else { lang::tr("Unavailable", &[]) };
                    let row_y = y;
                    let row_h = if glass { 24.0 } else { 23.0 };
                    rows.push(SettingRow {
                        rect: RectF { x: viewport.x, y: row_y, w: primary_w, h: row_h },
                        hit: Some(Hotkey(action)),
                        title: hotkey_label(action),
                        detail: if ok {
                            crate::island::ascii::hotkey_badge(&shortcut_text(snap.hotkeys.get(action)))
                        } else {
                            format!("[ ! ] {state}")
                        },
                        checked: false,
                        warning: !ok,
                        is_note: false,
                    });
                    alt_rects[idx] = (
                        action,
                        RectF {
                            x: viewport.x + primary_w + HOTKEY_ALT_GAP,
                            y: row_y,
                            w: HOTKEY_ALT_W,
                            h: row_h,
                        },
                    );
                    y += row_h + 2.0;
                }
                hotkey_alt_btns = Some(alt_rects);
                add(&mut rows, &mut y, Some(ResetHotkeys), lang::tr("Reset global hotkeys to defaults", &[]),
                    "↺".into(), false, false, false, 22.0, 3.0);
                add(&mut rows, &mut y, None, if zh { "外观与工作区".into() } else { "Appearance & workspace".into() },
                    String::new(), false, false, false, 18.0, 2.0);
                if glass {
                    let half = (viewport.w - HOTKEY_ALT_GAP).max(2.0) / 2.0;
                    let skin_seg_w = half / 2.0;
                    skin_segs = Some([
                        (UiSkin::Ascii, RectF { x: viewport.x, y, w: skin_seg_w, h: seg_h }),
                        (UiSkin::LiquidGlass, RectF { x: viewport.x + skin_seg_w, y, w: skin_seg_w, h: seg_h }),
                    ]);
                    ocean_toggle = Some(RectF {
                        x: viewport.x + half + HOTKEY_ALT_GAP,
                        y,
                        w: half,
                        h: seg_h,
                    });
                } else {
                    let skin_seg_w = viewport.w / 2.0;
                    skin_segs = Some([
                        (UiSkin::Ascii, RectF { x: viewport.x, y, w: skin_seg_w, h: seg_h }),
                        (UiSkin::LiquidGlass, RectF { x: viewport.x + skin_seg_w, y, w: skin_seg_w, h: seg_h }),
                    ]);
                }
                y += seg_h + 3.0;
                let workspace_y = y;
                add(&mut rows, &mut y, Some(ToggleIsland), lang::tr("Show top island", &[]), String::new(), snap.island_shown, false, false, 24.0, 3.0);
                y = workspace_y;
                add(&mut rows, &mut y, Some(TogglePanel), lang::tr("Show chat history", &[]), String::new(), snap.panel_shown, false, false, 24.0, 3.0);
                add(&mut rows, &mut y, Some(ResetPosition), lang::tr("Move island to top center", &[]), "↑".into(), false, false, false, 24.0, 3.0);
                let (upd_title, upd_detail) = match &snap.update_available {
                    Some(ver) => (
                        if zh { format!("发现新版本 {ver}") } else { format!("Update available: {ver}") },
                        if zh { "一键升级  ›".into() } else { "Update now  ›".into() },
                    ),
                    None => (
                        if zh { "检查更新".into() } else { "Check for updates".into() },
                        format!("v{}  ›", env!("CARGO_PKG_VERSION")),
                    ),
                };
                y = workspace_y + if glass { 29.0 } else { 27.0 };
                add(&mut rows, &mut y, Some(CheckUpdate), upd_title, upd_detail, false, false, false, 24.0, 3.0);

                // Interaction mode, privacy, single-window scope, diagnostics & bg jobs
                add(
                    &mut rows,
                    &mut y,
                    None,
                    if zh { "交互与隐私".into() } else { "Interaction & privacy".into() },
                    String::new(),
                    false,
                    false,
                    false,
                    18.0,
                    2.0,
                );
                let mode_seg_w = viewport.w / 3.0;
                interaction_mode_segs = Some([
                    (InteractionModeSetting::Command, RectF { x: viewport.x, y, w: mode_seg_w, h: seg_h }),
                    (InteractionModeSetting::Dictation, RectF { x: viewport.x + mode_seg_w, y, w: mode_seg_w, h: seg_h }),
                    (InteractionModeSetting::Guide, RectF { x: viewport.x + mode_seg_w * 2.0, y, w: mode_seg_w, h: seg_h }),
                ]);
                y += seg_h + 3.0;

                let row_privacy_y = y;
                add(
                    &mut rows,
                    &mut y,
                    Some(TogglePrivacyBlackout),
                    if zh { "隐私打码".into() } else { "Privacy blackout".into() },
                    String::new(),
                    snap.privacy_blackout,
                    false,
                    false,
                    24.0,
                    3.0,
                );
                y = row_privacy_y;
                add(
                    &mut rows,
                    &mut y,
                    Some(ToggleNoShots),
                    if zh { "无图留存".into() } else { "Don't save shots".into() },
                    String::new(),
                    snap.no_shots,
                    false,
                    false,
                    24.0,
                    3.0,
                );
                y = row_privacy_y + pair_step;

                let row_ops_y = y;
                let single_title = if snap.single_window_locked {
                    if zh { "解除单窗".into() } else { "Unlock window".into() }
                } else if zh {
                    "锁定单窗".into()
                } else {
                    "Lock 1 window".into()
                };
                add(
                    &mut rows,
                    &mut y,
                    Some(ToggleSingleWindow),
                    single_title,
                    String::new(),
                    snap.single_window_locked,
                    false,
                    false,
                    24.0,
                    3.0,
                );
                y = row_ops_y;
                add(
                    &mut rows,
                    &mut y,
                    Some(RunDiagnostics),
                    if zh { "运行体检".into() } else { "Run diagnostics".into() },
                    if zh { "检测 ›".into() } else { "Check ›".into() },
                    false,
                    false,
                    false,
                    24.0,
                    3.0,
                );
                y = row_ops_y + pair_step;

                let bg_cta = if snap.bg_jobs.running > 0 {
                    if zh { "管理".into() } else { "Manage".into() }
                } else if zh {
                    "新建".into()
                } else {
                    "New".into()
                };
                add(
                    &mut rows,
                    &mut y,
                    Some(StopBgJobs),
                    snap.bg_jobs.label.clone(),
                    bg_cta,
                    snap.bg_jobs.running > 0,
                    false,
                    true,
                    22.0,
                    3.0,
                );

                if !snap.diagnostics_summary.is_empty() {
                    add(
                        &mut rows,
                        &mut y,
                        None,
                        snap.diagnostics_summary.clone(),
                        String::new(),
                        false,
                        false,
                        true,
                        20.0,
                        2.0,
                    );
                }
                if let Some(ref receipt) = snap.last_receipt {
                    if !receipt.compact_line.is_empty() {
                        add(
                            &mut rows,
                            &mut y,
                            None,
                            receipt.compact_line.clone(),
                            String::new(),
                            false,
                            false,
                            true,
                            20.0,
                            2.0,
                        );
                    }
                }
            }
            HubPage::Models => {
                let entries = snap.entries().unwrap_or_default();
                if entries.is_empty() {
                    add(&mut rows, &mut y, None, snap.display_model(), String::new(), false, false, false, 32.0, 4.0);
                }
                for (i, entry) in entries.iter().enumerate() {
                    match entry {
                        Entry::Sub { title, checked, .. } =>
                            add(&mut rows, &mut y, Some(Model(i)), crate::island::ascii::rebrand(title), "›".into(), *checked, false, false, 36.0, 4.0),
                        Entry::Item { title, checked, act } =>
                            add(&mut rows, &mut y, act.as_ref().map(|_| Model(i)), crate::island::ascii::rebrand(title), String::new(), *checked, false, false, 34.0, 4.0),
                        Entry::Header(t) | Entry::Text { text: t, .. } =>
                            add(&mut rows, &mut y, None, crate::island::ascii::rebrand(t), String::new(), false, false, false, 26.0, 4.0),
                        Entry::Separator => add(&mut rows, &mut y, None, String::new(), String::new(), false, false, false, 6.0, 4.0),
                    }
                }
            }
            HubPage::Main => {}
        }
        let mut layout = Self {
            skin: snap.skin,
            back,
            close,
            viewport,
            hint_bar,
            asr_segs,
            qwen_idle_segs,
            interaction_mode_segs,
            skin_segs,
            ocean_toggle,
            hotkey_alt_btns,
            rows,
            max_scroll: 0.0,
            offset: 0.0,
        };
        layout.resize(width, height, snap.nav.scroll);
        layout
    }

    /// During spring transitions only geometry changes. Keep translated rows intact.
    pub fn resize(&mut self, width: f64, height: f64, scroll: f64) {
        if self.skin == UiSkin::LiquidGlass {
            self.close = HubLayout::for_skin(width, UiSkin::LiquidGlass).close_btn;
            self.viewport.w = (width - 44.0).max(1.0);
            self.viewport.h = (height - 106.0).max(0.0);
        } else {
            self.close = HubLayout::compute(width).close_btn;
            self.viewport.w = (width - 32.0).max(1.0);
            self.viewport.h = (height - 88.0).max(0.0);
        }
        self.hint_bar = settings_hint_bar(self.skin, width, height, self.viewport);
        let content = self.rows.last().map_or(0.0, |r| r.rect.y + r.rect.h + self.offset - self.viewport.y);
        self.max_scroll = (content - self.viewport.h).max(0.0);
        let offset = scroll.clamp(0.0, self.max_scroll);
        let dy = self.offset - offset;
        let primary_w = (self.viewport.w - HOTKEY_ALT_W - HOTKEY_ALT_GAP).max(120.0);
        for row in &mut self.rows {
            row.rect.y += dy;
            row.rect.w = if self.skin_segs.is_some()
                && matches!(
                    row.hit,
                    Some(
                        HubHit::ToggleIsland
                        | HubHit::TogglePanel
                        | HubHit::ResetPosition
                        | HubHit::CheckUpdate
                        | HubHit::TogglePrivacyBlackout
                        | HubHit::ToggleNoShots
                        | HubHit::ToggleEarcons
                        | HubHit::ToggleTts
                        | HubHit::ToggleSingleWindow
                        | HubHit::RunDiagnostics
                    )
                )
            {
                let half = (self.viewport.w - HOTKEY_ALT_GAP).max(2.0) / 2.0;
                if matches!(
                    row.hit,
                    Some(
                        HubHit::TogglePanel
                        | HubHit::CheckUpdate
                        | HubHit::ToggleNoShots
                        | HubHit::ToggleTts
                        | HubHit::RunDiagnostics
                    )
                ) {
                    row.rect.x = self.viewport.x + half + HOTKEY_ALT_GAP;
                } else {
                    row.rect.x = self.viewport.x;
                }
                half
            } else if matches!(row.hit, Some(HubHit::Hotkey(_))) && self.hotkey_alt_btns.is_some() {
                primary_w
            } else {
                self.viewport.w
            };
        }
        if let Some(btns) = &mut self.hotkey_alt_btns {
            for (_, r) in btns.iter_mut() {
                r.x = self.viewport.x + primary_w + HOTKEY_ALT_GAP;
                r.y += dy;
                r.w = HOTKEY_ALT_W;
            }
        }
        if let Some(segs) = &mut self.asr_segs {
            let seg_w = self.viewport.w / 4.0;
            for (idx, (_, r)) in segs.iter_mut().enumerate() {
                r.x = self.viewport.x + seg_w * idx as f64;
                r.y += dy;
                r.w = seg_w;
            }
        }
        if let Some(segs) = &mut self.qwen_idle_segs {
            let seg_w = self.viewport.w / 3.0;
            for (idx, (_, r)) in segs.iter_mut().enumerate() {
                r.x = self.viewport.x + seg_w * idx as f64;
                r.y += dy;
                r.w = seg_w;
            }
        }
        if let Some(segs) = &mut self.interaction_mode_segs {
            let seg_w = self.viewport.w / 3.0;
            for (idx, (_, r)) in segs.iter_mut().enumerate() {
                r.x = self.viewport.x + seg_w * idx as f64;
                r.y += dy;
                r.w = seg_w;
            }
        }
        if let Some(segs) = &mut self.skin_segs {
            let total_w = if self.ocean_toggle.is_some() {
                (self.viewport.w - HOTKEY_ALT_GAP).max(2.0) / 2.0
            } else {
                self.viewport.w
            };
            let seg_w = total_w / 2.0;
            for (idx, (_, r)) in segs.iter_mut().enumerate() {
                r.x = self.viewport.x + seg_w * idx as f64;
                r.y += dy;
                r.w = seg_w;
            }
        }
        if let Some(r) = &mut self.ocean_toggle {
            let half = (self.viewport.w - HOTKEY_ALT_GAP).max(2.0) / 2.0;
            r.x = self.viewport.x + half + HOTKEY_ALT_GAP;
            r.y += dy;
            r.w = half;
        }
        self.offset = offset;
    }

    pub fn hit_test(&self, x: f64, y: f64) -> Option<HubHit> {
        if self.back.contains(x, y) { return Some(HubHit::Back); }
        if self.close.contains(x, y) { return Some(HubHit::Close); }
        if !self.viewport.contains(x, y) { return None; }
        if let Some(segs) = &self.asr_segs {
            for (backend, r) in segs {
                if r.contains(x, y) {
                    return Some(HubHit::AsrBackend(*backend));
                }
            }
        }
        if let Some(segs) = &self.qwen_idle_segs {
            for (policy, r) in segs {
                if r.contains(x, y) {
                    return Some(HubHit::QwenIdlePolicy(*policy));
                }
            }
        }
        if let Some(segs) = &self.interaction_mode_segs {
            for (mode, r) in segs {
                if r.contains(x, y) {
                    return Some(HubHit::InteractionMode(*mode));
                }
            }
        }
        if let Some(segs) = &self.skin_segs {
            for (skin, r) in segs {
                if r.contains(x, y) {
                    return Some(HubHit::Skin(*skin));
                }
            }
        }
        if let Some(r) = self.ocean_toggle {
            if r.contains(x, y) {
                return Some(HubHit::ToggleGlassOcean);
            }
        }
        if let Some(btns) = &self.hotkey_alt_btns {
            for (action, r) in btns {
                if r.contains(x, y) {
                    return Some(HubHit::HotkeyAlt(*action));
                }
            }
        }
        self.rows.iter().find(|r| r.rect.contains(x, y)).and_then(|r| r.hit)
    }
}

/// Interactive controls inside the Expanded Hub.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HubHit {
    EditInstructions,
    Memory,
    Close,
    MoreMenu,
    Back,
    Models,
    Model(usize),
    AsrBackend(AsrBackend),
    QwenIdlePolicy(QwenIdlePolicy),
    CycleQwenIdleMins,
    Skin(UiSkin),
    ToggleGlassOcean,
    InteractionMode(InteractionModeSetting),
    TogglePrivacyBlackout,
    ToggleNoShots,
    ToggleEarcons,
    ToggleTts,
    ToggleSingleWindow,
    RunDiagnostics,
    StopBgJobs,
    ResetHotkeys,
    ToggleIsland,
    ResetPosition,
    CheckUpdate,
    Reasoning(ReasoningLevel),
    FastToggle,
    AlwaysToggle,
    MouseGuard(MouseGuard),
    Hotkey(HotkeyAction),
    HotkeyAlt(HotkeyAction),
    QuickInput,
    TogglePanel,
    Quit,
}

/// Concrete actions dispatched from the Hub back to `ui.rs`.
#[derive(Clone, Debug, PartialEq)]
pub enum HubAction {
    EditInstructions,
    Memory,
    Close,
    Navigate(HubHit),
    SetAsrBackend(AsrBackend),
    SetQwenIdlePolicy(QwenIdlePolicy),
    CycleQwenIdleMins,
    SetSkin(UiSkin),
    ToggleGlassOcean,
    SetInteractionMode(InteractionModeSetting),
    TogglePrivacyBlackout,
    ToggleNoShots,
    ToggleEarcons,
    ToggleTts,
    ToggleSingleWindow,
    RunDiagnostics,
    StopBgJobs,
    ResetHotkeys,
    ToggleIsland,
    ResetPosition,
    CheckUpdate,
    PostInbox(Json),
    ToggleAlways,
    SetMouseGuard(MouseGuard),
    EditHotkey(HotkeyAction),
    EditHotkeyAlt(HotkeyAction),
    OpenQuickInput,
    TogglePanel,
    Quit,
}

/// Builds the inbox event to set reasoning effort on the active provider.
pub fn reasoning_event(provider: &str, level: ReasoningLevel) -> Json {
    let prov = if provider.is_empty() { "chatgpt" } else { provider };
    match json!({
        "kind": "set",
        "provider": prov,
        "set": { "reasoning": level.as_str() }
    }) {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

/// Builds the inbox event to toggle Fast (priority) speed on the active provider.
pub fn fast_event(provider: &str, enable: bool) -> Json {
    let prov = if provider.is_empty() { "chatgpt" } else { provider };
    match json!({
        "kind": "set",
        "provider": prov,
        "set": { "speed": if enable { "priority" } else { "" } }
    }) {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

/// Builds the backward-compatible inbox event when switching interaction mode.
pub fn interaction_mode_event(mode: InteractionModeSetting) -> Json {
    match json!({
        "kind": "interaction_mode",
        "mode": mode.as_str(),
    }) {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

/// Builds the backward-compatible inbox event when toggling privacy blackout / no-shots mode.
pub fn privacy_policy_event(blackout: bool, no_shots: bool) -> Json {
    match json!({
        "kind": "privacy",
        "privacy_blackout": blackout,
        "no_shots": no_shots,
    }) {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

/// Builds the backward-compatible inbox event to stop background shadow jobs.
pub fn bg_jobs_stop_event(job_id: Option<&str>) -> Json {
    let v = match job_id {
        Some(id) if !id.trim().is_empty() => json!({
            "kind": "bg_jobs_stop",
            "job_id": id.trim(),
            "all": true,
        }),
        _ => json!({
            "kind": "bg_jobs_stop",
            "all": true,
        }),
    };
    match v {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

/// Builds the backward-compatible inbox event when single-window scope toggles.
pub fn single_window_event(active: bool, hwnd: Option<u64>) -> Json {
    match json!({
        "kind": "single_window",
        "active": active,
        "hwnd": hwnd,
    }) {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

/// Translates a `HubHit` click into a concrete `HubAction`.
pub fn action_for_hit(hit: HubHit, snap: &HubSnapshot) -> HubAction {
    match hit {
        HubHit::Close => HubAction::Close,
        HubHit::Memory => HubAction::Memory,
        HubHit::EditInstructions => HubAction::EditInstructions,
        HubHit::MoreMenu | HubHit::Back | HubHit::Models | HubHit::Model(_) => HubAction::Navigate(hit),
        HubHit::AsrBackend(backend) => HubAction::SetAsrBackend(backend),
        HubHit::QwenIdlePolicy(policy) => HubAction::SetQwenIdlePolicy(policy),
        HubHit::CycleQwenIdleMins => HubAction::CycleQwenIdleMins,
        HubHit::Skin(skin) => HubAction::SetSkin(skin),
        HubHit::ToggleGlassOcean => HubAction::ToggleGlassOcean,
        HubHit::InteractionMode(mode) => HubAction::SetInteractionMode(mode),
        HubHit::TogglePrivacyBlackout => HubAction::TogglePrivacyBlackout,
        HubHit::ToggleNoShots => HubAction::ToggleNoShots,
        HubHit::ToggleEarcons => HubAction::ToggleEarcons,
        HubHit::ToggleTts => HubAction::ToggleTts,
        HubHit::ToggleSingleWindow => HubAction::ToggleSingleWindow,
        HubHit::RunDiagnostics => HubAction::RunDiagnostics,
        HubHit::StopBgJobs => HubAction::StopBgJobs,
        HubHit::ResetHotkeys => HubAction::ResetHotkeys,
        HubHit::ToggleIsland => HubAction::ToggleIsland,
        HubHit::ResetPosition => HubAction::ResetPosition,
        HubHit::CheckUpdate => HubAction::CheckUpdate,
        HubHit::Reasoning(level) => HubAction::PostInbox(reasoning_event(&snap.provider_id, level)),
        HubHit::FastToggle => HubAction::PostInbox(fast_event(&snap.provider_id, !snap.fast)),
        HubHit::AlwaysToggle => HubAction::ToggleAlways,
        HubHit::MouseGuard(mode) => HubAction::SetMouseGuard(mode),
        HubHit::Hotkey(action) => HubAction::EditHotkey(action),
        HubHit::HotkeyAlt(action) => HubAction::EditHotkeyAlt(action),
        HubHit::QuickInput => HubAction::OpenQuickInput,
        HubHit::TogglePanel => HubAction::TogglePanel,
        HubHit::Quit => HubAction::Quit,
    }
}

/// Plain-language static explanation for each interaction mode (zero heap allocation).
pub const fn interaction_mode_hint(mode: InteractionModeSetting, zh: bool) -> &'static str {
    match (mode, zh) {
        (InteractionModeSetting::Command, true) => "说话自动操控桌面，常用短命令本地秒执行",
        (InteractionModeSetting::Command, false) => "Speak to operate desktop; common shortcuts run locally",
        (InteractionModeSetting::Dictation, true) => "纯语音打字到当前输入框，绝不触发桌面操控",
        (InteractionModeSetting::Dictation, false) => "Voice typing into focused input, no desktop control",
        (InteractionModeSetting::Guide, true) => "只在屏幕画框标箭头教你点，绝不乱动鼠标",
        (InteractionModeSetting::Guide, false) => "Highlights and arrows guide you without moving the mouse",
    }
}

/// Plain-language static explanation for each mouse guard level (zero heap allocation).
pub const fn mouse_guard_hint(mode: MouseGuard, zh: bool) -> &'static str {
    match (mode, zh) {
        (MouseGuard::Coexist, true) => "自由移动鼠标不打断，需要点击时瞬借瞬还",
        (MouseGuard::Coexist, false) => "Move freely without pausing; briefly borrows mouse to click",
        (MouseGuard::ClickOnly, true) => "移动鼠标不打断，点击或滚轮立即接管控制",
        (MouseGuard::ClickOnly, false) => "Ignore movement; click or scroll to take over instantly",
        (MouseGuard::Relaxed, true) => "忽略轻微误碰，大幅移动后暂停等待接管",
        (MouseGuard::Relaxed, false) => "Ignore small bumps; larger moves pause and wait",
        (MouseGuard::Strict, true) => "一动鼠标立刻暂停，马上把控制权交还给你",
        (MouseGuard::Strict, false) => "Any mouse move immediately pauses and returns control",
    }
}

/// Plain-language static explanation for each reasoning effort level (zero heap allocation).
pub const fn reasoning_hint(level: ReasoningLevel, zh: bool) -> &'static str {
    match (level, zh) {
        (ReasoningLevel::Off, true) => "请求关闭推理，适合简单操作。部分模型仍会思考",
        (ReasoningLevel::Minimal, true) => "极低 · 保留少量推理，适合短句改写和分类",
        (ReasoningLevel::Minimal, false) => "Minimal reasoning for short edits and classification",
        (ReasoningLevel::Off, false) => "No extra reasoning — fastest for simple actions",
        (ReasoningLevel::Low, true) => "轻量思考，兼顾速度与准确度，日常默认推荐",
        (ReasoningLevel::Low, false) => "Light reasoning balancing speed and accuracy",
        (ReasoningLevel::Medium, true) => "中等思考，适合多步骤跨软件的复杂桌面任务",
        (ReasoningLevel::Medium, false) => "Balanced reasoning for multi-step cross-app tasks",
        (ReasoningLevel::High, true) => "高 · 适合复杂分析、排查错误和比较多种方案",
        (ReasoningLevel::High, false) => "High reasoning for analysis, debugging and comparisons",
        (ReasoningLevel::XHigh, true) => "极高 · 适合多轮推演、交叉核对，通常需要更长时间",
        (ReasoningLevel::XHigh, false) => "Extra reasoning for detailed review and verification",
        (ReasoningLevel::Max, true) => "最大 · 请求最高档，耗时和用量可能增加，支持情况因模型而异",
        (ReasoningLevel::Max, false) => "Maximum effort if supported. May cost more and take longer",
    }
}

/// Plain-language static explanation for each ASR speech backend (zero heap allocation).
pub const fn asr_backend_hint(backend: AsrBackend, zh: bool) -> &'static str {
    match (backend, zh) {
        (AsrBackend::XAsrOffline, true) => "0 显存主力推荐 · 双向高精度识别，约 70ms",
        (AsrBackend::XAsrOffline, false) => "0 VRAM recommended · High-accuracy offline (~70ms)",
        (AsrBackend::XAsrStream, true) => "0 显存边说边出字 · 超低尾延迟约 36ms",
        (AsrBackend::XAsrStream, false) => "0 VRAM live streaming · Ultra-low ~36ms lag",
        (AsrBackend::Qwen3Torch, true) => "本地显卡大模型 · 适合长段语音与中英混说",
        (AsrBackend::Qwen3Torch, false) => "Local GPU model · Great for long & mixed-language speech",
        (AsrBackend::CustomApi, true) => "点击启用或编辑语音转写接口、模型和密钥",
        (AsrBackend::CustomApi, false) => "Enable or edit the speech API, model and key",
    }
}

/// Plain-language static explanation for Qwen3 idle VRAM management (zero heap allocation).
pub const fn qwen_idle_hint(policy: QwenIdlePolicy, zh: bool) -> &'static str {
    match (policy, zh) {
        (QwenIdlePolicy::KeepInVram, true) => "模型常驻显存，开口零延迟唤醒（空闲仍占显存）",
        (QwenIdlePolicy::KeepInVram, false) => "Keep in VRAM for instant wake (stays in GPU memory)",
        (QwenIdlePolicy::OffloadToRam, true) => "空闲移回内存省显存，再次开口约数秒快速唤醒",
        (QwenIdlePolicy::OffloadToRam, false) => "Move to RAM when idle to free VRAM; wakes in seconds",
        (QwenIdlePolicy::FullUnload, true) => "空闲彻底卸载释放显存与内存，下次需冷启动加载",
        (QwenIdlePolicy::FullUnload, false) => "Fully unload VRAM & RAM when idle; cold load next time",
    }
}

/// Plain-language static explanation for UI skins (zero heap allocation).
pub const fn skin_hint(skin: UiSkin, zh: bool) -> &'static str {
    match (skin, zh) {
        (UiSkin::Ascii, true) => "硬核等宽字符与动态微粒子边框皮肤",
        (UiSkin::Ascii, false) => "Monospace terminal skin with animated particle rims",
        (UiSkin::LiquidGlass, true) => "清透茶色渐变与超椭圆无框液态玻璃皮肤",
        (UiSkin::LiquidGlass, false) => "Clear tinted gradient frameless superellipse glass",
    }
}

/// Returns a concise, zero-allocation plain-language explanation for any hovered Control Center item.
/// When `hit` is `None`, returns a clear default guide line matching the current Hub page.
pub fn hint_for_hit(hit: Option<HubHit>, snap: &HubSnapshot, zh: bool) -> &'static str {
    match hit {
        Some(HubHit::InteractionMode(mode)) => interaction_mode_hint(mode, zh),
        Some(HubHit::MouseGuard(mode)) => mouse_guard_hint(mode, zh),
        Some(HubHit::Reasoning(level)) => reasoning_hint(level, zh),
        Some(HubHit::AsrBackend(backend)) => asr_backend_hint(backend, zh),
        Some(HubHit::QwenIdlePolicy(policy)) => qwen_idle_hint(policy, zh),
        Some(HubHit::Skin(skin)) => skin_hint(skin, zh),
        Some(HubHit::ToggleGlassOcean) => {
            if zh {
                "液态玻璃专属点阵小鲨鱼与游动鱼群底纹"
            } else {
                "Liquid Glass animated dot-matrix shark & fish backdrop"
            }
        }
        Some(HubHit::TogglePrivacyBlackout) => {
            if zh {
                "发给模型前自动涂黑密码框和网银/密码管理器"
            } else {
                "Auto-blackout password boxes, banks & vaults before sending"
            }
        }
        Some(HubHit::ToggleNoShots) => {
            if zh {
                "截图可发给模型，SkyVox 不在本地保存截图"
            } else {
                "Send images to the model without saving local copies"
            }
        }
        Some(HubHit::ToggleEarcons) => {
            if zh {
                "收音与本地秒完成时播放轻柔短音效提醒"
            } else {
                "Play soft short earcons on listen and local completion"
            }
        }
        Some(HubHit::ToggleTts) => {
            if zh {
                "长任务或受阻时本地简短播报，一开口即停"
            } else {
                "Brief local voice updates on long tasks; stops when you speak"
            }
        }
        Some(HubHit::ToggleSingleWindow) => {
            if snap.single_window_locked {
                if zh {
                    "点击解除单窗锁定，恢复全桌面可见与操作权限"
                } else {
                    "Unlock single-window scope to restore full desktop access"
                }
            } else if zh {
                "仅看并操作锁定的单个窗口，切窗或关闭自动停"
            } else {
                "See & act only inside one locked window; auto-stops on switch"
            }
        }
        Some(HubHit::RunDiagnostics) => {
            if zh {
                "实测麦克风、控件读取、多屏、隐私与驱动状态"
            } else {
                "Test mic, UIA control reading, displays, privacy & drivers"
            }
        }
        Some(HubHit::StopBgJobs) => {
            if snap.bg_jobs.running > 0 {
                if zh {
                    "可继续新建任务、停止指定任务或全部停止"
                } else {
                    "Start another task, stop one task or stop all"
                }
            } else if zh {
                "点新建可选语音或文字，也可直接说「帮我写周报，放后台做」"
            } else {
                "Start a job or say “Background draft a report”"
            }
        }
        Some(HubHit::FastToggle) => {
            if zh {
                "请求优先处理，实际速度和用量取决于账号与模型"
            } else {
                "Use priority fast lane for quicker model responses"
            }
        }
        Some(HubHit::AlwaysToggle) => {
            if zh {
                "开启持续聆听，免按键直接开口即可唤醒执行"
            } else {
                "Hands-free listening — speak anytime without pressing keys"
            }
        }
        Some(HubHit::QuickInput) => {
            if zh {
                "弹出悬浮快捷输入条，不便说话时直接打字下指令"
            } else {
                "Open quick text bar to type commands without speaking"
            }
        }
        Some(HubHit::TogglePanel) => {
            if snap.panel_shown {
                if zh {
                    "收起右侧对话侧栏，仅保留顶部灵动岛简洁显示"
                } else {
                    "Hide the side chat panel and keep only the top island"
                }
            } else if zh {
                "打开右侧对话侧栏，查看完整对话与执行步骤记录"
            } else {
                "Open side chat panel to view full history and steps"
            }
        }
        Some(HubHit::Memory) => if zh { "管理自动记忆、总结时机、记忆库与本机/云端隐私" } else { "Manage auto memory, schedule, library and local/cloud privacy" },
        Some(HubHit::EditInstructions) => if zh {
            "编辑回答语言、格式和工作习惯。启用后随请求发给模型"
        } else { "Edit preferences shared with both models when enabled" },
        Some(HubHit::Models) => {
            if zh {
                "设置主助手和后台分身的模型、思考强度及服务商"
            } else {
                "Switch AI models, manage sign-in, or configure providers"
            }
        }
        Some(HubHit::Model(i)) => {
            if let Some(Entry::Item { act: Some(Act::Post(e)), .. }) = snap.entries().and_then(|items| items.get(i)) {
                if e.get("kind").and_then(Value::as_str) == Some("background_reasoning") {
                    return if zh { "只影响新后台任务。跟随时使用任务启动时的主助手强度" }
                        else { "New jobs only. Follow uses main effort at job start" };
                }
                if let Some(level) = e.get("set").and_then(|v|v.get("reasoning")).and_then(Value::as_str) {
                    return reasoning_hint(ReasoningLevel::parse(level), zh);
                }
                if e.get("kind").and_then(Value::as_str) == Some("background_model") {
                    return if zh { "只切换新任务的后台模型，思考强度可单独设置" }
                        else { "Changes the model for new jobs. Effort is independent" };
                }
            }
            if zh {
                "点击查看选项或应用设置，勾选表示当前选择"
            } else {
                "Click to choose this model or open provider submenu"
            }
        }
        Some(HubHit::CycleQwenIdleMins) => {
            if zh {
                "点击循环切换空闲自动释放时长（3 / 5 / 10 分钟）"
            } else {
                "Click to cycle idle release timer (3 / 5 / 10 min)"
            }
        }
        Some(HubHit::Hotkey(action)) => match (action, zh) {
            (HotkeyAction::Listen, true) => "点击录制「说话」热键：轻按开关，长按说完松手",
            (HotkeyAction::Listen, false) => "Record Talk hotkey: tap to toggle or hold to speak",
            (HotkeyAction::AlwaysListen, true) => "点击录制「持续聆听」热键，一键开关免提唤醒",
            (HotkeyAction::AlwaysListen, false) => "Record hotkey to toggle hands-free always-listening",
            (HotkeyAction::Stop, true) => "点击录制「停止」热键，随时秒停当前执行任务",
            (HotkeyAction::Stop, false) => "Record Stop hotkey to halt any running task instantly",
            (HotkeyAction::Panel, true) => "点击录制「对话侧栏」热键，随时展开或收起记录",
            (HotkeyAction::Panel, false) => "Record hotkey to open or hide the chat panel",
            (HotkeyAction::Quick, true) => "点击录制「快捷输入」热键，呼出悬浮文字命令条",
            (HotkeyAction::Quick, false) => "Record hotkey to summon the quick text input bar",
        },
        Some(HubHit::HotkeyAlt(action)) => match (action, zh) {
            (HotkeyAction::Listen, true) => "绑定「说话」备用副键，支持双连击（如双击右 Shift）",
            (HotkeyAction::Listen, false) => "Bind secondary Talk key (supports double-tap keys)",
            (HotkeyAction::AlwaysListen, true) => "绑定「持续聆听」备用副键，主副键均可触发",
            (HotkeyAction::AlwaysListen, false) => "Bind secondary always-listening toggle hotkey",
            (HotkeyAction::Stop, true) => "绑定「停止」备用副键，双保险随时紧急急停",
            (HotkeyAction::Stop, false) => "Bind secondary emergency Stop key for instant halt",
            (HotkeyAction::Panel, true) => "绑定「对话侧栏」备用副键，主副键均可开关",
            (HotkeyAction::Panel, false) => "Bind secondary hotkey to toggle chat history panel",
            (HotkeyAction::Quick, true) => "绑定「快捷输入」备用副键，随时呼出文字输入条",
            (HotkeyAction::Quick, false) => "Bind secondary hotkey to open quick text input",
        },
        Some(HubHit::ResetHotkeys) => {
            if zh {
                "将所有主热键与副键一键恢复为出厂默认组合"
            } else {
                "Reset all primary and secondary hotkeys to defaults"
            }
        }
        Some(HubHit::ToggleIsland) => {
            if zh {
                "控制屏幕顶部悬浮灵动岛胶囊是否始终可见"
            } else {
                "Toggle visibility of the top floating Dynamic Island"
            }
        }
        Some(HubHit::ResetPosition) => {
            if zh {
                "让灵动岛平滑飞回主屏幕顶部正中默认停靠位"
            } else {
                "Glide Dynamic Island back to top-center of main display"
            }
        }
        Some(HubHit::CheckUpdate) => {
            if snap.update_available.is_some() {
                if zh {
                    "发现新版本，点击查看更新内容并一键升级"
                } else {
                    "Update available — click to review and upgrade now"
                }
            } else if zh {
                "联网检查是否有新版 SkyVox 发布与功能优化"
            } else {
                "Check online for newer SkyVox releases and fixes"
            }
        }
        Some(HubHit::MoreMenu) => {
            if zh {
                "设置前后台模型、自定义指令、语音、快捷键和隐私"
            } else {
                "Open More settings: ASR, skin, privacy, scope & check"
            }
        }
        Some(HubHit::Back) => {
            if zh {
                "返回上一级页面，所有更改均已自动实时保存"
            } else {
                "Go back to previous view — changes save automatically"
            }
        }
        Some(HubHit::Close) => {
            if zh {
                "收起控制中心面板，灵动岛保持顶部待命运行"
            } else {
                "Collapse Control Center while SkyVox stays ready"
            }
        }
        Some(HubHit::Quit) => {
            if zh {
                "完全退出 SkyVox 客户端并停止本地后台服务"
            } else {
                "Exit SkyVox completely and stop local background services"
            }
        }
        None => match (snap.nav.page, zh) {
            (HubPage::Main, true) => "点击模型名称设置主助手和后台分身 · Esc 急停",
            (HubPage::Main, false) => "Hover any setting for plain info · Esc to stop",
            (HubPage::More, true) => "悬停任意设置查看功能说明 · 滚轮浏览更多",
            (HubPage::More, false) => "Hover any setting to see what it does · Scroll for more",
            (HubPage::Models, true) => "主助手下次请求生效 · 后台分身从新任务开始生效",
            (HubPage::Models, false) => "Click to switch AI models or open provider menu",
        },
    }
}

/// Computed layout rectangles (capsule-local logical dp) for the Expanded Control Hub.
#[derive(Clone, Debug, PartialEq)]
pub struct HubLayout {
    pub width: f64,
    pub height: f64,
    pub close_btn: RectF,
    pub more_btn: RectF,
    pub brain_card: RectF,
    pub reasoning_segs: [(ReasoningLevel, RectF); ReasoningLevel::ALL.len()],
    pub fast_btn: RectF,
    pub control_card: RectF,
    pub always_toggle: RectF,
    pub always_key: RectF,
    pub guard_hint: RectF,
    pub hotkey_hint: RectF,
    pub guard_segs: [(MouseGuard, RectF); 4],
    pub hotkey_rows: [(HotkeyAction, RectF); 4],
    pub quick_btn: RectF,
    pub panel_btn: RectF,
    pub quit_btn: RectF,
    pub hint_bar: RectF,
}

impl HubLayout {
    /// Keep the stage footprint stable while moving glass controls onto a shared grid.
    pub fn for_skin(width: f64, skin: UiSkin) -> Self {
        let mut l = Self::compute(width);
        if skin == UiSkin::Ascii {
            return l;
        }
        let pad = 26.0;
        let inner = (width - 2.0 * pad).max(240.0);
        let rect = |x, y, w, h| RectF { x, y, w, h };
        l.close_btn = rect(width - 52.0, 12.0, 32.0, 32.0);
        l.more_btn = rect(width - 136.0, 12.0, 80.0, 32.0);
        l.brain_card = rect(pad, 60.0, inner, 104.0);
        let step = (inner - 90.0) / ReasoningLevel::ALL.len() as f64;
        for (i, (_, r)) in l.reasoning_segs.iter_mut().enumerate() {
            *r = rect(pad + step * i as f64, 126.0, step, 34.0);
        }
        l.fast_btn = rect(width - pad - 78.0, 126.0, 78.0, 34.0);
        l.control_card = rect(pad, 182.0, inner, 232.0);
        l.always_toggle = rect(pad, 182.0, 148.0, 34.0);
        l.always_key = rect(pad + 156.0, 182.0, inner - 156.0, 34.0);
        let step = (inner - 96.0) / 4.0;
        for (i, (_, r)) in l.guard_segs.iter_mut().enumerate() {
            *r = rect(pad + 96.0 + step * i as f64, 226.0, step, 34.0);
        }
        l.guard_hint = rect(pad, 264.0, inner, 20.0);
        l.hotkey_hint = rect(pad, 308.0, inner, 20.0);
        let col = (inner - 28.0) / 2.0;
        for (i, (_, r)) in l.hotkey_rows.iter_mut().enumerate() {
            *r = rect(pad + (i % 2) as f64 * (col + 28.0), 334.0 + (i / 2) as f64 * 36.0, col, 34.0);
        }
        let y = l.height - 90.0;
        l.quick_btn = rect(pad, y, 142.0, 36.0);
        l.panel_btn = rect(pad + 154.0, y, inner - 234.0, 36.0);
        l.quit_btn = rect(width - pad - 72.0, y, 72.0, 36.0);
        l.hint_bar = rect(pad, l.height - 40.0, inner, 22.0);
        l
    }

    pub fn compute(width: f64) -> Self {
        let pad = 16.0;
        let inner_w = (width - pad * 2.0).max(240.0);

        // Header bar (0..44)
        let close_btn = RectF {
            x: width - pad - 28.0,
            y: 8.0,
            w: 28.0,
            h: 28.0,
        };
        let more_btn = RectF {
            x: close_btn.x - 6.0 - 74.0,
            y: 9.0,
            w: 74.0,
            h: 26.0,
        };

        // Section 1: Brain card
        let brain_y = 48.0;
        let brain_h = 126.0;
        let brain_card = RectF {
            x: pad,
            y: brain_y,
            w: inner_w,
            h: brain_h,
        };
        let card_pad = 12.0;
        let seg_y = brain_y + 80.0;
        let seg_h = 30.0;
        let fast_w = 82.0;
        let seg_gap = 8.0;
        let seg_total_w = inner_w - card_pad * 2.0 - fast_w - seg_gap;
        let seg_w = seg_total_w / ReasoningLevel::ALL.len() as f64;
        let reasoning_segs = std::array::from_fn(|i| (ReasoningLevel::ALL[i], RectF {
            x: pad + card_pad + seg_w * i as f64, y: seg_y, w: seg_w, h: seg_h,
        }));
        let fast_btn = RectF {
            x: pad + inner_w - card_pad - fast_w,
            y: seg_y,
            w: fast_w,
            h: seg_h,
        };

        // Section 2: Controls card (Always-listening + Mouse guard + 4 Hotkey recorder rows)
        let ctrl_y = brain_y + brain_h + 10.0;
        let always_toggle = RectF {
            x: pad + card_pad,
            y: ctrl_y + 10.0,
            w: (inner_w - card_pad * 2.0 - 8.0) * 0.5,
            h: 32.0,
        };
        let always_key = RectF { x: always_toggle.x + always_toggle.w + 8.0, ..always_toggle };

        let guard_y = ctrl_y + 76.0;
        let guard_w = (inner_w - card_pad * 2.0) / 4.0;
        let guard_segs = [
            (
                MouseGuard::Coexist,
                RectF {
                    x: pad + card_pad,
                    y: guard_y,
                    w: guard_w,
                    h: 28.0,
                },
            ),
            (
                MouseGuard::ClickOnly,
                RectF {
                    x: pad + card_pad + guard_w,
                    y: guard_y,
                    w: guard_w,
                    h: 28.0,
                },
            ),
            (
                MouseGuard::Relaxed,
                RectF {
                    x: pad + card_pad + guard_w * 2.0,
                    y: guard_y,
                    w: guard_w,
                    h: 28.0,
                },
            ),
            (
                MouseGuard::Strict,
                RectF {
                    x: pad + card_pad + guard_w * 3.0,
                    y: guard_y,
                    w: guard_w,
                    h: 28.0,
                },
            ),
        ];

        // 2x2 grid of hotkey recorder pills
        let guard_hint = RectF { x: pad + card_pad, y: guard_y + 32.0, w: guard_w * 4.0, h: 18.0 };
        let hotkey_hint = RectF { y: guard_hint.y + 28.0, ..guard_hint };
        let hk_y0 = hotkey_hint.y + 26.0;
        let hk_gap_x = 8.0;
        let hk_gap_y = 8.0;
        let hk_col_w = (inner_w - card_pad * 2.0 - hk_gap_x) * 0.5;
        let hk_row_h = 32.0;
        let hotkey_rows = [
            (
                HotkeyAction::Listen,
                RectF {
                    x: pad + card_pad,
                    y: hk_y0,
                    w: hk_col_w,
                    h: hk_row_h,
                },
            ),
            (
                HotkeyAction::Stop,
                RectF {
                    x: pad + card_pad + hk_col_w + hk_gap_x,
                    y: hk_y0,
                    w: hk_col_w,
                    h: hk_row_h,
                },
            ),
            (
                HotkeyAction::Quick,
                RectF {
                    x: pad + card_pad,
                    y: hk_y0 + hk_row_h + hk_gap_y,
                    w: hk_col_w,
                    h: hk_row_h,
                },
            ),
            (
                HotkeyAction::Panel,
                RectF {
                    x: pad + card_pad + hk_col_w + hk_gap_x,
                    y: hk_y0 + hk_row_h + hk_gap_y,
                    w: hk_col_w,
                    h: hk_row_h,
                },
            ),
        ];
        let ctrl_h = (hk_y0 + hk_row_h * 2.0 + hk_gap_y + 12.0) - ctrl_y;
        let control_card = RectF {
            x: pad,
            y: ctrl_y,
            w: inner_w,
            h: ctrl_h,
        };

        // Footer quick actions row
        let foot_y = ctrl_y + ctrl_h + 12.0;
        let foot_h = 34.0;
        let foot_gap = 8.0;
        let quit_w = 78.0;
        let rem_w = (inner_w - quit_w - foot_gap * 2.0) * 0.5;
        let quick_btn = RectF {
            x: pad,
            y: foot_y,
            w: rem_w,
            h: foot_h,
        };
        let panel_btn = RectF {
            x: pad + rem_w + foot_gap,
            y: foot_y,
            w: rem_w,
            h: foot_h,
        };
        let quit_btn = RectF {
            x: pad + inner_w - quit_w,
            y: foot_y,
            w: quit_w,
            h: foot_h,
        };

        let hint_bar = RectF {
            x: pad,
            y: foot_y + foot_h + 12.0,
            w: inner_w,
            h: 22.0,
        };
        let height = hint_bar.y + hint_bar.h + 12.0;
        Self {
            width,
            height,
            close_btn,
            more_btn,
            brain_card,
            reasoning_segs,
            fast_btn,
            control_card,
            always_toggle,
            always_key,
            guard_hint,
            hotkey_hint,
            guard_segs,
            hotkey_rows,
            quick_btn,
            panel_btn,
            quit_btn,
            hint_bar,
        }
    }

    pub fn hit_test(&self, x: f64, y: f64) -> Option<HubHit> {
        if self.close_btn.contains(x, y) {
            return Some(HubHit::Close);
        }
        if self.more_btn.contains(x, y) {
            return Some(HubHit::MoreMenu);
        }
        if self.brain_card.contains(x, y) && y < self.fast_btn.y {
            return Some(HubHit::Models);
        }
        for (lvl, r) in self.reasoning_segs {
            if r.contains(x, y) {
                return Some(HubHit::Reasoning(lvl));
            }
        }
        if self.fast_btn.contains(x, y) {
            return Some(HubHit::FastToggle);
        }
        if self.always_toggle.contains(x, y) {
            return Some(HubHit::AlwaysToggle);
        }
        if self.always_key.contains(x, y) {
            return Some(HubHit::Hotkey(HotkeyAction::AlwaysListen));
        }
        for (mode, r) in self.guard_segs {
            if r.contains(x, y) {
                return Some(HubHit::MouseGuard(mode));
            }
        }
        for (act, r) in self.hotkey_rows {
            if r.contains(x, y) {
                return Some(HubHit::Hotkey(act));
            }
        }
        if self.quick_btn.contains(x, y) {
            return Some(HubHit::QuickInput);
        }
        if self.panel_btn.contains(x, y) {
            return Some(HubHit::TogglePanel);
        }
        if self.quit_btn.contains(x, y) {
            return Some(HubHit::Quit);
        }
        None
    }
}


#[test]
fn memory_entry_is_actionable_on_both_skins() {
    for skin in UiSkin::ALL {
        let mut snap = HubSnapshot::default();
        snap.skin = skin;
        snap.nav.page = HubPage::More;
        let layout = SettingsLayout::compute(520., 640., &snap);
        let r = layout.rows.iter().find(|r| r.hit == Some(HubHit::Memory)).unwrap().rect;
        assert_eq!(layout.hit_test(r.x + r.w/2., r.y + r.h/2.), Some(HubHit::Memory));
        assert!(matches!(action_for_hit(HubHit::Memory, &snap), HubAction::Memory));
        assert!(hint_for_hit(Some(HubHit::Memory), &snap, true).contains("云端"));
    }
}
