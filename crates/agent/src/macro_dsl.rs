//! Compact declarative action macro DSL and static safety validator.
//!
//! Designed for `cua-driver 0.87.0` declarative browser batches and local desktop workflows,
//! trimming 50%–65% of model output tokens compared to verbose JSON action arrays while enforcing
//! deterministic static safety checks before execution:
//!
//! Supported compact syntax (newline or `;` separated):
//! - `click @e12` / `click 320,480`
//! - `type @e5 "query"`
//! - `select @e8 "Newest"`
//! - `tab "GitHub"`
//! - `wait "Results" 2000`
//! - `expect selected "Page 1"` (also `text`, `visible`, `title`, `url`)
//! - `key "Ctrl+F"`
//! - `close_ok`
//! - `scroll -3` / `scroll @e4 5`

use serde_json::{json, Value};
use std::fmt;

/// Default maximum number of steps permitted in a single declarative macro.
pub const DEFAULT_MAX_STEPS: usize = 12;
/// Maximum permitted `wait` timeout in milliseconds.
pub const MAX_WAIT_TIMEOUT_MS: u32 = 60_000;
/// Maximum valid physical/logical coordinate magnitude for static sanity checking.
pub const MAX_COORD_PX: i32 = 32_768;

/// Element or coordinate target for macro actions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MacroTarget {
    /// Accessibility / snapshot element reference (`@e12`).
    Ref(String),
    /// Explicit screen coordinate (`x,y`).
    Point { x: i32, y: i32 },
}

impl fmt::Display for MacroTarget {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Ref(id) => write!(f, "@{id}"),
            Self::Point { x, y } => write!(f, "{x},{y}"),
        }
    }
}

/// Assertion kind for `expect <condition> "<value>"`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExpectCondition {
    Selected,
    Text,
    Visible,
    Title,
    Url,
}

impl ExpectCondition {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::Text => "text",
            Self::Visible => "visible",
            Self::Title => "title",
            Self::Url => "url",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.to_ascii_lowercase().as_str() {
            "selected" => Some(Self::Selected),
            "text" => Some(Self::Text),
            "visible" => Some(Self::Visible),
            "title" => Some(Self::Title),
            "url" => Some(Self::Url),
            _ => None,
        }
    }
}

/// Single step in the compact macro DSL.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MacroStep {
    Click { target: MacroTarget },
    Type { target: MacroTarget, text: String },
    Select { target: MacroTarget, option: String },
    Tab { query: String },
    Wait { text: String, timeout_ms: u32 },
    Expect { condition: ExpectCondition, value: String },
    Key { combo: String },
    /// Permit modal/window dismissal after preceding step and continue remaining steps.
    CloseOk,
    Scroll { target: Option<MacroTarget>, delta: i32 },
}

/// Error produced when parsing compact DSL text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "macro parse error at line {}: {}", self.line, self.message)
    }
}

impl std::error::Error for ParseError {}

/// Hard static validation failure (macro must NOT execute).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ValidationError {
    EmptyMacro,
    TooManySteps { count: usize, max_steps: usize },
    InvalidTarget { step_index: usize, detail: String },
    EmptyArgument { step_index: usize, field: &'static str },
    InvalidTimeout { step_index: usize, timeout_ms: u32 },
    InvalidScrollDelta { step_index: usize, delta: i32 },
}

/// High-risk static classification flagged for the unified safety gate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RiskKind {
    /// Destructive file/data/account operations (`delete`, `format`, `rm -rf`, `删除`, `格式化`, etc.).
    DestructiveAction,
    /// Payment, checkout, money transfer, or order submission.
    PaymentOrTransfer,
    /// Dangerous OS shortcuts or shell/admin commands (`Alt+F4`, `Win+R`, `powershell`, `regedit`, etc.).
    DangerousShortcutOrCommand,
    /// Attempt to type into a password/secret/OTP/PIN field or write credential material.
    PasswordOrSecretWrite,
}

impl RiskKind {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::DestructiveAction => "destructive_action",
            Self::PaymentOrTransfer => "payment_or_transfer",
            Self::DangerousShortcutOrCommand => "dangerous_shortcut_or_command",
            Self::PasswordOrSecretWrite => "password_or_secret_write",
        }
    }
}

/// Static risk annotation tied to a specific step index.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RiskFlag {
    pub step_index: usize,
    pub kind: RiskKind,
    pub detail: String,
}

/// Full result of [`validate_macro`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ValidationReport {
    /// `true` iff there are zero hard validation errors.
    pub ok: bool,
    pub errors: Vec<ValidationError>,
    pub risk_flags: Vec<RiskFlag>,
    /// `true` whenever any static high-risk flag is raised (must route through safety approval gate).
    pub requires_approval: bool,
    /// `true` when any step attempts a password/secret write and must be blocked by the credential guard.
    pub blocks_password_write: bool,
}

