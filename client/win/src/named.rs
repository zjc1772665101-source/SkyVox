//! What the name of an app means on Windows, and which of the windows Windows lists it finds: the other names of the
//! apps people ask for, the programs behind their windows and what starts them; then a window, front to back, by its
//! program, its name or its title, one on the screen before a minimized one (which is brought back rather than the
//! app started again), plus hidden tray-window & running single-instance activation planning. Without Windows' own
//! calls, so that it is checked anywhere.

use crate::lang;

/// Conversational prefixes users often say when referring to an already-running tray/background app.
const TARGET_PREFIXES: &[&str] = &[
    "已经打开了的",
    "已经打开的",
    "已打开的",
    "打开了的",
    "正在运行的",
    "运行中的",
    "托盘里的",
    "托盘中的",
    "托盘的",
    "托盘",
    "后台的",
    "后台",
    "隐藏的",
    "最小化的",
    "原来的",
    "已有的",
    "background ",
    "tray ",
    "hidden ",
    "minimized ",
    "running ",
    "existing ",
];

/// Strips whitespace and conversational tray/background prefixes (e.g. `"后台微信"` -> `"微信"`).
pub fn normalize_target(target: &str) -> String {
    let mut cur = target.trim().to_lowercase();
    loop {
        let mut stripped = false;
        for &prefix in TARGET_PREFIXES {
            if let Some(rest) = cur.strip_prefix(prefix) {
                let next = rest.trim();
                if !next.is_empty() {
                    cur = next.to_string();
                    stripped = true;
                    break;
                }
            }
        }
        if !stripped {
            break;
        }
    }
    cur
}

/// Maps common Chinese/localized app aliases into a canonical lowercase English identifier,
/// falling back to `lang::english`.
pub fn canonical_english(name: &str) -> String {
    let n = name.trim().to_lowercase();
    match n.as_str() {
        "微信" | "wechat" | "weixin" => "wechat".to_string(),
        "企业微信" | "企微" | "wecom" | "wxwork" => "wxwork".to_string(),
        "腾讯qq" | "qq" | "qqnt" => "qq".to_string(),
        "飞书" | "feishu" | "lark" => "feishu".to_string(),
        "钉钉" | "dingtalk" => "dingtalk".to_string(),
        "t3" | "t3 code" | "t3-code" | "t3code" => "t3 code".to_string(),
        "资源管理器" | "文件资源管理器" | "此电脑" | "我的电脑" | "explorer" | "file explorer" => {
            "explorer".to_string()
        }
        "微软浏览器" | "edge浏览器" | "edge" | "microsoft edge" | "msedge" => "msedge".to_string(),
        "谷歌" | "谷歌浏览器" | "chrome" | "google chrome" => "chrome".to_string(),
        _ => lang::english(&n).map_or(n, str::to_lowercase),
    }
}

/// Other names of the apps people ask for: what they are called, the programs behind their windows, and what
/// starts them. A name said in another language is first put in English (`canonical_english` / `lang::english`),
/// whatever the system's language.
pub fn known(target: &str) -> Option<(&'static [&'static str], &'static str)> {
    let said = normalize_target(target);
    let t = canonical_english(&said);
    Some(match t.as_str() {
        "chrome" | "google chrome" | "google" => (&["chrome"], "chrome"),
        "edge" | "microsoft edge" | "msedge" | "browser" => (&["msedge", "chrome"], "msedge"),
        "notepad" | "notes" | "textedit" => (&["notepad"], "notepad"),
        "finder" | "explorer" | "file explorer" | "files" | "this pc" => (&["explorer"], "explorer"),
        "terminal" | "windows terminal" | "command prompt" | "cmd" | "powershell" => {
            (&["windowsterminal", "powershell", "cmd", "openconsole"], "wt")
        }
        "calculator" | "calc" => (&["calculatorapp", "calc"], "calc"),
        "settings" | "system settings" | "system preferences" => (&["systemsettings"], "ms-settings:"),
        "paint" | "mspaint" => (&["mspaint"], "mspaint"),
        "word" | "microsoft word" => (&["winword"], "winword"),
        "excel" | "microsoft excel" => (&["excel"], "excel"),
        "powerpoint" | "microsoft powerpoint" => (&["powerpnt"], "powerpnt"),
        "wechat" | "weixin" => (&["weixin", "wechat"], "weixin"),
        "wxwork" | "wecom" => (&["wxwork"], "wxwork"),
        "qq" | "qqnt" => (&["qq", "qqnt"], "qq"),
        "feishu" | "lark" => (&["feishu", "lark"], "feishu"),
        "dingtalk" => (&["dingtalk"], "dingtalk"),
        "t3" | "t3 code" | "t3-code" | "t3code" => (&["t3 code", "t3-code", "t3code", "t3"], "T3 Code"),
        "vscode" | "vs code" | "visual studio code" | "code" => (&["code"], "code"),
        "task manager" => (&["taskmgr"], "taskmgr"),
        _ => return None,
    })
}

