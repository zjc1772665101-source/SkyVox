//! The model's part of the agent's menu, drawn from what the core says about its providers (POST /show
//! {"providers"}): the model in use, the ChatGPT account and the last word on what happened; then picking a model,
//! and the ways to connect one (a sign-in, an API with a key, a server of one's own), each with "Use this" and its
//! settings. What the user picks or types goes to the core through the inbox; a secret typed goes there once and is
//! never shown again (the core says only whether one is set). The core alone knows which providers there are and
//! what each needs. The same menu as the Mac's (client/mac/Sources/KalinoMac/ModelMenu.swift); here it is only
//! what to show and what each choice sends, and the desktop draws it (win/ui.rs).

use crate::lang;
use crate::wire::Json;
use serde_json::{json, Value};

/// What a choice does: an event for the inbox as it is, or settings to ask the user for first, one box each, and
/// then the event made of the answers (answered()).
#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    Post(Json),
    Ask { provider: String, title: String, fields: Vec<Json>, then: Then },
}

/// What the answers to an Ask become: the provider used with them, or the one setting set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Then {
    Use,
    Set,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Entry {
    /// A line to read, not to pick, in a tone ("ok", "wait", "error", "tip" or none).
    Text { text: String, tone: String },
    Header(String),
    /// A choice; with no act, one that cannot be made.
    Item { title: String, checked: bool, act: Option<Act> },
    Sub { title: String, checked: bool, entries: Vec<Entry> },
    Separator,
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(Value::as_str).unwrap_or("")
}

fn list<'a>(v: &'a Value, k: &str) -> &'a [Value] {
    v.get(k).and_then(Value::as_array).map_or(&[], Vec::as_slice)
}

fn flag(v: &Value, k: &str) -> bool {
    v.get(k).and_then(Value::as_bool) == Some(true)
}

fn event(v: Value) -> Json {
    match v {
        Value::Object(m) => m,
        _ => Json::new(),
    }
}

/// The first line about the model: the one in use, or that no core has said.
pub fn line(status: &Json) -> String {
    match status.get("name").and_then(Value::as_str).unwrap_or("") {
        "" => lang::tr("Model: the core is not connected yet", &[]),
        name => lang::tr("Model: {name}", &[("name", name)]),
    }
}

/// Ordered to match the planner's wire tiers. Old "off" settings mean "none".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReasoningLevel { Off, Minimal, Low, Medium, High, XHigh, Max }

impl ReasoningLevel {
    pub const ALL: [Self; 7] = [Self::Off, Self::Minimal, Self::Low, Self::Medium, Self::High, Self::XHigh, Self::Max];
    pub fn as_str(self) -> &'static str {
        ["off", "minimal", "low", "medium", "high", "xhigh", "max"][self as usize]
    }
    pub fn parse(raw: &str) -> Self {
        match raw.trim().to_ascii_lowercase().as_str() {
            "" | "none" => Self::Off,
            "mid" => Self::Medium,
            s => Self::ALL.into_iter().find(|l| l.as_str() == s).unwrap_or(Self::Low),
        }
    }
    pub fn short_label(self) -> String {
        let labels = if lang::code() == "zh" { ["关闭", "极低", "低", "中", "高", "极高", "最大"] }
            else { ["Off", "Min", "Low", "Med", "High", "XHi", "Max"] };
        labels[self as usize].into()
    }
    fn description(self, zh: bool) -> String {
        let hint = if zh {
            ["简单指令，尽快回应", "轻量判断和短改写", "日常问答与操作", "多步骤任务", "复杂分析与核对", "深入推理与反复检查", "最复杂的任务，可能耗时更长"]
        } else {
            ["Simple commands", "Short edits", "Everyday tasks", "Multi-step work", "Complex analysis", "Detailed review", "Hardest tasks, may take longer"]
        };
        let wire = if self == Self::Off { "none" } else { self.as_str() };
        format!("{} ({wire}) · {}", self.short_label(), hint[self as usize])
    }
}