impl ValidationReport {
    pub fn to_json(&self) -> Value {
        json!({
            "ok": self.ok,
            "errors": self.errors.iter().map(|e| format!("{e:?}")).collect::<Vec<_>>(),
            "risk_flags": self.risk_flags.iter().map(|r| json!({
                "step_index": r.step_index,
                "kind": r.kind.as_str(),
                "detail": r.detail,
            })).collect::<Vec<_>>(),
            "requires_approval": self.requires_approval,
            "blocks_password_write": self.blocks_password_write,
        })
    }
}

/// Parse compact macro DSL text into a sequence of [`MacroStep`]s.
///
/// Statements may be separated by newlines or `;` (outside quoted strings).
/// Lines starting with `#` or `//` are treated as comments.
pub fn parse_macro(source: &str) -> Result<Vec<MacroStep>, ParseError> {
    let mut steps = Vec::new();
    for (idx, raw_line) in source.lines().enumerate() {
        let line_no = idx + 1;
        let stripped = strip_line_comment(raw_line).trim();
        if stripped.is_empty() {
            continue;
        }
        for stmt in split_statements(stripped, line_no)? {
            let trimmed = stmt.trim();
            if trimmed.is_empty() {
                continue;
            }
            let tokens = tokenize_statement(trimmed, line_no)?;
            if tokens.is_empty() {
                continue;
            }
            steps.push(parse_statement(&tokens, line_no)?);
        }
    }
    Ok(steps)
}

/// Format a slice of [`MacroStep`]s back into canonical compact DSL syntax.
///
/// Guaranteed to round-trip losslessly through [`parse_macro`].
pub fn format_macro(steps: &[MacroStep]) -> String {
    let mut lines = Vec::with_capacity(steps.len());
    for step in steps {
        let line = match step {
            MacroStep::Click { target } => format!("click {target}"),
            MacroStep::Type { target, text } => format!("type {target} {}", quote_str(text)),
            MacroStep::Select { target, option } => format!("select {target} {}", quote_str(option)),
            MacroStep::Tab { query } => format!("tab {}", quote_str(query)),
            MacroStep::Wait { text, timeout_ms } => format!("wait {} {timeout_ms}", quote_str(text)),
            MacroStep::Expect { condition, value } => {
                format!("expect {} {}", condition.as_str(), quote_str(value))
            }
            MacroStep::Key { combo } => format!("key {}", quote_str(combo)),
            MacroStep::CloseOk => "close_ok".to_string(),
            MacroStep::Scroll { target: Some(t), delta } => format!("scroll {t} {delta}"),
            MacroStep::Scroll { target: None, delta } => format!("scroll {delta}"),
        };
        lines.push(line);
    }
    lines.join("\n")
}

/// Convert [`MacroStep`]s to an equivalent structured JSON array.
pub fn steps_to_json(steps: &[MacroStep]) -> Value {
    let items: Vec<Value> = steps
        .iter()
        .map(|s| match s {
            MacroStep::Click { target } => json!({
                "op": "click",
                "target": target_to_json(target),
            }),
            MacroStep::Type { target, text } => json!({
                "op": "type",
                "target": target_to_json(target),
                "text": text,
            }),
            MacroStep::Select { target, option } => json!({
                "op": "select",
                "target": target_to_json(target),
                "option": option,
            }),
            MacroStep::Tab { query } => json!({
                "op": "tab",
                "query": query,
            }),
            MacroStep::Wait { text, timeout_ms } => json!({
                "op": "wait",
                "text": text,
                "timeout_ms": timeout_ms,
            }),
            MacroStep::Expect { condition, value } => json!({
                "op": "expect",
                "condition": condition.as_str(),
                "value": value,
            }),
            MacroStep::Key { combo } => json!({
                "op": "key",
                "combo": combo,
            }),
            MacroStep::CloseOk => json!({
                "op": "close_ok",
            }),
            MacroStep::Scroll { target, delta } => {
                let mut obj = json!({
                    "op": "scroll",
                    "delta": delta,
                });
                if let Some(t) = target {
                    obj["target"] = target_to_json(t);
                }
                obj
            }
        })
        .collect();
    Value::Array(items)
}

