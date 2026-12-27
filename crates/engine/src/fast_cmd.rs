//! Deterministic short-command parser and executor.
//!
//! Only invoked on complete, confirmed utterances (`Speech { final: true }` or `Typed`) when the
//! core is idle and not awaiting approval/choice. Compound sentences, negations, conditionals,
//! questions, and ambiguous phrasing always return `None` and fall through to the planner.

use kalino_base::protocol::{Action, Json, ActionResultState};
use kalino_desktop::app_packs;
use kalino_desktop::drive::Desktop;
use kalino_desktop::media::{self, ControlOutcome, MediaIntent, VolumeIntent};
use serde_json::Value;
use std::time::Instant;

/// Maximum character length considered eligible for a deterministic short command.
const MAX_CMD_CHARS: usize = 28;
/// Default scroll notches for normal vertical scrolling.
const DEFAULT_SCROLL_NOTCHES: i32 = 6;
/// Large scroll notches for "scroll to bottom" / "scroll to top".
const EDGE_SCROLL_NOTCHES: i32 = 30;

/// Supported unambiguous short commands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FastCmd {
    ActivateApp(String),
    Browser(&'static str),
    Open(&'static str),
    MediaPause,
    MediaResume,
    MediaNext,
    MediaPrev,
    Scroll { down: bool, amount: i32 },
    VolumeMute { mute: Option<bool> },
    VolumeStep { up: bool },
}

impl FastCmd {
    pub fn kind_name(&self) -> &'static str {
        match self {
            Self::ActivateApp(_) => "activate_app",
            Self::Browser(_) => "keys",
            Self::Open(_) => "open_with",
            Self::MediaPause => "media_pause",
            Self::MediaResume => "media_resume",
            Self::MediaNext => "media_next",
            Self::MediaPrev => "media_prev",
            Self::Scroll { .. } => "scroll",
            Self::VolumeMute { .. } => "volume_mute",
            Self::VolumeStep { .. } => "volume_step",
        }
    }

    pub fn action_label(&self) -> &'static str {
        match self {
            Self::ActivateApp(_) => "切换应用",
            Self::Browser(_) => "浏览器快捷键",
            Self::Open(_) => "打开应用或目录",
            Self::MediaPause => "暂停媒体播放",
            Self::MediaResume => "继续媒体播放",
            Self::MediaNext => "切换到下一首",
            Self::MediaPrev => "切换到上一首",
            Self::Scroll { down: true, amount } if *amount >= EDGE_SCROLL_NOTCHES => "滑到底部",
            Self::Scroll { down: false, amount } if *amount >= EDGE_SCROLL_NOTCHES => "回到顶部",
            Self::Scroll { down: true, .. } => "向下滚动",
            Self::Scroll { down: false, .. } => "向上滚动",
            Self::VolumeMute { mute: Some(true) } => "开启静音",
            Self::VolumeMute { mute: Some(false) } => "取消静音",
            Self::VolumeMute { mute: None } => "切换静音",
            Self::VolumeStep { up: true } => "调大音量",
            Self::VolumeStep { up: false } => "调小音量",
        }
    }

    pub fn args_json(&self) -> Json {
        let (key, value) = match *self {
            Self::ActivateApp(ref app) => ("app", Value::from(app.as_str())),
            Self::Browser(combo)=>("combo",Value::from(combo)),
            Self::Open(app)=>("app",Value::from(app)),
            Self::MediaPause => ("action", Value::from("pause")),
            Self::MediaResume => ("action", Value::from("resume")),
            Self::MediaNext => ("action", Value::from("next")),
            Self::MediaPrev => ("action", Value::from("prev")),
            Self::Scroll { down, amount } => {
                // Kalino protocol: positive amount scrolls up, negative scrolls down.
                let magnitude = amount.saturating_abs();
                ("amount", Value::from(if down { -magnitude } else { magnitude }))
            }
            Self::VolumeMute { mute } => ("mute", Value::from(mute)),
            Self::VolumeStep { up } => ("direction", Value::from(if up { "up" } else { "down" })),
        };
        [(key.to_owned(), value)].into_iter().collect()
    }
}