/// The model's part of the menu.
pub fn entries(status: &Json) -> Vec<Entry> {
    let st = Value::Object(status.clone());
    let in_use = s(&st, "use");
    let account = st.get("account").cloned().unwrap_or(Value::Null);
    let mut out = vec![Entry::Text { text: line(status), tone: if in_use.is_empty() { "wait" } else { "ok" }.into() }];
    if flag(&account, "signed_in") {
        out.push(Entry::Text { text: lang::tr("Signed in to ChatGPT as {email}", &[("email", s(&account, "email"))]),
                               tone: "ok".into() });
    } else if flag(&account, "waiting") {
        out.push(Entry::Text { text: lang::tr("Waiting for you to sign in in the browser…", &[]), tone: "wait".into() });
    }
    if !s(&st, "note").is_empty() {
        out.push(Entry::Text { text: s(&st, "note").into(), tone: s(&st, "tone").into() });
    }
    if st.get("groups").and_then(Value::as_array).is_none() {
        return out;
    }
    let zh = lang::code() == "zh";
    let main = ReasoningLevel::parse(st["reasoning"].as_str().unwrap_or("low"));
    let note = || Entry::Text { tone: "tip".into(), text: if zh {
        "模型拒绝所选档位时，可能改用兼容档位或默认值。"
    } else { "Unsupported levels may fall back to a supported level or default." }.into() };
    out.push(Entry::Header(if zh { "主助手 · 下次请求生效" } else { "Main assistant · next request" }.into()));
    out.push(Entry::Sub { title: if zh { "主助手模型" } else { "Main model" }.into(), checked: false, entries: pick(&st) });
    if !in_use.is_empty() {
        let mut entries: Vec<_> = ReasoningLevel::ALL.into_iter().map(|level| Entry::Item {
            title: level.description(zh), checked: main == level,
            act: Some(Act::Post(event(json!({"kind":"set","provider":in_use,"set":{"reasoning":level.as_str()}})))),
        }).collect();
        entries.push(note());
        let title = if zh { "主助手思考强度" } else { "Main reasoning" };
        out.push(Entry::Sub { title: format!("{title} · {}", main.short_label()), checked: false, entries });
    }
    if in_use == "chatgpt" && flag(&account, "signed_in") {
        let fast = s(&st, "speed") == "priority";
        out.push(Entry::Item { title: lang::tr("Fast mode", &[]), checked: fast,
            act: Some(Act::Post(event(json!({"kind": "set", "provider": "chatgpt",
                                             "set": {"speed": if fast { "" } else { "priority" }}})))) });
    }
    if let Some(bg) = st.get("background_model") {
        out.push(Entry::Header(if zh { "后台分身 · 仅影响新任务" } else { "Background · new jobs only" }.into()));
        let follow = if zh { "跟随主模型" } else { "Follow main model" };
        let label = if s(bg,"provider").is_empty() { follow.to_owned() }
            else { format!("{} / {}", s(bg,"provider"), s(bg,"model")) };
        let choice = |title: &str, provider: &str, model: &str| Entry::Item {
            title: title.into(), checked: provider == s(bg,"provider") && model == s(bg,"model"),
            act: Some(Act::Post(event(json!({"kind":"background_model","provider":provider,"model":model})))),
        };
        let mut entries = vec![choice(follow, "", "")];
        let mut under = "";
        for m in list(&st, "models") {
            let provider = s(m,"provider");
            if under != provider {
                entries.push(Entry::Header(s(m,"title").into()));
                under = provider;
            }
            entries.push(choice(s(m,"model"),provider,s(m,"model")));
        }
        let title = if zh { format!("后台分身模型 · {label}") } else { format!("Background model · {label}") };
        out.push(Entry::Sub { title, checked:false, entries });
        if let Some(level) = st["background_reasoning"].as_str() {
            let select = |value: &str, title: String| Entry::Item {
                title, checked: value == level,
                act: Some(Act::Post(event(json!({"kind":"background_reasoning","reasoning":value})))),
            };
            let follow = format!("{follow} ({})", main.short_label());
            let mut entries = vec![select("follow",follow.clone())];
            entries.extend(ReasoningLevel::ALL.into_iter().map(|l|select(l.as_str(), l.description(zh))));
            entries.push(note());
            let label = if level == "follow" { follow } else { ReasoningLevel::parse(level).short_label() };
            let title = if zh { format!("后台分身思考强度 · {label}") } else { format!("Background reasoning · {label}") };
            out.push(Entry::Sub { title, checked:false, entries });
        }
    }
    out.push(Entry::Header(if zh { "账号与服务商" } else { "Accounts and providers" }.into()));
    if flag(&account, "signed_in") {
        for (kind, title) in [("switch_chatgpt", "Switch ChatGPT account"), ("logout_chatgpt", "Sign out of ChatGPT")] {
            out.push(Entry::Item { title: lang::tr(title, &[]), checked: false,
                act: Some(Act::Post(event(json!({"kind": kind, "provider": "chatgpt"})))) });
        }
    }
    let mut connect = Vec::new();
    for g in list(&st, "groups") {
        connect.push(Entry::Header(s(g, "title").into()));
        for b in list(g, "providers") {
            let (title, detail) = (if s(b, "title").is_empty() { s(b, "id") } else { s(b, "title") }, s(b, "detail"));
            connect.push(Entry::Sub {
                title: if detail.is_empty() { title.into() } else {
                    lang::tr("{title} ({detail})", &[("title", title), ("detail", detail)])
                },
                checked: s(b, "id") == in_use,
                entries: provider(b),
            });
        }
    }
    out.push(Entry::Sub { title: lang::tr("Connect a model", &[]), checked: false, entries: connect });
    out
}