/// Convert a structured JSON step array back into [`MacroStep`]s.
pub fn steps_from_json(value: &Value) -> Result<Vec<MacroStep>, String> {
    let arr = value
        .as_array()
        .ok_or_else(|| "macro JSON must be an array of steps".to_string())?;
    let mut out = Vec::with_capacity(arr.len());
    for (idx, item) in arr.iter().enumerate() {
        let obj = item
            .as_object()
            .ok_or_else(|| format!("step {idx} must be a JSON object"))?;
        let op = obj
            .get("op")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("step {idx} missing string field 'op'"))?;
        let step = match op {
            "click" => MacroStep::Click {
                target: target_from_json(
                    obj.get("target")
                        .ok_or_else(|| format!("step {idx} click missing 'target'"))?,
                )?,
            },
            "type" => MacroStep::Type {
                target: target_from_json(
                    obj.get("target")
                        .ok_or_else(|| format!("step {idx} type missing 'target'"))?,
                )?,
                text: obj
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("step {idx} type missing 'text'"))?
                    .to_string(),
            },
            "select" => MacroStep::Select {
                target: target_from_json(
                    obj.get("target")
                        .ok_or_else(|| format!("step {idx} select missing 'target'"))?,
                )?,
                option: obj
                    .get("option")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("step {idx} select missing 'option'"))?
                    .to_string(),
            },
            "tab" => MacroStep::Tab {
                query: obj
                    .get("query")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("step {idx} tab missing 'query'"))?
                    .to_string(),
            },
            "wait" => MacroStep::Wait {
                text: obj
                    .get("text")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("step {idx} wait missing 'text'"))?
                    .to_string(),
                timeout_ms: obj
                    .get("timeout_ms")
                    .and_then(Value::as_u64)
                    .and_then(|v| u32::try_from(v).ok())
                    .ok_or_else(|| format!("step {idx} wait missing valid u32 'timeout_ms'"))?,
            },
            "expect" => {
                let cond_str = obj
                    .get("condition")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("step {idx} expect missing 'condition'"))?;
                let condition = ExpectCondition::parse(cond_str)
                    .ok_or_else(|| format!("step {idx} unknown expect condition '{cond_str}'"))?;
                let value = obj
                    .get("value")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("step {idx} expect missing 'value'"))?
                    .to_string();
                MacroStep::Expect { condition, value }
            }
            "key" => MacroStep::Key {
                combo: obj
                    .get("combo")
                    .and_then(Value::as_str)
                    .ok_or_else(|| format!("step {idx} key missing 'combo'"))?
                    .to_string(),
            },
            "close_ok" => MacroStep::CloseOk,
            "scroll" => {
                let target = match obj.get("target") {
                    Some(v) if !v.is_null() => Some(target_from_json(v)?),
                    _ => None,
                };
                let delta = obj
                    .get("delta")
                    .and_then(Value::as_i64)
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| format!("step {idx} scroll missing valid i32 'delta'"))?;
                MacroStep::Scroll { target, delta }
            }
            other => return Err(format!("step {idx} unknown op '{other}'")),
        };
        out.push(step);
    }
    Ok(out)
}

/// Statically validate a macro sequence against step bounds, structural invariants,
/// high-risk operations, and credential/password write guards.
pub fn validate_macro(steps: &[MacroStep], max_steps: usize) -> ValidationReport {
    let mut errors = Vec::new();
    let mut risk_flags = Vec::new();

    if steps.is_empty() {
        errors.push(ValidationError::EmptyMacro);
    }
    if steps.len() > max_steps {
        errors.push(ValidationError::TooManySteps {
            count: steps.len(),
            max_steps,
        });
    }

    for (idx, step) in steps.iter().enumerate() {
        match step {
            MacroStep::Click { target } => {
                validate_target(target, idx, &mut errors);
                inspect_target_risk(target, idx, &mut risk_flags);
            }
            MacroStep::Type { target, text } => {
                validate_target(target, idx, &mut errors);
                if text.is_empty() {
                    errors.push(ValidationError::EmptyArgument {
                        step_index: idx,
                        field: "text",
                    });
                }
                inspect_password_write(target, text, idx, &mut risk_flags);
                inspect_text_risk(text, idx, &mut risk_flags);
            }
            MacroStep::Select { target, option } => {
                validate_target(target, idx, &mut errors);
                if option.trim().is_empty() {
                    errors.push(ValidationError::EmptyArgument {
                        step_index: idx,
                        field: "option",
                    });
                }
                inspect_target_risk(target, idx, &mut risk_flags);
                inspect_text_risk(option, idx, &mut risk_flags);
            }
            MacroStep::Tab { query } => {
                if query.trim().is_empty() {
                    errors.push(ValidationError::EmptyArgument {
                        step_index: idx,
                        field: "query",
                    });
                }
                inspect_payment_only(query, idx, &mut risk_flags);
            }
            MacroStep::Wait { text, timeout_ms } => {
                if text.trim().is_empty() {
                    errors.push(ValidationError::EmptyArgument {
                        step_index: idx,
                        field: "text",
                    });
                }
                if *timeout_ms == 0 || *timeout_ms > MAX_WAIT_TIMEOUT_MS {
                    errors.push(ValidationError::InvalidTimeout {
                        step_index: idx,
                        timeout_ms: *timeout_ms,
                    });
                }
            }
            MacroStep::Expect { value, .. } => {
                if value.trim().is_empty() {
                    errors.push(ValidationError::EmptyArgument {
                        step_index: idx,
                        field: "value",
                    });
                }
            }
            MacroStep::Key { combo } => {
                if combo.trim().is_empty() {
                    errors.push(ValidationError::EmptyArgument {
                        step_index: idx,
                        field: "combo",
                    });
                }
                inspect_key_risk(combo, idx, &mut risk_flags);
            }
            MacroStep::CloseOk => {}
            MacroStep::Scroll { target, delta } => {
                if let Some(t) = target {
                    validate_target(t, idx, &mut errors);
                }
                if *delta == 0 || delta.abs() > 50 {
                    errors.push(ValidationError::InvalidScrollDelta {
                        step_index: idx,
                        delta: *delta,
                    });
                }
            }
        }
    }

    let blocks_password_write = risk_flags
        .iter()
        .any(|f| f.kind == RiskKind::PasswordOrSecretWrite);
    let requires_approval = !risk_flags.is_empty();

    ValidationReport {
        ok: errors.is_empty(),
        errors,
        risk_flags,
        requires_approval,
        blocks_password_write,
    }
}