/// Outcome of attempting to execute a deterministic short command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FastCmdOutcome {
    Done {
        state: ActionResultState,
        kind: String,
        args: Json,
        label: String,
        detail: String,
        reply: String,
        elapsed_ms: u64,
        writes: u32,
        reason: String,
    },
    Fallback {
        reason: String,
    },
}

impl FastCmdOutcome {
    pub fn write_attempts(&self) -> u32 {
        match self {
            Self::Done { writes, .. } => *writes,
            Self::Fallback { .. } => 0,
        }
    }

    pub fn result_state(&self) -> ActionResultState {
        match self {
            Self::Done { state, .. } => *state,
            Self::Fallback { .. } => ActionResultState::NotSent,
        }
    }
}

/// Scope binding for continuation commands such as "再滚一点" / "a little more".
/// Changing window or scroll container invalidates the continuation automatically.
#[derive(Clone, Debug, PartialEq)]
pub struct ScrollScope {
    pub down: bool,
    pub at: f64,
    pub window_id: String,
    pub container_id: String,
}

/// Extracts optional `container=<id>` from desktop scroll readback metadata.
pub fn parse_scroll_container(info: &str) -> String {
    info.split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'))
        .find_map(|tok| tok.strip_prefix("container="))
        .unwrap_or("")
        .to_string()
}

/// Execution backend for deterministic short commands; mockable for end-to-end engine tests.
pub trait FastCmdExecutor: Send + Sync {
    fn execute(&self, cmd: FastCmd, desktop: &dyn Desktop) -> FastCmdOutcome;
}

/// Default native executor using Windows GSMTC, Windows Core Audio, and direct `Desktop::execute`.
pub struct NativeFastCmdExecutor;