/// Pick a model: those the core lists (the provider in use, then the ChatGPT plan's once signed in), each under its
/// provider, the one in use ticked; picking one uses it from the next request on.
fn pick(st: &Value) -> Vec<Entry> {
    let mut out = Vec::new();
    let mut under = "";
    for m in list(st, "models") {
        let provider = s(m, "provider");
        if provider != under {
            out.push(Entry::Header(if s(m, "title").is_empty() { provider } else { s(m, "title") }.into()));
            under = provider;
        }
        out.push(Entry::Item {
            title: s(m, "model").into(),
            checked: flag(m, "on"),
            act: Some(Act::Post(event(json!({"kind": "use", "provider": provider, "set": {"model": s(m, "model")}})))),
        });
    }
    if out.is_empty() {
        out.push(Entry::Item { title: lang::tr("Sign in or add an API key first; the models show here", &[]),
                               checked: false, act: None });
    }
    out
}

/// One provider's submenu: use it (named as its sign-in while it needs one; what it still needs is asked for
/// first), and each of its settings.
fn provider(b: &Value) -> Vec<Entry> {
    let id = s(b, "id");
    let title = if s(b, "title").is_empty() { id } else { s(b, "title") };
    let needs_login = list(b, "needs").iter().any(|n| n.as_str() == Some("login"));
    let fields = list(b, "fields");
    let missing: Vec<Json> = fields.iter().filter(|f| flag(f, "missing")).filter_map(|f| f.as_object().cloned()).collect();
    let use_it = if needs_login {
        Act::Post(event(json!({"kind": "login", "provider": id})))
    } else if !missing.is_empty() {
        Act::Ask { provider: id.into(), title: title.into(), fields: missing, then: Then::Use }
    } else {
        Act::Post(event(json!({"kind": "use", "provider": id, "set": {}})))
    };
    let first = if needs_login && !s(b, "login").is_empty() { s(b, "login").to_string() } else { lang::tr("Use this", &[]) };
    let mut out = vec![Entry::Item { title: first, checked: false, act: Some(use_it) }, Entry::Separator];
    for f in fields {
        let name = s(f, "name");
        let ask = || Some(Act::Ask { provider: id.into(), title: title.into(),
                                     fields: f.as_object().cloned().into_iter().collect(), then: Then::Set });
        let choices: Vec<&str> = list(f, "choices").iter().filter_map(Value::as_str).collect();
        if !choices.is_empty() {
            out.push(Entry::Sub { title: s(f, "title").into(), checked: false, entries: choices.iter().map(|c| Entry::Item {
                title: c.to_string(),
                checked: *c == s(f, "value"),
                act: Some(Act::Post(event(json!({"kind": "set", "provider": id, "set": {name: c}})))),
            }).collect() });
        } else if flag(f, "secret") {
            let word = if flag(f, "set") { "{field} (set)…" } else { "{field} (not set)…" };
            out.push(Entry::Item { title: lang::tr(word, &[("field", s(f, "title"))]), checked: false, act: ask() });
        } else {
            let value = if s(f, "value").is_empty() { lang::tr("not set", &[]) } else { s(f, "value").to_string() };
            out.push(Entry::Item { title: lang::tr("{field}: {value}…", &[("field", s(f, "title")), ("value", &value)]),
                                   checked: false, act: ask() });
        }
    }
    out
}

/// The event an Ask's answers make, the answers by the fields' names in the order asked.
pub fn answered(provider: &str, then: Then, given: &[(String, String)]) -> Json {
    let values: Json = given.iter().map(|(k, v)| (k.clone(), Value::String(v.clone()))).collect();
    event(json!({"kind": if then == Then::Use { "use" } else { "set" }, "provider": provider, "set": values}))
}

/// What one setting's box asks: its heading (the provider and the setting), whether what is typed is hidden, a
/// line under it, the choices to pick from (none: typed), and what the box holds to start with.
#[derive(Debug, PartialEq)]
pub struct Question {
    pub heading: String,
    pub secret: bool,
    pub note: String,
    pub choices: Vec<String>,
    pub value: String,
}

pub fn question(provider_title: &str, field: &Json) -> Question {
    let f = Value::Object(field.clone());
    let secret = flag(&f, "secret");
    let kept = lang::tr("Kept on this computer only, readable by you alone.", &[]);
    Question {
        heading: format!("{provider_title}{}{}", lang::tr(": ", &[]), s(&f, "title")),
        secret,
        note: if !secret { String::new() } else if flag(&f, "set") {
            format!("{kept} {}", lang::tr("Already set; a new one replaces it", &[]))
        } else {
            kept
        },
        choices: list(&f, "choices").iter().filter_map(Value::as_str).map(String::from).collect(),
        value: if secret { String::new() } else { s(&f, "value").into() },
    }
}

/// What the user gave in a setting's box, as it goes to the core: trimmed; a secret left empty is no answer.
pub fn given(q: &Question, typed: &str) -> Option<String> {
    let v = typed.trim();
    if q.secret && v.is_empty() { None } else { Some(v.to_string()) }
}