/// Parse compact macro DSL and immediately run [`validate_macro`].
pub fn parse_and_validate(
    source: &str,
    max_steps: usize,
) -> Result<(Vec<MacroStep>, ValidationReport), ParseError> {
    let steps = parse_macro(source)?;
    let report = validate_macro(&steps, max_steps);
    Ok((steps, report))
}

// --- Static validation & risk inspection helpers ---

fn validate_target(target: &MacroTarget, step_index: usize, errors: &mut Vec<ValidationError>) {
    match target {
        MacroTarget::Ref(id) => {
            if id.is_empty()
                || !id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                errors.push(ValidationError::InvalidTarget {
                    step_index,
                    detail: format!("invalid element ref '@{id}'"),
                });
            }
        }
        MacroTarget::Point { x, y } => {
            if *x < 0 || *y < 0 || *x > MAX_COORD_PX || *y > MAX_COORD_PX {
                errors.push(ValidationError::InvalidTarget {
                    step_index,
                    detail: format!("coordinate ({x}, {y}) out of valid bounds [0, {MAX_COORD_PX}]"),
                });
            }
        }
    }
}

const DESTRUCTIVE_KEYWORDS: &[&str] = &[
    "rm -rf",
    "del /f",
    "rd /s",
    "format ",
    "mkfs",
    "diskpart",
    "drop table",
    "drop database",
    "truncate table",
    "shred ",
    "wipe",
    "erase",
    "delete",
    "uninstall",
    "格式化",
    "永久删除",
    "删除",
    "清空回收站",
    "销毁",
    "注销账号",
    "卸载",
];

const PAYMENT_KEYWORDS: &[&str] = &[
    "confirm payment",
    "pay now",
    "checkout",
    "wire transfer",
    "purchase",
    "buy now",
    "submit order",
    "立即支付",
    "确认付款",
    "支付",
    "付款",
    "转账",
    "汇款",
    "结算",
    "下单",
    "提现",
    "扣款",
];

const DANGEROUS_COMMAND_KEYWORDS: &[&str] = &[
    "powershell",
    "cmd.exe",
    "regedit",
    "bcdedit",
    "shutdown",
    "net user",
    "chmod 777",
    "curl | sh",
    "invoke-expression",
];

const PASSWORD_TARGET_KEYWORDS: &[&str] = &[
    "password",
    "passwd",
    "pwd",
    "passcode",
    "secret",
    "api_key",
    "apikey",
    "token",
    "otp",
    "pin",
    "cvv",
    "密码",
    "口令",
    "验证码",
];

fn inspect_target_risk(target: &MacroTarget, step_index: usize, flags: &mut Vec<RiskFlag>) {
    let MacroTarget::Ref(id) = target else {
        return;
    };
    let lower = id.to_lowercase();
    for &kw in DESTRUCTIVE_KEYWORDS {
        if lower.contains(kw.trim()) {
            flags.push(RiskFlag {
                step_index,
                kind: RiskKind::DestructiveAction,
                detail: format!("target '@{id}' matches destructive keyword '{kw}'"),
            });
            break;
        }
    }
    for &kw in PAYMENT_KEYWORDS {
        if lower.contains(kw.trim()) {
            flags.push(RiskFlag {
                step_index,
                kind: RiskKind::PaymentOrTransfer,
                detail: format!("target '@{id}' matches payment keyword '{kw}'"),
            });
            break;
        }
    }
}