impl FastCmdExecutor for NativeFastCmdExecutor {
    fn execute(&self, cmd: FastCmd, desktop: &dyn Desktop) -> FastCmdOutcome {
        let started = Instant::now();
        let finish = |outcome| match outcome {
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
                elapsed_ms,
                reply: "未能确认操作结果，未重复发送".into(),
                writes,
                reason: "outcome_unknown_no_retry".into(),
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
                reply,
                detail,
                elapsed_ms,
                writes,
                reason: "accepted_pending_no_retry".into(),
            },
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
                    "native_verified".into()
                },
            },
            ControlOutcome::Fallback { reason } => FastCmdOutcome::Fallback { reason },
        };
        match cmd {
            FastCmd::ActivateApp(ref name) => {
                let action = Action {
                    kind: cmd.kind_name().into(),
                    args: cmd.args_json(),
                    label: cmd.action_label().into(),
                    ..Action::default()
                };
                match desktop.execute(&action, false) {
                    Ok((status, detail)) if status == "done" => finish(ControlOutcome::Done {
                        reply: format!("已切到 {name}"),
                        detail,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        writes: 1,
                    }),
                    Ok((status, detail)) => FastCmdOutcome::Fallback {
                        reason: format!("activate_app_{status}:{detail}"),
                    },
                    Err(_) => FastCmdOutcome::Fallback { reason: "activate_app_error".into() },
                }
            }
            FastCmd::Browser(combo) => {
                let Ok((window, app)) = desktop.focused() else {
                    return FastCmdOutcome::Fallback {
                        reason: "focus_unknown".into(),
                    };
                };
                if window.is_empty()
                    || !app_packs::pack(&app)
                        .is_some_and(|p| p.precondition == "focused_browser" && p.combos.contains(&combo))
                {
                    return FastCmdOutcome::Fallback {
                        reason: "browser_not_focused".into(),
                    };
                }
                let a = Action {
                    kind: "keys".into(),
                    window,
                    args: cmd.args_json(),
                    ..Default::default()
                };
                match desktop.execute(&a, false) {
                    Ok((status, detail)) if status == "done" => finish(ControlOutcome::Pending {
                        reply: format!("已发送 {combo}"),
                        detail,
                        elapsed_ms: started.elapsed().as_millis() as u64,
                        writes: 1,
                    }),
                    _ => uncertain(cmd, started),
                }
            }
            FastCmd::Open(name) => match app_packs::launch(name) {
                Ok(()) => finish(ControlOutcome::Pending {
                    reply: format!("已请求打开 {name}"),
                    detail: name.into(),
                    elapsed_ms: started.elapsed().as_millis() as u64,
                    writes: 1,
                }),
                Err(reason) => FastCmdOutcome::Fallback { reason },
            },
            FastCmd::MediaPause | FastCmd::MediaResume | FastCmd::MediaNext | FastCmd::MediaPrev => {
                let intent = match cmd {
                    FastCmd::MediaPause => MediaIntent::Pause,
                    FastCmd::MediaResume => MediaIntent::Resume,
                    FastCmd::MediaNext => MediaIntent::Next,
                    FastCmd::MediaPrev => MediaIntent::Prev,
                    _ => unreachable!(),
                };
                let fg_hint = desktop
                    .focused()
                    .ok()
                    .map(|(_, app)| app)
                    .filter(|s| !s.trim().is_empty());
                finish(media::execute_media(intent, fg_hint.as_deref()))
            }
            FastCmd::VolumeMute { mute } => {
                let intent = match mute {
                    Some(true) => VolumeIntent::Mute,
                    Some(false) => VolumeIntent::Unmute,
                    None => VolumeIntent::ToggleMute,
                };
                finish(media::execute_volume(intent))
            }
            FastCmd::VolumeStep { up } => {
                let intent = if up { VolumeIntent::StepUp } else { VolumeIntent::StepDown };
                finish(media::execute_volume(intent))
            }
            FastCmd::Scroll { down, amount } => {
                let action = Action {
                    kind: "scroll".into(),
                    args: cmd.args_json(),
                    label: cmd.action_label().into(),
                    ..Action::default()
                };
                match desktop.execute(&action, false) {
                    Ok((status, info)) if status == "done" => {
                        let elapsed_ms = started.elapsed().as_millis() as u64;
                        let state=scroll_state(down,amount,&info);
                        let reply = if state==ActionResultState::Unknown {
                            if down {"已向下滚动（未确认到达底部）".into()} else {"已向上滚动（未确认到达顶部）".into()}
                        } else if down && amount >= EDGE_SCROLL_NOTCHES {
                            "已滑到底部".into()
                        } else if !down && amount >= EDGE_SCROLL_NOTCHES {
                            "已回到顶部".into()
                        } else if down {
                            "已向下滚动".into()
                        } else {
                            "已向上滚动".into()
                        };
                        let detail = if info.is_empty() {
                            format!("desktop scroll amount={} ({elapsed_ms}ms)", action.args["amount"])
                        } else {
                            format!("{info} ({elapsed_ms}ms)")
                        };
                        let reason = if state == ActionResultState::Unknown {
                            "scroll_boundary_unconfirmed".into()
                        } else if amount >= EDGE_SCROLL_NOTCHES {
                            "scroll_boundary_verified".into()
                        } else {
                            "scroll_verified".into()
                        };
                        FastCmdOutcome::Done {
                            state,
                            kind: "scroll".into(),
                            args: action.args,
                            label: action.label,
                            detail,
                            reply,
                            elapsed_ms,
                            writes: 1,
                            reason,
                        }
                    }
                    Ok((status, why)) => {
                        let (state, writes) = if status == "failed" {
                            (ActionResultState::Failed, 1)
                        } else {
                            (ActionResultState::NotSent, 0)
                        };
                        FastCmdOutcome::Done {
                            state,
                            kind: cmd.kind_name().into(),
                            args: action.args,
                            label: action.label,
                            detail: format!("scroll_{status}:{why}"),
                            reply: "滚动未完成".into(),
                            elapsed_ms: started.elapsed().as_millis() as u64,
                            writes,
                            reason: format!("scroll_{status}"),
                        }
                    }
                    Err(_) => uncertain(cmd, started),
                }
            }
        }
    }
}

fn uncertain(cmd: FastCmd, started: Instant) -> FastCmdOutcome {
    FastCmdOutcome::Done {
        state: ActionResultState::Unknown,
        kind: cmd.kind_name().into(),
        args: cmd.args_json(),
        label: cmd.action_label().into(),
        detail: "delivery unknown".into(),
        reply: "未能确认操作结果".into(),
        elapsed_ms: started.elapsed().as_millis() as u64,
        writes: 1,
        reason: "delivery_unknown_no_retry".into(),
    }
}