/// Known single-instance tray-resident Windows apps whose executable, when re-invoked while already
/// running, activates and pops up the existing main window instead of spawning a second instance.
pub fn is_single_instance_tray_app(exe: &str) -> bool {
    matches!(
        exe.trim().to_ascii_lowercase().as_str(),
        "weixin"
            | "wechat"
            | "qq"
            | "qqnt"
            | "feishu"
            | "lark"
            | "dingtalk"
            | "wxwork"
            | "tim"
            | "telegram"
            | "discord"
            | "slack"
            | "t3 code"
            | "t3-code"
            | "t3code"
    )
}

/// Dedicated main-window class names for tray-hiding Windows apps.
fn dedicated_main_classes(canon: &str) -> &'static [&'static str] {
    match canon {
        "wechat" => &["WeChatMainWndForPC", "mmui::MainWindow"],
        "wxwork" => &["WeWorkWindow"],
        "qq" => &["TXGuiFoundation"],
        "dingtalk" => &["StandardFrame_DingTalk"],
        _ => &[],
    }
}

/// Generic toolkit main-window class names (require matching exe/app and non-empty title).
fn framework_main_classes(canon: &str) -> &'static [&'static str] {
    match canon {
        "wechat" => &["Qt51514QWindowIcon"],
        "qq" | "feishu" | "dingtalk" | "t3 code" => &["Chrome_WidgetWin_1"],
        _ => &[],
    }
}

/// Filters out IME, tray notification sinks, message-only helpers, tooltips, and shadow windows so
/// hidden-window restoration never calls `ShowWindow` on an invisible utility HWND.
pub fn is_auxiliary_window_class(class: &str) -> bool {
    let c = class.trim();
    if c.is_empty() {
        return false;
    }
    if matches!(
        c,
        "IME"
            | "MSCTFIME UI"
            | "Default IME"
            | "GDI+ Hook Window Class"
            | "CicMarshalWndClass"
            | "OleMainThreadWndClass"
            | "tooltips_class32"
            | "#32768"
            | "Qt5ClipboardView"
            | "Chrome_MessageWindow"
            | "Chrome_SystemMessageWindow"
            | "NativeHWNDHost"
    ) {
        return true;
    }
    let lower = c.to_ascii_lowercase();
    lower.contains("trayicon")
        || lower.contains("traymessage")
        || lower.contains("notifyicon")
        || lower.contains("shadowwnd")
        || lower.contains("tooltip")
        || lower.contains("messagewindow")
        || lower.contains("msctfime")
        || lower.contains("default ime")
}

/// A window as finding one needs it.
pub struct Seen<'a> {
    pub exe: &'a str,         // the program's file name without ".exe", in lower case
    pub app: &'a str,
    pub title: &'a str,
    pub minimized: bool,
}

/// A top-level (possibly hidden/tray) or message-only candidate inspected when no visible window matches.
pub struct HiddenCandidate<'a> {
    pub exe: &'a str,         // lowercase executable stem without ".exe"
    pub app: &'a str,
    pub title: &'a str,
    pub class: &'a str,
    pub path: &'a str,        // full executable path on disk (for single-instance activation)
    pub visible: bool,
    pub minimized: bool,
    pub has_owner: bool,
    pub area: i64,            // pixel width * height (0 for message-only / zero-sized windows)
}

/// Pure-logic decision produced by [`plan_activation`] so `apps.rs` executes the fastest safe wake path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivationPlan {
    /// Raise an already-visible or taskbar-minimized window.
    VisibleWindow(usize),
    /// Unhide (`SW_SHOW` + `SW_RESTORE`) and raise a hidden tray main window.
    HiddenWindow(usize),
    /// Re-invoke the running single-instance process's exact exe path so it activates its existing window.
    SingleInstanceRelaunch { exe_path: String },
    /// No running match found; fall back to Start menu / title search / launch.
    LaunchFallback,
}

/// The windows in the order they are looked through: those on the screen front to back, then the minimized ones front
/// to back.
fn order<'a>(windows: &'a [Seen]) -> impl Iterator<Item = usize> + 'a {
    let at = move |minimized: bool| (0..windows.len()).filter(move |&i| windows[i].minimized == minimized);
    at(false).chain(at(true))
}

/// The window of the app `target` names, by its program, then its name, either of them in another language or in
/// English; by each, one on the screen before a minimized one.
pub fn window(target: &str, windows: &[Seen]) -> Option<usize> {
    let normalized = normalize_target(target);
    let t = normalized.strip_suffix(".exe").unwrap_or(&normalized);
    if t.is_empty() {
        return None;
    }
    let programs = known(t).map_or(&[][..], |k| k.0);
    let target_canon = canonical_english(t);
    let by = |f: &dyn Fn(&Seen) -> bool| order(windows).find(|&i| f(&windows[i]));
    by(&|w| programs.contains(&w.exe) || w.exe == t)
        .or_else(|| by(&|w| canonical_english(&w.app.to_lowercase()) == target_canon))
        .or_else(|| {
            by(&|w| {
                let app_low = w.app.to_lowercase();
                (t.chars().count() >= 2 && app_low.contains(t))
                    || (target_canon.chars().count() >= 2
                        && canonical_english(&app_low).contains(&target_canon))
            })
        })
}