fn inspect_password_write(
    target: &MacroTarget,
    text: &str,
    step_index: usize,
    flags: &mut Vec<RiskFlag>,
) {
    if let MacroTarget::Ref(id) = target {
        let id_lower = id.to_lowercase();
        if PASSWORD_TARGET_KEYWORDS
            .iter()
            .any(|kw| id_lower.contains(kw))
        {
            flags.push(RiskFlag {
                step_index,
                kind: RiskKind::PasswordOrSecretWrite,
                detail: format!("refused unapproved credential write to target '@{id}'"),
            });
            return;
        }
    }
    let text_lower = text.to_lowercase();
    if text_lower.contains("password=")
        || text_lower.contains("passwd=")
        || text_lower.contains("api_key=")
        || text_lower.contains("secret_key=")
        || text_lower.contains("bearer ")
        || text_lower.starts_with("sk-")
    {
        flags.push(RiskFlag {
            step_index,
            kind: RiskKind::PasswordOrSecretWrite,
            detail: "typed text looks like a password, API key, or bearer secret".to_string(),
        });
    }
}

fn inspect_text_risk(text: &str, step_index: usize, flags: &mut Vec<RiskFlag>) {
    let lower = text.to_lowercase();
    for &kw in DESTRUCTIVE_KEYWORDS {
        if lower.contains(kw) {
            flags.push(RiskFlag {
                step_index,
                kind: RiskKind::DestructiveAction,
                detail: format!("argument matches destructive keyword '{kw}'"),
            });
            break;
        }
    }
    inspect_payment_only(text, step_index, flags);
    for &kw in DANGEROUS_COMMAND_KEYWORDS {
        if lower.contains(kw) {
            flags.push(RiskFlag {
                step_index,
                kind: RiskKind::DangerousShortcutOrCommand,
                detail: format!("argument matches dangerous command '{kw}'"),
            });
            break;
        }
    }
}

fn inspect_payment_only(text: &str, step_index: usize, flags: &mut Vec<RiskFlag>) {
    let lower = text.to_lowercase();
    for &kw in PAYMENT_KEYWORDS {
        if lower.contains(kw) {
            flags.push(RiskFlag {
                step_index,
                kind: RiskKind::PaymentOrTransfer,
                detail: format!("argument matches payment keyword '{kw}'"),
            });
            break;
        }
    }
}

fn inspect_key_risk(combo: &str, step_index: usize, flags: &mut Vec<RiskFlag>) {
    let norm: String = combo
        .to_ascii_lowercase()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    const DANGEROUS_KEYS: &[&str] = &[
        "alt+f4",
        "ctrl+alt+del",
        "ctrl+alt+delete",
        "win+r",
        "meta+r",
        "super+r",
        "shift+delete",
        "shift+del",
    ];
    if DANGEROUS_KEYS.iter().any(|&k| norm == k) {
        flags.push(RiskFlag {
            step_index,
            kind: RiskKind::DangerousShortcutOrCommand,
            detail: format!("dangerous key shortcut '{combo}'"),
        });
    }
}

// --- Parser & formatter internals ---

#[derive(Clone, Debug, PartialEq, Eq)]
enum Token {
    Bare(String),
    Quoted(String),
}

impl Token {
    fn as_str(&self) -> &str {
        match self {
            Self::Bare(s) | Self::Quoted(s) => s.as_str(),
        }
    }
}

fn strip_line_comment(line: &str) -> &str {
    let mut in_quotes = false;
    let mut escaped = false;
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if in_quotes {
            if escaped {
                escaped = false;
            } else if b == b'\\' {
                escaped = true;
            } else if b == b'"' {
                in_quotes = false;
            }
        } else if b == b'"' {
            in_quotes = true;
        } else if b == b'#' {
            return &line[..i];
        } else if b == b'/' && i + 1 < bytes.len() && bytes[i + 1] == b'/' {
            return &line[..i];
        }
        i += 1;
    }
    line
}

fn split_statements(line: &str, line_no: usize) -> Result<Vec<&str>, ParseError> {
    let mut out = Vec::new();
    let mut in_quotes = false;
    let mut escaped = false;
    let mut start = 0usize;
    for (i, ch) in line.char_indices() {
        if in_quotes {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_quotes = false;
            }
        } else if ch == '"' {
            in_quotes = true;
        } else if ch == ';' {
            out.push(&line[start..i]);
            start = i + 1;
        }
    }
    if in_quotes {
        return Err(ParseError {
            line: line_no,
            message: "unterminated quoted string".to_string(),
        });
    }
    out.push(&line[start..]);
    Ok(out)
}

