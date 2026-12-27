//! Native Direct2D memory & personalization studio aligned with SkyVox ASCII & Liquid Glass skins.
//! Never keep the SQLite database locked while the window is open.

use super::*;
use kalino_base::memory::personal::{self as mem, stamp, Item, Result, Settings, State, KINDS};
use serde_json::{json, Value};

mod layout;
mod renderer;
mod window;

pub use window::open;

fn alert(msg: &str) {
    unsafe {
        let _ = MessageBoxW(
            None,
            &HSTRING::from(msg),
            w!("SkyVox · 记忆与个性化"),
            MB_OK | MB_TOPMOST,
        );
    }
}

/// Concise live status badge shown on the Control Center "More settings" entry.
pub fn summary() -> &'static str {
    thread_local! {
        static SUMMARY: std::cell::Cell<(i64, bool, &'static str)> =
            const { std::cell::Cell::new((0, true, "自动记忆 · 仅本机")) };
    }
    SUMMARY.with(|cell| {
        let (at, was_zh, old) = cell.get();
        let zh = lang::code() == "zh";
        let t = mem::now();
        if at == t && was_zh == zh {
            return old;
        }
        let label = mem::read(|s| {
            let c = &s.cfg;
            let pending = s.items.iter().any(|v| v.pending);
            if zh {
                if c.private {
                    "无痕会话"
                } else if c.paused {
                    "已暂停"
                } else if !c.automatic || c.save == "仅明确要求" {
                    "仅手动记忆"
                } else if pending {
                    "自动记忆 · 有待确认"
                } else if c.cloud || c.share {
                    "自动记忆 · 允许云端"
                } else {
                    "自动记忆 · 仅本机"
                }
            } else if c.private {
                "Private session"
            } else if c.paused {
                "Paused"
            } else if !c.automatic || c.save == "仅明确要求" {
                "Manual only"
            } else if pending {
                "Auto · Needs review"
            } else if c.cloud || c.share {
                "Auto · Cloud allowed"
            } else {
                "Auto · Local only"
            }
        })
        .unwrap_or(if zh {
            "总结时机与隐私"
        } else {
            "Schedule & privacy"
        });
        cell.set((t, zh, label));
        label
    })
}

pub(super) const RECALL_MODES: [&str; 4] = ["智能", "全量", "手动", "关闭"];
pub(super) const FORGET_MODES: [&str; 3] = ["永久", "按时间", "重要性"];
pub(super) const COMPACT_MODES: [&str; 5] = ["关闭", "每 2 天", "每周", "每月", "自定义"];
pub(super) const EFFORT_KEYS: [&str; 7] = [
    "none", "minimal", "low", "medium", "high", "xhigh", "max",
];
pub(super) const EFFORT_LABELS: [&str; 7] = [
    "关闭", "极低", "低", "中", "高", "极高", "最大",
];
pub(super) const BASE_MODELS: [&str; 3] = ["跟随后台", "跟随主模型", "本地规则"];
pub(super) const FILTER_LABELS: [&str; 10] = [
    "全部",
    "待确认",
    "已固定",
    "当前项目",
    "偏好",
    "专有名词",
    "语音纠错",
    "项目",
    "操作经验",
    "近期任务",
];

pub(super) fn timing_summary(c: &Settings) -> String {
    let mut parts = Vec::new();
    if c.task {
        parts.push("任务结束".to_string());
    }
    if c.session {
        parts.push("会话结束".to_string());
    }
    if c.hourly {
        parts.push("每小时".to_string());
    }
    if c.hours > 0 {
        parts.push(format!("每 {} 小时", c.hours));
    }
    if c.interval > 0 {
        parts.push(format!("每 {} 分钟", c.interval));
    }
    if c.days > 0 {
        parts.push(format!("每 {} 天 {}", c.days, c.clock));
    }
    if c.smart {
        parts.push("智能批处理".to_string());
    }
    if parts.is_empty() {
        if c.manual {
            "仅手动总结".to_string()
        } else {
            "已关闭".to_string()
        }
    } else {
        parts.join(" + ")
    }
}

pub(super) fn privacy_scope_label(c: &Settings) -> &'static str {
    match (c.cloud, c.share) {
        (false, false) => "仅本机处理",
        (true, false) => "仅允许云端总结",
        (false, true) => "仅允许云端引用",
        (true, true) => "允许云端总结与引用",
    }
}