/// The window with `words` in its title, one on the screen before a minimized one.
pub fn titled(words: &str, windows: &[Seen]) -> Option<usize> {
    let t = normalize_target(words);
    order(windows).find(|&i| t.chars().count() >= 2 && windows[i].title.to_lowercase().contains(&t))
}

fn candidate_matches_target(
    c: &HiddenCandidate<'_>,
    t: &str,
    programs: &[&str],
    target_canon: &str,
) -> bool {
    if programs.contains(&c.exe) || (!t.is_empty() && c.exe == t) {
        return true;
    }
    if dedicated_main_classes(target_canon)
        .iter()
        .any(|cls| cls.eq_ignore_ascii_case(c.class))
    {
        return true;
    }
    let app_low = c.app.to_lowercase();
    if !app_low.is_empty()
        && (canonical_english(&app_low) == target_canon
            || (t.chars().count() >= 2 && app_low.contains(t)))
    {
        return true;
    }
    let title_low = c.title.to_lowercase();
    if !title_low.is_empty() && canonical_english(&title_low) == target_canon {
        return true;
    }
    false
}

/// Selects the optimal activation strategy for `target`:
/// 1. Visible or minimized window (`VisibleWindow`)
/// 2. Hidden tray main window (`HiddenWindow` -> `SW_SHOW` + `SW_RESTORE` + foreground)
/// 3. Already-running single-instance tray process whose main window was destroyed (`SingleInstanceRelaunch`)
/// 4. Cold launch fallback (`LaunchFallback`)
pub fn plan_activation(
    target: &str,
    visible: &[Seen],
    hidden: &[HiddenCandidate],
) -> ActivationPlan {
    if let Some(idx) = window(target, visible) {
        return ActivationPlan::VisibleWindow(idx);
    }
    let normalized = normalize_target(target);
    let t = normalized.strip_suffix(".exe").unwrap_or(&normalized);
    if t.is_empty() {
        return ActivationPlan::LaunchFallback;
    }
    let programs = known(t).map_or(&[][..], |k| k.0);
    let target_canon = canonical_english(t);
    let dedicated = dedicated_main_classes(&target_canon);
    let framework = framework_main_classes(&target_canon);

    let mut best_hidden: Option<(i32, usize)> = None;
    let mut single_instance_path: Option<&str> = None;

    for (idx, c) in hidden.iter().enumerate() {
        if !candidate_matches_target(c, t, programs, &target_canon) {
            continue;
        }
        // Record the running single-instance executable path in case the main window was destroyed.
        if single_instance_path.is_none()
            && !c.path.trim().is_empty()
            && is_single_instance_tray_app(c.exe)
        {
            single_instance_path = Some(c.path.trim());
        }

        if is_auxiliary_window_class(c.class) {
            continue;
        }

        let is_dedicated = dedicated.iter().any(|cls| cls.eq_ignore_ascii_case(c.class));
        let is_framework = framework.iter().any(|cls| cls.eq_ignore_ascii_case(c.class));
        let title_trimmed = c.title.trim();
        let has_title = !title_trimmed.is_empty();
        let title_matches = has_title
            && (canonical_english(&title_trimmed.to_lowercase()) == target_canon
                || (t.chars().count() >= 2 && title_trimmed.to_lowercase().contains(t)));

        // Must be clearly identifiable as a restorable main window rather than a tiny 0x0 helper.
        let restorable = is_dedicated
            || (is_framework && !c.has_owner && has_title)
            || (!c.has_owner && has_title && c.area >= 100 * 100);
        if !restorable {
            continue;
        }

        let mut score = 0i32;
        if is_dedicated {
            score += 120;
        } else if is_framework {
            score += 80;
        }
        if title_matches {
            score += 60;
        } else if has_title {
            score += 20;
        }
        if !c.has_owner {
            score += 25;
        }
        if c.area >= 200 * 200 {
            score += 30;
        } else if c.area > 0 {
            score += 10;
        }
        if !c.visible {
            score += 5;
        }

        if best_hidden.map_or(true, |(best_score, _)| score > best_score) {
            best_hidden = Some((score, idx));
        }
    }

    if let Some((_, idx)) = best_hidden {
        return ActivationPlan::HiddenWindow(idx);
    }
    if let Some(exe_path) = single_instance_path {
        return ActivationPlan::SingleInstanceRelaunch {
            exe_path: exe_path.to_string(),
        };
    }
    ActivationPlan::LaunchFallback
}