fn tokenize_statement(stmt: &str, line_no: usize) -> Result<Vec<Token>, ParseError> {
    let mut tokens = Vec::new();
    let mut chars = stmt.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        if ch == '"' {
            chars.next();
            let mut s = String::new();
            let mut closed = false;
            while let Some(c) = chars.next() {
                if c == '\\' {
                    let esc = chars.next().ok_or_else(|| ParseError {
                        line: line_no,
                        message: "dangling escape in quoted string".to_string(),
                    })?;
                    match esc {
                        '"' => s.push('"'),
                        '\\' => s.push('\\'),
                        'n' => s.push('\n'),
                        'r' => s.push('\r'),
                        't' => s.push('\t'),
                        other => {
                            s.push('\\');
                            s.push(other);
                        }
                    }
                } else if c == '"' {
                    closed = true;
                    break;
                } else {
                    s.push(c);
                }
            }
            if !closed {
                return Err(ParseError {
                    line: line_no,
                    message: "unterminated quoted string".to_string(),
                });
            }
            tokens.push(Token::Quoted(s));
        } else {
            let mut s = String::new();
            while let Some(&c) = chars.peek() {
                if c.is_whitespace() || c == '"' {
                    break;
                }
                s.push(c);
                chars.next();
            }
            tokens.push(Token::Bare(s));
        }
    }
    Ok(tokens)
}

fn parse_statement(tokens: &[Token], line_no: usize) -> Result<MacroStep, ParseError> {
    let Token::Bare(cmd) = &tokens[0] else {
        return Err(ParseError {
            line: line_no,
            message: "instruction name cannot be quoted".to_string(),
        });
    };
    let op = cmd.to_ascii_lowercase();
    match op.as_str() {
        "click" => {
            expect_arity(tokens, 2, "click", line_no)?;
            let target = parse_target(&tokens[1], line_no)?;
            Ok(MacroStep::Click { target })
        }
        "type" => {
            expect_arity(tokens, 3, "type", line_no)?;
            let target = parse_target(&tokens[1], line_no)?;
            let text = expect_string_token(&tokens[2], "type text", line_no)?;
            Ok(MacroStep::Type { target, text })
        }
        "select" => {
            expect_arity(tokens, 3, "select", line_no)?;
            let target = parse_target(&tokens[1], line_no)?;
            let option = expect_string_token(&tokens[2], "select option", line_no)?;
            Ok(MacroStep::Select { target, option })
        }
        "tab" => {
            expect_arity(tokens, 2, "tab", line_no)?;
            let query = expect_string_token(&tokens[1], "tab query", line_no)?;
            Ok(MacroStep::Tab { query })
        }
        "wait" => {
            if tokens.len() != 2 && tokens.len() != 3 {
                return Err(ParseError {
                    line: line_no,
                    message: format!("wait expects 1 or 2 arguments, got {}", tokens.len() - 1),
                });
            }
            let text = expect_string_token(&tokens[1], "wait text", line_no)?;
            let timeout_ms = if tokens.len() == 3 {
                tokens[2].as_str().parse::<u32>().map_err(|_| ParseError {
                    line: line_no,
                    message: format!("invalid wait timeout '{}'", tokens[2].as_str()),
                })?
            } else {
                5_000
            };
            Ok(MacroStep::Wait { text, timeout_ms })
        }
        "expect" => {
            expect_arity(tokens, 3, "expect", line_no)?;
            let cond_tok = match &tokens[1] {
                Token::Bare(s) => s,
                Token::Quoted(_) => {
                    return Err(ParseError {
                        line: line_no,
                        message: "expect condition must be a bare keyword (e.g. selected)".into(),
                    })
                }
            };
            let condition = ExpectCondition::parse(cond_tok).ok_or_else(|| ParseError {
                line: line_no,
                message: format!("unknown expect condition '{cond_tok}'"),
            })?;
            let value = expect_string_token(&tokens[2], "expect value", line_no)?;
            Ok(MacroStep::Expect { condition, value })
        }
        "key" => {
            expect_arity(tokens, 2, "key", line_no)?;
            let combo = expect_string_token(&tokens[1], "key combo", line_no)?;
            Ok(MacroStep::Key { combo })
        }
        "close_ok" => {
            expect_arity(tokens, 1, "close_ok", line_no)?;
            Ok(MacroStep::CloseOk)
        }
        "scroll" => {
            if tokens.len() == 2 {
                let delta = tokens[1].as_str().parse::<i32>().map_err(|_| ParseError {
                    line: line_no,
                    message: format!("invalid scroll delta '{}'", tokens[1].as_str()),
                })?;
                Ok(MacroStep::Scroll {
                    target: None,
                    delta,
                })
            } else if tokens.len() == 3 {
                let target = parse_target(&tokens[1], line_no)?;
                let delta = tokens[2].as_str().parse::<i32>().map_err(|_| ParseError {
                    line: line_no,
                    message: format!("invalid scroll delta '{}'", tokens[2].as_str()),
                })?;
                Ok(MacroStep::Scroll {
                    target: Some(target),
                    delta,
                })
            } else {
                Err(ParseError {
                    line: line_no,
                    message: format!("scroll expects 1 or 2 arguments, got {}", tokens.len() - 1),
                })
            }
        }
        unknown => Err(ParseError {
            line: line_no,
            message: format!("unknown macro instruction '{unknown}'"),
        }),
    }
}