pub(super) fn status_headline(c: &Settings) -> (&'static str, StatusTone) {
    if c.private {
        ("无痕会话", StatusTone::Warning)
    } else if c.paused {
        ("记忆已暂停", StatusTone::Muted)
    } else if !c.automatic || c.save == "仅明确要求" {
        ("仅手动记忆", StatusTone::Info)
    } else {
        ("自动记忆已开启", StatusTone::Active)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StatusTone {
    Active,
    Info,
    Warning,
    Muted,
}

pub(super) fn compact_mode_index(draft: &Value) -> usize {
    if draft["monthly"] == true {
        3
    } else {
        match draft["compact"].as_u64().unwrap_or(0) {
            0 => 0,
            2 => 1,
            7 => 2,
            _ => 4,
        }
    }
}

/// Persisted custom schedule preset stored alongside the local memory DB (respects isolated test `XDG_DATA_HOME`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct SavedSchedule {
    pub task: bool,
    pub session: bool,
    pub hourly: bool,
    pub hours: usize,
    pub interval: usize,
    pub days: usize,
    pub clock: String,
    pub smart: bool,
    pub rounds: usize,
    pub chars: usize,
    pub tokens: usize,
    pub idle: usize,
    pub manual: bool,
}

impl SavedSchedule {
    pub fn from_draft(d: &Value) -> Self {
        Self {
            task: d["task"] == true,
            session: d["session"] == true,
            hourly: d["hourly"] == true,
            hours: d["hours"].as_u64().unwrap_or(0) as usize,
            interval: d["interval"].as_u64().unwrap_or(0) as usize,
            days: d["days"].as_u64().unwrap_or(0) as usize,
            clock: d["clock"].as_str().unwrap_or("21:00").to_string(),
            smart: d["smart"] == true,
            rounds: d["rounds"].as_u64().unwrap_or(0) as usize,
            chars: d["chars"].as_u64().unwrap_or(0) as usize,
            tokens: d["tokens"].as_u64().unwrap_or(0) as usize,
            idle: d["idle"].as_u64().unwrap_or(0) as usize,
            manual: d["manual"] == true,
        }
    }

    pub fn to_value(&self) -> Value {
        json!({
            "task": self.task,
            "session": self.session,
            "hourly": self.hourly,
            "hours": self.hours,
            "interval": self.interval,
            "days": self.days,
            "clock": self.clock,
            "smart": self.smart,
            "rounds": self.rounds,
            "chars": self.chars,
            "tokens": self.tokens,
            "idle": self.idle,
            "manual": self.manual,
        })
    }

    pub fn apply_to_draft(&self, d: &mut Value) {
        d["task"] = json!(self.task);
        d["session"] = json!(self.session);
        d["hourly"] = json!(self.hourly);
        d["hours"] = json!(self.hours);
        d["interval"] = json!(self.interval);
        d["days"] = json!(self.days);
        d["clock"] = json!(self.clock);
        d["smart"] = json!(self.smart);
        d["rounds"] = json!(self.rounds);
        d["chars"] = json!(self.chars);
        d["tokens"] = json!(self.tokens);
        d["idle"] = json!(self.idle);
        d["manual"] = json!(self.manual);
    }

    pub fn summary(&self) -> String {
        let mut s = Settings::default();
        s.task = self.task;
        s.session = self.session;
        s.hourly = self.hourly;
        s.hours = self.hours;
        s.interval = self.interval;
        s.days = self.days;
        s.clock = self.clock.clone();
        s.smart = self.smart;
        s.rounds = self.rounds;
        s.chars = self.chars;
        s.tokens = self.tokens;
        s.idle = self.idle;
        s.manual = self.manual;
        timing_summary(&s)
    }
}

fn custom_schedule_path() -> std::path::PathBuf {
    kalino_base::places::data().join("memory_custom_schedule.json")
}

pub(super) fn load_custom_schedule() -> Option<SavedSchedule> {
    let raw = std::fs::read_to_string(custom_schedule_path()).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.is_object().then(|| SavedSchedule::from_draft(&val))
}

pub(super) fn save_custom_schedule(preset: &SavedSchedule) -> Result<()> {
    let path = custom_schedule_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(&preset.to_value())?)?;
    Ok(())
}

pub(super) fn model_options(state: &State, draft: &Value) -> Vec<String> {
    let mut list: Vec<String> = BASE_MODELS.iter().map(|s| (*s).to_string()).collect();
    for m in &state.models {
        if !list.contains(m) {
            list.push(m.clone());
        }
    }
    if let Some(cur) = draft["model"].as_str() {
        if !cur.is_empty() && !list.iter().any(|m| m == cur) {
            list.push(cur.to_string());
        }
    }
    list
}

pub(super) fn parse_clock(raw: &str) -> (u32, u32) {
    let (h, m) = raw.split_once(':').unwrap_or(("21", "00"));
    (
        h.trim().parse::<u32>().unwrap_or(21).min(23),
        m.trim().parse::<u32>().unwrap_or(0).min(59),
    )
}