/// Evaluates scroll readback evidence:
/// * Edge scroll ("滑到底"/"回到顶部") requires explicit directional boundary proof AND must not
///   be marked `Verified` when nested/infinite/unreadable scroll container flags are present.
/// * Normal incremental scroll (`amount < EDGE_SCROLL_NOTCHES`) reports `Verified` once delivered
///   (never falsely claiming boundary reached).
pub fn scroll_state(down: bool, amount: i32, info: &str) -> ActionResultState {
    let tokens: Vec<&str> = info
        .split(|c: char| c.is_whitespace() || matches!(c, ',' | ';'))
        .filter(|s| !s.is_empty())
        .collect();
    let ambiguous_boundary = tokens.iter().any(|s| {
        matches!(
            *s,
            "nested_container=true"
                | "infinite_scroll=true"
                | "unreadable=true"
                | "no_readback=true"
        )
    });
    let proof = if down {
        "scroll_at_end=true"
    } else {
        "scroll_at_top=true"
    };
    if amount < EDGE_SCROLL_NOTCHES {
        ActionResultState::Verified
    } else if !ambiguous_boundary && tokens.iter().any(|s| *s == proof) {
        ActionResultState::Verified
    } else {
        ActionResultState::Unknown
    }
}

pub fn continuation(raw: &str, last: Option<(bool, f64)>, now: f64) -> Option<FastCmd> {
    let (down, at) = last?;
    if !(0.0..=15.0).contains(&(now - at)) {
        return None;
    }
    match raw.trim().to_ascii_lowercase().as_str() {
        "再滚一点" | "a little more" => {}
        "再向下一点" if down => {}
        "再向上一点" if !down => {}
        _ => return None,
    }
    Some(FastCmd::Scroll { down, amount: 3 })
}

/// Scope-bound continuation: automatically invalidates "再滚一点" whenever the focused window
/// or active scroll container changes.
pub fn continuation_in_scope(
    raw: &str,
    last: Option<&ScrollScope>,
    now: f64,
    current_window: &str,
    current_container: &str,
) -> Option<FastCmd> {
    let scope = last?;
    if !scope.window_id.is_empty() && scope.window_id != current_window {
        return None;
    }
    if !scope.container_id.is_empty() && scope.container_id != current_container {
        return None;
    }
    continuation(raw, Some((scope.down, scope.at)), now)
}

pub fn numbered(raw:&str,count:usize)->Option<usize>{
    let lower=raw.trim().to_ascii_lowercase();
    let digits=lower.strip_prefix("click ").or_else(||lower.strip_prefix("点第")?.strip_suffix('个'))?.trim();
    if !digits.bytes().all(|b|b.is_ascii_digit()){return None}
    digits.parse::<usize>().ok()?.checked_sub(1).filter(|i|*i<count)
}

/// Chinese compound/conditional/negation markers that must always bypass deterministic matching.
const ZH_FORBIDDEN: &[&str] = &[
    // Compound / sequential / multi-step connectors
    "然后", "并且", "而且", "顺便", "顺手", "再帮", "接着", "之后", "以后", "完了", "同时",
    "还有", "以及", "另外", "再把", "再去", "再点", "再发", "再查", "再搜",
    // Conditionals / contrast / alternatives / causality
    "如果", "要是", "假如", "只要", "除非", "但是", "不过", "可是", "否则", "或者", "还是",
    "因为", "所以", "虽然", "哪怕", "万一",
    // Negations / mid-sentence self-corrections (note: "取消静音" is handled explicitly; "取消暂停" is rejected)
    "不要", "别", "不用", "不必", "不许", "不能", "不想", "没必要", "不是", "取消暂停",
    "别再", "先别", "先不要", "算了", "不对", "改成", "换成", "不，", "不,",
    // Non-media task verbs/nouns that could form complex intents
    "发给", "告诉", "截图", "搜索", "点赞", "收藏", "评论", "任务", "下载", "上传", "同步",
    "复制", "粘贴", "翻译", "标题",
];

/// English compound/conditional/negation words (matched on ASCII word boundaries).
const EN_FORBIDDEN_WORDS: &[&str] = &[
    "and", "then", "after", "before", "if", "unless", "but", "or", "while", "when", "because",
    "so", "don't", "dont", "not", "no", "never", "cancel", "without", "send", "copy", "open",
    "close", "download", "task",
];