fn expect_arity(
    tokens: &[Token],
    expected: usize,
    op: &str,
    line_no: usize,
) -> Result<(), ParseError> {
    if tokens.len() != expected {
        return Err(ParseError {
            line: line_no,
            message: format!(
                "{op} expects {} argument(s), got {}",
                expected - 1,
                tokens.len() - 1
            ),
        });
    }
    Ok(())
}

fn expect_string_token(tok: &Token, label: &str, line_no: usize) -> Result<String, ParseError> {
    match tok {
        Token::Quoted(s) => Ok(s.clone()),
        Token::Bare(s) => Err(ParseError {
            line: line_no,
            message: format!("{label} must be quoted (got bare token '{s}')"),
        }),
    }
}

fn parse_target(tok: &Token, line_no: usize) -> Result<MacroTarget, ParseError> {
    let Token::Bare(raw) = tok else {
        return Err(ParseError {
            line: line_no,
            message: "target must be an @ref or x,y coordinate".to_string(),
        });
    };
    if let Some(id) = raw.strip_prefix('@') {
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        {
            return Err(ParseError {
                line: line_no,
                message: format!("invalid element reference '{raw}'"),
            });
        }
        return Ok(MacroTarget::Ref(id.to_string()));
    }
    if let Some((xs, ys)) = raw.split_once(',') {
        let x = xs.parse::<i32>().map_err(|_| ParseError {
            line: line_no,
            message: format!("invalid coordinate x in '{raw}'"),
        })?;
        let y = ys.parse::<i32>().map_err(|_| ParseError {
            line: line_no,
            message: format!("invalid coordinate y in '{raw}'"),
        })?;
        if x < 0 || y < 0 || x > MAX_COORD_PX || y > MAX_COORD_PX {
            return Err(ParseError {
                line: line_no,
                message: format!("coordinate '{raw}' out of valid range [0, {MAX_COORD_PX}]"),
            });
        }
        return Ok(MacroTarget::Point { x, y });
    }
    Err(ParseError {
        line: line_no,
        message: format!("invalid target '{raw}' (expected @ref or x,y)"),
    })
}

