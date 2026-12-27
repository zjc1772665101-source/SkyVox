//! A hosted model as a planner asks it, the same for every provider: what its client offers (Client), its reply to
//! one request with its items as they came and what it took, and what its refusals mean (Error).

use std::fmt;

use serde_json::{json, Map, Value};

use crate::api;
use crate::spend::{Ledger, Refusal, Refused};

/// What a request holds, by name, each API its own: the conversation, the tools, how to think (Claude's system,
/// messages, thinking, max_tokens; the Responses API's instructions and items; both tools and effort).
pub type Asked = Map<String, Value>;

/// A piece of a reply as it comes: of its words; or of its call `at`, the call's place among the reply's calls (from 0,
/// one after another as the reply has them): the call's name, where the API says it first, or a piece of its arguments
/// (JSON). The pieces of two calls may come mixed.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Piece<'a> {
    Text(&'a str),
    Tool(usize, &'a str),
    Call(usize, &'a str),
}

impl<'a> Piece<'a> {
    /// What it is a piece of, as the trace and the tests name it ("text", "tool" or "call"), and the piece.
    pub fn named(&self) -> (&'static str, &'a str) {
        match *self {
            Piece::Text(p) => ("text", p),
            Piece::Tool(_, p) => ("tool", p),
            Piece::Call(_, p) => ("call", p),
        }
    }
}

/// What hears a reply as it comes, a piece at a time.
pub type Grew<'a> = &'a (dyn Fn(Piece) + Sync);

/// A hosted model's client (claude, chatgpt, chat).
pub trait Client: Send + Sync {
    fn disconnect(&self) {}
    fn model(&self) -> &str;
    /// Where it is asked; "" for its maker's own.
    fn url(&self) -> &str;
    /// What its calls are counted against; None where none is paid for.
    fn ledger(&self) -> Option<&Ledger>;
    /// One request. `stop` is set once it is given up; `grew` hears the reply as it comes.
    fn send(&self, asked: &Asked, stop: Option<&api::Stop>, grew: Option<Grew>) -> Result<Reply, Error>;
    /// A summary of the conversation a request held: the reply, and what goes first in the requests after it in the
    /// conversation's place ([] when no whole summary came).
    fn compact(&self, asked: &Asked) -> Result<(Reply, Vec<Value>), Error>;
    /// Opens a connection in the background, for a request about to come.
    fn connect(&self);
    /// Whether its replies come in pieces, told as they come (send's grew). False for one whose replies may come whole.
    fn pieces(&self) -> bool {
        false
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Reply {
    pub content: Vec<Value>,     // the reply's blocks or items as they came (they go back unchanged in the next request)
    pub stop: String,            // why it ended: end_turn, tool_use, max_tokens, refusal, completed, incomplete ...
    pub input_tokens: i64,       // prompt tokens neither read from the cache nor written to it
    pub cache_write: i64,
    pub cache_read: i64,
    pub output_tokens: i64,
    pub cost: f64,               // US dollars (0 when a subscription pays)
    pub seconds: f64,
    pub first: f64,              // seconds until the first block of the reply began
    pub request_id: String,
    pub model: String,           // the model that answered, as the API names it
    /// The reply asked for before this one in its place, and so on back: one whose thinking was cut off at the cap
    /// (stop OVERTHOUGHT, its tokens and cost estimated), then, asked for without the newest screenshot, one that named
    /// no clear target without it (stop UNSURE). None for a reply asked for once.
    pub before: Option<Box<Reply>>,
    /// Transparent record of requested vs effective thinking/reasoning effort and whether compatibility downgrade occurred.
    pub effort: Option<EffortResolution>,
    /// Redacted per-request timing and traffic telemetry (never contains user text, images, tool args, or keys).
    pub metrics: Option<RequestMetrics>,
}

/// Transparent record of thinking/reasoning effort resolution: distinguishes requested effort from what was actually
/// sent/applied, explicitly recording any compatibility downgrade instead of pretending thinking is disabled.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EffortResolution {
    pub requested_effort: String,
    pub effective_effort: String,
    pub downgraded: bool,
    pub reason: String,
}

impl EffortResolution {
    pub fn exact(requested: &str, effective: &str) -> EffortResolution {
        EffortResolution {
            requested_effort: requested.into(),
            effective_effort: effective.into(),
            downgraded: false,
            reason: String::new(),
        }
    }

    pub fn downgraded(requested: &str, effective: &str, reason: &str) -> EffortResolution {
        EffortResolution {
            requested_effort: requested.into(),
            effective_effort: effective.into(),
            downgraded: true,
            reason: reason.into(),
        }
    }

    pub fn as_json(&self) -> Value {
        json!({
            "requested_effort": self.requested_effort,
            "effective_effort": self.effective_effort,
            "downgraded": self.downgraded,
            "reason": self.reason,
        })
    }
}

/// Redacted per-turn request timing and payload metrics.
/// Strictly excludes user text, screenshot contents, tool arguments, URLs, and API keys.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RequestMetrics {
    pub request_bytes: usize,
    pub image_bytes: usize,
    pub history_image_bytes: usize,
    pub image_count: usize,
    pub ttft_ms: Option<u64>,
    pub first_action_ms: Option<u64>,
    pub total_ms: u64,
    pub attempts: u32,
    pub requested_effort: String,
    pub effective_effort: String,
    pub effort_downgraded: bool,
    pub effort_reason: String,
}

impl RequestMetrics {
    pub fn apply_effort(&mut self, resolution: &EffortResolution) {
        self.requested_effort = resolution.requested_effort.clone();
        self.effective_effort = resolution.effective_effort.clone();
        self.effort_downgraded = resolution.downgraded;
        self.effort_reason = resolution.reason.clone();
    }

    pub fn as_json(&self) -> Value {
        json!({
            "request_bytes": self.request_bytes,
            "image_bytes": self.image_bytes,
            "history_image_bytes": self.history_image_bytes,
            "image_count": self.image_count,
            "ttft_ms": self.ttft_ms,
            "first_action_ms": self.first_action_ms,
            "total_ms": self.total_ms,
            "attempts": self.attempts,
            "requested_effort": self.requested_effort,
            "effective_effort": self.effective_effort,
            "effort_downgraded": self.effort_downgraded,
            "effort_reason": self.effort_reason,
        })
    }
}

/// Converts elapsed seconds into whole milliseconds safely (clamping negative/non-finite values to 0).
pub fn ms_from_secs(seconds: f64) -> u64 {
    if !seconds.is_finite() || seconds <= 0.0 {
        0
    } else {
        (seconds * 1000.0).round() as u64
    }
}

/// Converts a positive streaming TTFT duration in seconds to milliseconds; returns None when no streaming TTFT was observed.
pub fn opt_ms_from_secs(seconds: f64) -> Option<u64> {
    (seconds.is_finite() && seconds > 0.0).then(|| ms_from_secs(seconds))
}

/// Counts encoded image bytes and image count inside a single message or content value across OpenAI Responses,
/// OpenAI Chat Completions, and Anthropic Messages wire formats. Skips UUID-only image references with null URL.
pub fn image_payload_bytes(v: &Value) -> (usize, usize) {
    match v {
        Value::Object(m) => {
            match m.get("type").and_then(Value::as_str) {
                Some("input_image") => {
                    let bytes = m.get("image_url").and_then(Value::as_str).map_or(0, str::len);
                    return (bytes, usize::from(bytes > 0));
                }
                Some("image_url") => {
                    let bytes = match m.get("image_url") {
                        Some(Value::String(s)) => s.len(),
                        Some(Value::Object(o)) => o.get("url").and_then(Value::as_str).map_or(0, str::len),
                        _ => 0,
                    };
                    return (bytes, usize::from(bytes > 0));
                }
                Some("image") => {
                    let bytes = m.get("source").and_then(|s| s.get("data")).and_then(Value::as_str).map_or(0, str::len);
                    return (bytes, usize::from(bytes > 0));
                }
                _ => {}
            }
            let mut bytes = 0usize;
            let mut count = 0usize;
            if let Some(content) = m.get("content") {
                let (b, c) = image_payload_bytes(content);
                bytes += b;
                count += c;
            }
            (bytes, count)
        }
        Value::Array(items) => {
            let mut bytes = 0usize;
            let mut count = 0usize;
            for item in items {
                let (b, c) = image_payload_bytes(item);
                bytes += b;
                count += c;
            }
            (bytes, count)
        }
        _ => (0, 0),
    }
}

/// Measures `(image_bytes, history_image_bytes, image_count)` across a conversation slice where the last `current_tail`
/// entries belong to the active turn and all earlier entries represent carried-over history.
pub fn measure_with_current_tail(items: &[Value], current_tail: usize) -> (usize, usize, usize) {
    if items.is_empty() {
        return (0, 0, 0);
    }
    let split = items.len().saturating_sub(current_tail);
    let mut total_bytes = 0usize;
    let mut history_bytes = 0usize;
    let mut total_count = 0usize;
    for (idx, item) in items.iter().enumerate() {
        let (b, c) = image_payload_bytes(item);
        total_bytes += b;
        total_count += c;
        if idx < split {
            history_bytes += b;
        }
    }
    (total_bytes, history_bytes, total_count)
}

/// Measures `(image_bytes, history_image_bytes, image_count)` assuming the final message represents the current turn.
pub fn measure_conversation_images(items: &[Value]) -> (usize, usize, usize) {
    measure_with_current_tail(items, 1)
}

impl Reply {
    pub fn prompt_tokens(&self) -> i64 {
        self.input_tokens + self.cache_write + self.cache_read
    }
}

pub const CUT_SHORT: [&str; 3] = ["length", "max_tokens", "max_output_tokens"];   // a reply's stop when out of tokens
/// A reply's stop when its thinking ran to the cap and it was cut off there, before its words or calls began.
pub const OVERTHOUGHT: &str = "overthought";
/// A reply's stop when it was asked for without the newest screenshot and named no clear target for what it does: it
/// was asked for again with the screenshot.
pub const UNSURE: &str = "unsure";
pub const EFFORTS: [&str; 7] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];   // least to most
/// The effort a planner asks for the least thinking a model takes with (its think "off"); where an API switches
/// thinking off (chat's SWITCHED), it is off.
pub const LEAST: &str = "none";

/// An explicit minimal budget still requests thinking.
pub fn is_off_or_least(effort: &str) -> bool {
    matches!(effort.trim().to_ascii_lowercase().as_str(), "off" | "none")
}

/// Known OpenAI models that explicitly accept `reasoning.effort = "none"` for minimal latency on short requests.
pub fn model_supports_none_effort(model: &str) -> bool {
    let m = model.trim().to_ascii_lowercase();
    let base = m.rsplit('/').next().unwrap_or(&m);
    base.starts_with("gpt-5.4") || base.starts_with("gpt-5.2") || base.starts_with("gpt-5.1")
}

/// Known minimum supported thinking/effort tier for specific models, returning `(effective_tier, downgrade_reason)`.
pub fn model_minimum_effort(provider: &str, model: &str) -> Option<(&'static str, &'static str)> {
    let m = model.trim().to_ascii_lowercase();
    let base = m.rsplit('/').next().unwrap_or(&m);
    if provider == "claude" || base.contains("claude") || base.contains("sonnet-5-5") || base.contains("opus-5-5")
        || base.contains("fable") || base.contains("mythos")
    {
        if base.contains("sonnet-5-5") {
            return Some(("between_tools", "claude_sonnet_5_5_between_tools_only"));
        }
        if base.contains("opus-5-5") || base.contains("fable") || base.contains("mythos") {
            return Some(("adaptive", "claude_model_always_thinks"));
        }
        return Some(("disabled", ""));
    }
    if base.contains("gemini-3.8") {
        return Some(("low", "gemini_3_8_minimum_low"));
    }
    if base.contains("gemini-3.5-flash-lite") {
        return Some(("minimal", "gemini_3_5_flash_lite_minimum_minimal"));
    }
    if (base == "o1" || base.starts_with("o1-") || base == "o3" || base.starts_with("o3-")
        || base == "o4" || base.starts_with("o4-")) && !base.contains("none")
    {
        return Some(("low", "reasoning_model_minimum_low"));
    }
    if model_supports_none_effort(base) {
        return Some(("none", ""));
    }
    None
}

/// Maps a requested effort to the real wire effort for `(provider, model, switched)` and records transparently whether
/// a compatibility downgrade happened (never masquerading a non-zero thinking floor as disabled).
pub fn resolve_effort(provider: &str, model: &str, requested: &str, switched: bool) -> EffortResolution {
    let req = requested.trim();
    if req.is_empty() {
        return EffortResolution::exact("", "");
    }
    let req_lower = req.to_ascii_lowercase();
    if switched {
        return if is_off_or_least(&req_lower) {
            EffortResolution::exact(req, "disabled")
        } else {
            EffortResolution::exact(req, &req_lower)
        };
    }
    if provider == "claude" {
        if is_off_or_least(&req_lower) {
            return match model_minimum_effort("claude", model) {
                Some(("disabled", _)) | None => EffortResolution::exact(req, "disabled"),
                Some((min, reason)) => EffortResolution::downgraded(req, min, reason),
            };
        }
        return EffortResolution::exact(req, &req_lower);
    }
    if is_off_or_least(&req_lower) {
        if model_supports_none_effort(model) {
            return EffortResolution::exact(req, "none");
        }
        if let Some((min, reason)) = model_minimum_effort(provider, model) {
            if req_lower == min && req_lower != "off" {
                return EffortResolution::exact(req, min);
            }
            return EffortResolution::downgraded(req, min, if reason.is_empty() { "model_minimum_effort" } else { reason });
        }
        return EffortResolution::exact(req, LEAST);
    }
    if let Some((min, reason)) = model_minimum_effort(provider, model) {
        if let (Some(req_pos), Some(min_pos)) = (
            EFFORTS.iter().position(|e| *e == req_lower),
            EFFORTS.iter().position(|e| *e == min),
        ) {
            if req_pos < min_pos {
                return EffortResolution::downgraded(req, min, if reason.is_empty() { "model_minimum_effort" } else { reason });
            }
        }
    }
    EffortResolution::exact(req, &req_lower)
}

/// The reasoning effort to ask for once a model has turned `asked` down, from the ones its refusal names ("...
/// Supported values are: 'low', 'medium', 'high', 'xhigh', and 'max'."): for "none" / "minimal", which ask for as
/// little as there is, the least of them; else the nearest one up (the most, when none is up). "" when the refusal
/// names none.
pub fn effort_instead(refusal: &str, asked: &str) -> String {
    let named = refusal.split_once("upported values are:").map_or("", |(_, after)| after);
    let took: Vec<&str> = EFFORTS.into_iter().filter(|e| named.contains(&format!("'{e}'"))).collect();
    let Some(at) = EFFORTS.iter().position(|e| *e == asked) else { return String::new() };
    if took.is_empty() {
        return String::new();
    }
    if asked == "minimal" || asked == "none" {
        return took[0].into();
    }
    let up = took.iter().find(|e| EFFORTS.iter().position(|x| x == *e).unwrap_or(0) >= at);
    up.unwrap_or(&took[took.len() - 1]).to_string()
}

/// The API turned the account down: `why` is "credit" (nothing left to spend) or "key" (a key it does not take).
/// Asking again changes nothing, so the session stops.
#[derive(Clone, Debug, PartialEq)]
pub struct AccountError {
    pub why: String,
    pub message: String,
}

pub const CREDIT_CODES: [&str; 2] = ["insufficient_quota", "credit_balance_exhausted"];   // OpenAI's, on a 429
pub const CREDIT_WORDS: [&str; 3] = ["credit balance", "insufficient balance", "no credits"];   // Anthropic, DeepSeek, OpenAI

/// What an API's error says about the account, when it says something: 401 and 403 the key; 402, a credit code or
/// words about credit, the credit. A 429 that is only too many requests at once says nothing about it.
pub fn account_error(status: u16, code: &str, message: &str) -> Option<AccountError> {
    let said = |why: &str| Some(AccountError { why: why.into(), message: message.into() });
    if status == 401 || status == 403 {
        return said("key");
    }
    let lower = message.to_lowercase();
    if status == 402 || CREDIT_CODES.contains(&code) || CREDIT_WORDS.iter().any(|w| lower.contains(w)) {
        return said("credit");
    }
    None
}

/// What becomes of a request no reply came of.
#[derive(Clone, Debug)]
pub enum Error {
    /// The request's own fate: the API's error answer, never sent, no answer in time, cut off, given up.
    Api(api::Error),
    /// The ledger would not have the call made.
    Spend(Refused),
    /// The API turned the account down.
    Account(AccountError),
    /// The ChatGPT plan refused the request: OpenAI's error code (not eligible, usage limit, ...) and its words.
    Plan { code: String, message: String },
    /// Not signed in with ChatGPT, or the sign-in did not complete.
    SignIn(String),
}

impl Error {
    /// The API's error answer, when that is what this is.
    pub fn api(&self) -> Option<&api::ApiError> {
        match self {
            Error::Api(api::Error::Api(e)) => Some(e),
            _ => None,
        }
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Api(e) => e.fmt(f),
            Error::Spend(r) => r.fmt(f),
            Error::Account(a) => write!(f, "{}: {}", a.why, a.message),
            Error::Plan { code, message } => write!(f, "{code}: {message}"),
            Error::SignIn(s) => f.write_str(s),
        }
    }
}

impl std::error::Error for Error {}

impl From<api::Error> for Error {
    fn from(e: api::Error) -> Error {
        Error::Api(e)
    }
}

impl From<Refused> for Error {
    fn from(r: Refused) -> Error {
        Error::Spend(r)
    }
}

impl Refusal for Error {
    fn refused(&self) -> bool {
        matches!(self, Error::Api(e) if e.refused())
    }
}

/// An API's error as the account's when it says something about it, else as it came.
pub fn as_account(e: Error) -> Error {
    match &e {
        Error::Api(api::Error::Api(a)) => match account_error(a.status, &a.code, &a.to_string()) {
            Some(account) => Error::Account(account),
            None => e,
        },
        _ => e,
    }
}