const ZH_PREFIXES: &[&str] = &[
    "麻烦你帮我", "请你帮我", "麻烦帮我", "帮我先", "请你先", "麻烦你", "请帮我", "帮我",
    "给我", "麻烦", "请你", "那个", "现在", "立刻", "马上", "赶紧", "快点", "请", "嗯", "呃",
    "额", "哎", "诶", "喂", "嗨", "先",
];

const EN_PREFIXES: &[&str] = &[
    "could you please ", "can you please ", "would you please ", "could you ", "can you ",
    "would you ", "hey ", "hi ", "uh ", "um ", "please ", "pls ", "just ", "now ",
];

const ZH_SUFFIXES: &[&str] = &[
    "谢谢你", "谢谢", "谢了", "好不好", "行不行", "好吗", "行吗", "一会儿", "一会", "一下",
    "吧", "呀", "啊", "呢", "呗", "哈", "哦", "噢", "啦", "了", "嘛",
];

const EN_SUFFIXES: &[&str] = &[
    " thank you", " thanks", " please", " pls", " now", " a bit", " a little",
];

fn contains_ascii_word(haystack: &str, word: &str) -> bool {
    let bytes = haystack.as_bytes();
    let wlen = word.len();
    if wlen == 0 || bytes.len() < wlen {
        return false;
    }
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(word) {
        let abs = start + pos;
        let left_ok = abs == 0 || !bytes[abs - 1].is_ascii_alphanumeric();
        let right_idx = abs + wlen;
        let right_ok = right_idx == bytes.len() || !bytes[right_idx].is_ascii_alphanumeric();
        if left_ok && right_ok {
            return true;
        }
        start = abs + 1;
    }
    false
}

fn trim_edge_punct(s: &str) -> &str {
    s.trim_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '.' | '。' | '!' | '！' | ',' | '，' | '、' | '~' | '～' | '…' | ':' | '：' | '"' | '\'' | '“' | '”'
            )
    })
}