fn quote_str(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

fn target_to_json(target: &MacroTarget) -> Value {
    match target {
        MacroTarget::Ref(id) => json!({ "ref": format!("@{id}") }),
        MacroTarget::Point { x, y } => json!({ "x": x, "y": y }),
    }
}

fn target_from_json(v: &Value) -> Result<MacroTarget, String> {
    let obj = v
        .as_object()
        .ok_or_else(|| "target JSON must be an object".to_string())?;
    if let Some(r) = obj.get("ref").and_then(Value::as_str) {
        let id = r.strip_prefix('@').unwrap_or(r);
        return Ok(MacroTarget::Ref(id.to_string()));
    }
    if let (Some(x), Some(y)) = (
        obj.get("x").and_then(Value::as_i64),
        obj.get("y").and_then(Value::as_i64),
    ) {
        return Ok(MacroTarget::Point {
            x: i32::try_from(x).map_err(|_| "x overflow".to_string())?,
            y: i32::try_from(y).map_err(|_| "y overflow".to_string())?,
        });
    }
    Err("target JSON must specify 'ref' or ('x', 'y')".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_dsl_parses_formats_and_roundtrips_with_json_and_saves_50_percent_bytes() {
        let script = r#"
            # Search GitHub issues and verify page state
            tab "GitHub"
            key "Ctrl+F"
            type @e5 "skyvox \"hover\"; test"
            select @e8 "Newest"
            click @e12
            wait "Results" 2000
            expect selected "Page 1"
            close_ok
        "#;

        let steps = parse_macro(script).unwrap();
        assert_eq!(steps.len(), 8);

        let formatted = format_macro(&steps);
        let reparsed = parse_macro(&formatted).unwrap();
        assert_eq!(reparsed, steps);

        // Also verify semicolon single-line form.
        let one_line = r#"tab "GitHub"; type @e5 "rust"; click @e12; close_ok"#;
        let inline_steps = parse_macro(one_line).unwrap();
        assert_eq!(inline_steps.len(), 4);

        // JSON bidirectional conversion.
        let json_val = steps_to_json(&steps);
        let from_json = steps_from_json(&json_val).unwrap();
        assert_eq!(from_json, steps);

        // Compact DSL saves > 50% size compared to equivalent JSON payload.
        let compact_json = serde_json::to_string(&json_val).unwrap();
        let saving = 1.0 - (formatted.len() as f64 / compact_json.len() as f64);
        assert!(
            saving > 0.50,
            "expected >50% size reduction vs JSON, got {:.1}% (dsl={} bytes, json={} bytes)",
            saving * 100.0,
            formatted.len(),
            compact_json.len()
        );

        let report = validate_macro(&steps, DEFAULT_MAX_STEPS);
        assert!(report.ok);
        assert!(!report.requires_approval);
        assert!(!report.blocks_password_write);
    }

    #[test]
    fn parser_rejects_unknown_instructions_and_malformed_targets() {
        assert!(parse_macro("exec \"rm -rf /\"").is_err());
        assert!(parse_macro("click @").is_err());
        assert!(parse_macro("click -10,20").is_err());
        assert!(parse_macro("click 99999,20").is_err());
        assert!(parse_macro("click not_a_target").is_err());
        assert!(parse_macro("type @e5 unquoted").is_err());
        assert!(parse_macro("type @e5 \"unterminated").is_err());
        assert!(parse_macro("expect bogus \"val\"").is_err());
        assert!(parse_macro("close_ok extra").is_err());
    }

    #[test]
    fn validator_enforces_step_limit_and_structural_rules() {
        // Empty macro rejected.
        let empty = validate_macro(&[], DEFAULT_MAX_STEPS);
        assert!(!empty.ok);
        assert!(empty.errors.contains(&ValidationError::EmptyMacro));

        // 13 steps exceeds DEFAULT_MAX_STEPS (12).
        let too_many: Vec<MacroStep> = (0..13)
            .map(|i| MacroStep::Click {
                target: MacroTarget::Ref(format!("e{i}")),
            })
            .collect();
        let rep = validate_macro(&too_many, DEFAULT_MAX_STEPS);
        assert!(!rep.ok);
        assert!(rep.errors.contains(&ValidationError::TooManySteps {
            count: 13,
            max_steps: 12
        }));

        // Invalid coordinate & zero timeout constructed programmatically are caught too.
        let bad_steps = vec![
            MacroStep::Click {
                target: MacroTarget::Point { x: -1, y: 10 },
            },
            MacroStep::Wait {
                text: "Loaded".into(),
                timeout_ms: 0,
            },
            MacroStep::Type {
                target: MacroTarget::Ref("e1".into()),
                text: "".into(),
            },
        ];
        let bad_rep = validate_macro(&bad_steps, DEFAULT_MAX_STEPS);
        assert!(!bad_rep.ok);
        assert_eq!(bad_rep.errors.len(), 3);
    }

    #[test]
    fn validator_flags_destructive_payment_dangerous_key_and_password_write() {
        let script = r#"
            type @password_input "my-secret-pass"
            type @e3 "rm -rf /tmp/data"
            click @btn_delete_account
            select @e8 "立即支付"
            key "Alt+F4"
        "#;
        let (steps, rep) = parse_and_validate(script, DEFAULT_MAX_STEPS).unwrap();
        assert_eq!(steps.len(), 5);
        assert!(rep.ok); // syntactically valid, gated by static risk flags
        assert!(rep.requires_approval);
        assert!(rep.blocks_password_write);

        assert!(rep
            .risk_flags
            .iter()
            .any(|f| f.step_index == 0 && f.kind == RiskKind::PasswordOrSecretWrite));
        assert!(rep
            .risk_flags
            .iter()
            .any(|f| f.step_index == 1 && f.kind == RiskKind::DestructiveAction));
        assert!(rep
            .risk_flags
            .iter()
            .any(|f| f.step_index == 2 && f.kind == RiskKind::DestructiveAction));
        assert!(rep
            .risk_flags
            .iter()
            .any(|f| f.step_index == 3 && f.kind == RiskKind::PaymentOrTransfer));
        assert!(rep
            .risk_flags
            .iter()
            .any(|f| f.step_index == 4 && f.kind == RiskKind::DangerousShortcutOrCommand));
    }
}