fn strip_politeness(raw_lower: &str) -> String {
    let mut s = trim_edge_punct(raw_lower);
    loop {
        let before = s;
        for p in ZH_PREFIXES {
            if let Some(rest) = s.strip_prefix(p) {
                let candidate = trim_edge_punct(rest);
                if !candidate.is_empty() {
                    s = candidate;
                    break;
                }
            }
        }
        for p in EN_PREFIXES {
            if let Some(rest) = s.strip_prefix(p) {
                let candidate = trim_edge_punct(rest);
                if !candidate.is_empty() {
                    s = candidate;
                    break;
                }
            }
        }
        for suf in ZH_SUFFIXES {
            if let Some(rest) = s.strip_suffix(suf) {
                let candidate = trim_edge_punct(rest);
                if !candidate.is_empty() {
                    s = candidate;
                    break;
                }
            }
        }
        for suf in EN_SUFFIXES {
            if let Some(rest) = s.strip_suffix(suf) {
                let candidate = trim_edge_punct(rest);
                if !candidate.is_empty() {
                    s = candidate;
                    break;
                }
            }
        }
        if s == before {
            break;
        }
    }
    // Collapse internal ASCII spaces while preserving exact wording.
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn activation(core: &str, raw: &str) -> Option<FastCmd> {
    let mut name = ["打开", "切到", "切换到", "切回", "唤起", "显示", "switch to ", "focus ", "show "]
        .iter().find_map(|verb| core.strip_prefix(verb))?.trim();
    name = name.strip_prefix("一下").unwrap_or(name).trim();
    for prefix in ["已经打开了的", "已经打开的", "后台的", "后台"] {
        if let Some(rest) = name.strip_prefix(prefix) {
            name = rest.trim();
            break;
        }
    }
    for suffix in ["界面", "窗口", "软件", "页面"] {
        if let Some(rest) = name.strip_suffix(suffix) {
            let rest = rest.trim();
            name = rest.strip_suffix('的').unwrap_or(rest).trim();
            break;
        }
    }
    let app = match name {
        "微信" | "wechat" | "weixin" => "微信",
        "t3" | "t3 code" => "T3",
        "edge" | "microsoft edge" | "浏览器" => "Edge",
        "chrome" | "google chrome" | "谷歌" | "谷歌浏览器" => "Chrome",
        "vs code" | "vscode" | "visual studio code" => "Visual Studio Code",
        "cursor" => "Cursor",
        "qq" => "QQ",
        "飞书" | "feishu" => "飞书",
        "钉钉" | "dingtalk" => "钉钉",
        "网易云" | "网易云音乐" => "网易云音乐",
        "终端" | "terminal" | "windows terminal" => "Windows Terminal",
        "设置" | "settings" => "设置",
        "资源管理器" | "文件夹" | "explorer" | "file explorer" => "Explorer",
        _ => {
            // Unknown titles must be a single short name. Never consume a task after an app.
            if !(1..=12).contains(&name.chars().count())
                || !name.chars().all(|c| c.is_alphanumeric() || c == '-')
                || !name.chars().any(char::is_alphabetic)
                || ["微信", "给", "发", "消息", "回复", "回个", "看", "搜", "查", "找", "点", "帮",
                    "并", "再", "和", "的", "打开", "切到", "切换", "关闭", "删除", "播放", "输入",
                    "写", "读", "添加", "新建", "标签页", "一下", "什么", "怎么", "最近", "通知"]
                    .iter().any(|word| name.contains(word))
            {
                return None;
            }
            // The parser lowercases English commands. Preserve the original title for the desktop.
            let start = raw.to_ascii_lowercase().rfind(name)?;
            &raw[start..start + name.len()]
        }
    };
    Some(FastCmd::ActivateApp(app.to_owned()))
}

/// Parses a complete, confirmed user utterance into an unambiguous [`FastCmd`], or `None` if it
/// should be handled by the LLM planner.
pub fn parse(raw: &str) -> Option<FastCmd> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.chars().count() > MAX_CMD_CHARS {
        return None;
    }
    // Reject questions and multi-clause separators up front.
    if trimmed.contains(['?', '？', ';', '；', '\n', '\r']) {
        return None;
    }

    let lower = trimmed.to_lowercase();
    if ["好吗","行吗","好不好","行不行","吗","么"].iter().any(|s|trim_edge_punct(&lower).ends_with(s)){return None}
    // Reject mid-sentence ellipsis corrections (e.g. "打开 Edge……不，打开设置").
    if trimmed.contains("……") || trimmed.contains("...") {
        return None;
    }
    use FastCmd::{Browser,Open};
    let exact=strip_politeness(&lower);
    match exact.as_str(){
        "新建标签页"|"打开新标签页"|"new tab"|"open new tab"=>return Some(Browser("ctrl+t")),
        "恢复关闭标签页"|"恢复关闭的标签页"|"reopen closed tab"=>return Some(Browser("ctrl+shift+t")),
        "下一个标签页"|"next tab"=>return Some(Browser("ctrl+tab")),
        "上一个标签页"|"previous tab"=>return Some(Browser("ctrl+shift+tab")),
        "前进"|"go forward"=>return Some(Browser("alt+right")),
        "后退"|"go back"=>return Some(Browser("alt+left")),
        "页内查找"|"find in page"=>return Some(Browser("ctrl+f")),
        "放大"|"zoom in"=>return Some(Browser("ctrl+=")),
        "缩小"|"zoom out"=>return Some(Browser("ctrl+-")),
        "重置缩放"|"reset zoom"=>return Some(Browser("ctrl+0")),
        "打开计算器"|"open calculator"=>return Some(Open("calculator")),
        "打开记事本"|"open notepad"=>return Some(Open("notepad")),
        "open explorer"=>return Some(Open("explorer")),
        "open browser"=>return Some(Open("browser")),
        "open edge"=>return Some(Open("edge")),
        "open chrome"=>return Some(Open("chrome")),
        "打开下载"|"打开下载目录"|"打开下载文件夹"|"open downloads"=>return Some(Open("downloads")),
        "打开桌面"|"打开桌面目录"|"open desktop"=>return Some(Open("desktop")),
        "打开文档"|"打开文档目录"|"open documents"=>return Some(Open("documents")),
        _=>{}
    }
    for (i,n) in ["一","二","三","四","五","六","七","八"].iter().enumerate(){
        if exact==format!("切到第{}个标签页",i+1)||exact==format!("切到第{n}个标签页")||exact==format!("switch to tab {}",i+1){
            return Some(Browser(app_packs::PACKS[0].combos[4+i]))
        }
    }
    // Reject compound sentences, conditionals, negations, and non-media multi-step intents.
    if ZH_FORBIDDEN.iter().any(|w| lower.contains(w)) {
        return None;
    }
    if EN_FORBIDDEN_WORDS.iter().any(|w| contains_ascii_word(&lower, w)) {
        return None;
    }

    let core = exact;
    if core.is_empty() {
        return None;
    }
    // Any remaining internal punctuation indicates multiple clauses (e.g. "暂停，点个赞").
    if core.contains([',', '，', '。', '、', '!', '！']) {
        return None;
    }

    match core.as_str() {
        // ---- Media pause ----
        "暂停"
        | "暂停下"
        | "暂停播放"
        | "暂停视频"
        | "暂停音乐"
        | "暂停歌"
        | "暂停歌曲"
        | "暂停音频"
        | "暂停电影"
        | "暂停剧"
        | "暂停一下视频"
        | "暂停一下音乐"
        | "暂停一下播放"
        | "停一下视频"
        | "停一下音乐"
        | "停一下播放"
        | "把视频暂停"
        | "把音乐暂停"
        | "把歌暂停"
        | "视频暂停"
        | "音乐暂停"
        | "播放暂停"
        | "pause"
        | "pause video"
        | "pause the video"
        | "pause music"
        | "pause the music"
        | "pause media"
        | "pause playback"
        | "pause audio"
        | "pause it"
        | "pause this" => Some(FastCmd::MediaPause),

        // ---- Media resume (intentionally does NOT capture bare "继续"/"continue") ----
        "继续播放"
        | "恢复播放"
        | "开始播放"
        | "继续播放视频"
        | "继续播放音乐"
        | "恢复播放视频"
        | "恢复播放音乐"
        | "播放视频"
        | "播放音乐"
        | "播放歌"
        | "播放歌曲"
        | "继续放"
        | "把视频继续播放"
        | "把音乐继续播放"
        | "视频继续播放"
        | "音乐继续播放"
        | "resume"
        | "resume video"
        | "resume the video"
        | "resume music"
        | "resume the music"
        | "resume media"
        | "resume playback"
        | "play video"
        | "play music"
        | "play media"
        | "unpause" => Some(FastCmd::MediaResume),

        // ---- Media next ----
        "下一首"
        | "下一曲"
        | "下一首歌"
        | "下一集"
        | "下一个视频"
        | "切下一首"
        | "换下一首"
        | "切歌"
        | "换一首"
        | "换首歌"
        | "跳到下一首"
        | "播下一首"
        | "播放下一首"
        | "下首歌"
        | "next song"
        | "next track"
        | "next video"
        | "skip track"
        | "skip song" => Some(FastCmd::MediaNext),

        // ---- Media previous ----
        "上一首"
        | "上一曲"
        | "上一首歌"
        | "上一集"
        | "上一个视频"
        | "切上一首"
        | "换上一首"
        | "回上一首"
        | "播上一首"
        | "播放上一首"
        | "上首歌"
        | "previous song"
        | "previous track"
        | "prev song"
        | "prev track"
        | "previous video"
        | "last song"
        | "last track" => Some(FastCmd::MediaPrev),

        // ---- Scroll down ----
        "往下滑"
        | "往下滑动"
        | "向下滑动"
        | "往下滑一些"
        | "向下滑一些"
        | "向下滑"
        | "往下滚"
        | "向下滚"
        | "往下滚动"
        | "向下滚动"
        | "往下翻"
        | "向下翻"
        | "往下翻页"
        | "向下翻页"
        | "再往下"
        | "再往下滑"
        | "再往下滚"
        | "再往下翻"
        | "再向下"
        | "下滑"
        | "下滚"
        | "下翻"
        | "往下面滑"
        | "往下面滚"
        | "scroll down"
        | "page down"
        | "scroll down more" => Some(FastCmd::Scroll {
            down: true,
            amount: DEFAULT_SCROLL_NOTCHES,
        }),

        // ---- Scroll up ----
        "往上滑"
        | "往上滑动"
        | "向上滑动"
        | "往上滑一些"
        | "向上滑一些"
        | "向上滑"
        | "往上滚"
        | "向上滚"
        | "往上滚动"
        | "向上滚动"
        | "往上翻"
        | "向上翻"
        | "往上翻页"
        | "向上翻页"
        | "再往上"
        | "再往上滑"
        | "再往上滚"
        | "再往上翻"
        | "再向上"
        | "上滑"
        | "上滚"
        | "上翻"
        | "往上面滑"
        | "往上面滚"
        | "scroll up"
        | "page up"
        | "scroll up more" => Some(FastCmd::Scroll {
            down: false,
            amount: DEFAULT_SCROLL_NOTCHES,
        }),

        // ---- Scroll to bottom ----
        "滑到底"
        | "滑到底部"
        | "滚到底"
        | "滚到底部"
        | "翻到底"
        | "翻到底部"
        | "拉到底"
        | "拉到底部"
        | "到底部"
        | "去底部"
        | "直接滑到底"
        | "scroll to bottom"
        | "scroll to the bottom"
        | "go to bottom" => Some(FastCmd::Scroll {
            down: true,
            amount: EDGE_SCROLL_NOTCHES,
        }),

        // ---- Scroll to top ----
        "回到顶部"
        | "滑到顶部"
        | "滑到顶"
        | "滚到顶部"
        | "滚到顶"
        | "翻到顶部"
        | "拉到顶部"
        | "拉到顶"
        | "回顶部"
        | "去顶部"
        | "到顶部"
        | "直接回到顶部"
        | "scroll to top"
        | "scroll to the top"
        | "back to top"
        | "go to top" => Some(FastCmd::Scroll {
            down: false,
            amount: EDGE_SCROLL_NOTCHES,
        }),

        // ---- Volume mute ----
        "静音"
        | "开启静音"
        | "打开静音"
        | "设成静音"
        | "设为静音"
        | "把声音关掉"
        | "关掉声音"
        | "关闭声音"
        | "关声音"
        | "声音关掉"
        | "声音静音"
        | "系统静音"
        | "电脑静音"
        | "mute"
        | "mute audio"
        | "mute sound"
        | "mute volume"
        | "mute system" => Some(FastCmd::VolumeMute { mute: Some(true) }),

        // ---- Volume unmute ----
        "取消静音"
        | "解除静音"
        | "关闭静音"
        | "退出静音"
        | "把声音打开"
        | "打开声音"
        | "开启声音"
        | "恢复声音"
        | "恢复音量"
        | "取消系统静音"
        | "unmute"
        | "unmute audio"
        | "unmute sound"
        | "unmute volume"
        | "unmute system" => Some(FastCmd::VolumeMute { mute: Some(false) }),

        // ---- Volume step up ----
        "声音大一点"
        | "声音大点"
        | "音量大一点"
        | "音量大点"
        | "调大声音"
        | "调大音量"
        | "声音调大"
        | "音量调大"
        | "声音调大一点"
        | "音量调大一点"
        | "把声音调大"
        | "把音量调大"
        | "把声音调大一点"
        | "把音量调大一点"
        | "大声一点"
        | "大声点"
        | "音量加"
        | "加音量"
        | "提高音量"
        | "增大音量"
        | "放大声音"
        | "声音放大"
        | "声音放大一点"
        | "再大声一点"
        | "再大一点声音"
        | "volume up"
        | "turn up volume"
        | "turn up the volume"
        | "turn volume up"
        | "louder"
        | "increase volume"
        | "raise volume" => Some(FastCmd::VolumeStep { up: true }),

        // ---- Volume step down ----
        "声音小一点"
        | "声音小点"
        | "音量小一点"
        | "音量小点"
        | "调小声音"
        | "调小音量"
        | "声音调小"
        | "音量调小"
        | "声音调小一点"
        | "音量调小一点"
        | "把声音调小"
        | "把音量调小"
        | "把声音调小一点"
        | "把音量调小一点"
        | "小声一点"
        | "小声点"
        | "音量减"
        | "减音量"
        | "降低音量"
        | "减小音量"
        | "声音放小"
        | "声音放小一点"
        | "再小声一点"
        | "再小一点声音"
        | "volume down"
        | "turn down volume"
        | "turn down the volume"
        | "turn volume down"
        | "quieter"
        | "softer"
        | "decrease volume"
        | "lower volume" => Some(FastCmd::VolumeStep { up: false }),

        _ => activation(&core, trimmed),
    }
}
