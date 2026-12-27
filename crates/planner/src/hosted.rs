//! A planner on a hosted model: all that Claude's (claude) and the others' (chatgpt) have alike.
//!
//! The conversation only grows: a request carries the steps before it as they went and came, so the API's prompt cache
//! reads them back, then the screenshot with what became of the last action and the words heard since. A reply the
//! core acts on joins it, one it gives up leaves no trace. Once it is long, its older steps are summarized in the
//! background (compact), and after max_calls steps on one request the planner asks whether to go on. A closer look
//! (zoom) is answered here, before any action runs. A spending cap reached, or an account or a plan turned down, ends
//! the session with a line that says so.
//!
//! A planner for one API gives its message format and nothing else (Format): how a request is put, how a reply's calls
//! are read and answered, how a reply goes back and how the trace shows it, and how a question of its own is asked.

use crate::brief::{answers, as_action, became, broke_off, check_answer, done_question, laid_out, only_waits, picture,
                   reply_text, round_and_round, screen_date, spend_of, stays_quiet, to_type, url_size, yes_answer,
                   yes_question, Acts, Begins, Call, Failed, GivenUp, Heard, ImageBudget, Machine, Planner,
                   TextPlanReply, TextPlanRequest, Writing, UNFINISHED};
use crate::brief::{how_it_ran, noted, taken};
use crate::compact::{starts_over, Compaction, Kept, Steps, MAX_STEPS};
use kalino_base::json::{self as pyjson, PLAIN};
use kalino_base::lang::tr;
use kalino_base::lexicon::{key_refused_line, no_credit_line, plan_limit_line, plan_refused_line, refused_line,
                           spend_limit_line, steps_line, unpriced_line};
use kalino_base::protocol::{step_parts, CheckDone, CheckYes, Decision, Json, Observation, Plan, Record, Step};
use kalino_base::protocol::Since;
use kalino_models::api::{self, Stop};
use kalino_models::chatgpt::LIMIT;
use kalino_models::reply::{measure_with_current_tail, ms_from_secs, opt_ms_from_secs, resolve_effort, Asked, Client,
                           Error, Piece, Reply, RequestMetrics, CUT_SHORT};
use kalino_models::spend::{priced_like, Refused};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// One call of a reply, read out of its API's form.
#[derive(Clone, Debug, PartialEq)]
pub struct ToolCall {
    pub name: String,
    pub args: Json,
    /// as it came, for its answer to name
    pub raw: Json,
    /// why it cannot run, as its answer says; "" when it can
    pub fault: String,
}

/// One step of the conversation: a request, and the reply the core acted on.
#[derive(Clone, Debug, Default)]
pub struct Exchange {
    /// the messages that asked for the reply ([] once a summary holds them)
    pub user: Vec<Value>,
    /// the reply's blocks or items as they came
    pub reply: Vec<Value>,
    /// history records there were when it was asked for
    pub seen: usize,
    /// the words it was asked with
    pub heard: Heard,
    /// the prompt it was asked with, in tokens
    pub tokens: i64,
    /// the summary in front of it when it was asked for
    pub gen: u64,
    /// closer looks before the reply: each reply and its answers
    pub between: Vec<Value>,
    /// its screenshots have gone for good, a line of text in their place
    pub collapsed: bool,
}

impl Kept for Exchange {
    fn tokens(&self) -> i64 {
        self.tokens
    }
    fn gen(&self) -> u64 {
        self.gen
    }
    fn first(&self) -> i64 {
        self.heard.first
    }
    fn without_user(&self) -> Exchange {
        Exchange { user: vec![], ..self.clone() }
    }
}

/// How a hosted planner asks (Python's HostedPlanner and ChatGPTPlanner fields, their defaults the same).
#[derive(Clone, Debug)]
pub struct Settings {
    /// "off" asks for the least thinking the model takes; "on", "auto" leave it to the model
    pub think: String,
    /// how much of it: low, medium, high, xhigh or max
    pub effort: String,
    /// a screenshot wider than this is shrunk to it
    pub width: usize,
    /// steps on one request before it asks to go on
    pub max_calls: usize,
    pub spoken: bool,
    pub alongside: bool,
    pub machine: Machine,
    /// the model it runs on as the system prompt names it, such as "deepseek-flash from DeepSeek"; "" names none
    pub runs_on: String,
    /// screenshots kept as pictures, for a format that collapses older ones (chatgpt)
    pub image_max: usize,
    /// how many collapse at once
    pub fold: usize,
    /// the screen's actions go as one function, act, with a list of them (chatgpt's ACT); false: each a function of
    /// its own. The kalino crate sets it for every provider in the chat dialect.
    pub act: bool,
}

impl Default for Settings {
    fn default() -> Settings {
        Settings { think: "on".into(), effort: "low".into(), width: 1280, max_calls: MAX_STEPS, spoken: false,
                   alongside: false, machine: Machine::default(), runs_on: String::new(), image_max: 6, fold: 3,
                   act: false }
    }
}

/// What a request is put together from, beside the conversation.
pub struct Context<'a> {
    pub s: &'a Settings,
    pub today: &'a str,
    /// the first screenshot's size as sent
    pub size: (u32, u32),
    pub model: &'a str,
}

/// The message format, each API's own.
pub trait Format: Send + Sync + 'static {
    /// The model, as an error names it.
    fn who(&self) -> &'static str {
        "the model"
    }

    /// What a request asks for, as the client's send and compact take it: the conversation with the system prompt,
    /// the tools and how to think.
    fn request(&self, c: &Context, conversation: Vec<Value>) -> Asked;

    /// Where in a request the conversation is.
    fn conversation_key(&self) -> &'static str;

    /// Whether the text a call of this tool writes is text it types (to_type reads it as it comes).
    fn types(&self, tool: &str) -> bool {
        tool == "type"
    }

    /// A reply's calls, each with why it cannot run when it cannot.
    fn calls(&self, reply: &[Value]) -> Vec<ToolCall>;

    /// The core's decision for a reply, its points scaled from the screenshot to the screen by (sx, sy).
    fn decide(&self, reply: &[Value], sx: f64, sy: f64, width: f64, height: f64) -> Result<Decision, Failed>;

    /// The messages of the next request: each call of the last reply with its answer (and whether that says it did not
    /// run), the screenshot, a line on it and the words heard since, where there are any.
    fn next(&self, url: &str, answers: &[(ToolCall, String, bool)], note: &str, words: &str) -> Vec<Value>;

    /// The answers to a reply that looks closer: each zoom with the area enlarged, each other call not run.
    fn closer(&self, reply: &[Value], obs: &Observation, sent: (u32, u32), width: usize) -> Result<Vec<Value>, Failed>;

    /// Whether a reply's closer look is answered, and the model asked again.
    fn looks(&self, _r: &Reply, stop: &Stop) -> bool {
        !stop.is_set()
    }

    /// A reply as the messages it goes back as.
    fn said(&self, reply: &[Value]) -> Vec<Value>;

    /// What the model hears besides the answer to a call of its that ran ("" for nothing): how such a call goes, where
    /// it left out what would have made it go otherwise (chatgpt's act click with no name).
    fn ran_with(&self, _call: &ToolCall) -> &'static str {
        ""
    }

    /// Before a plan's requests: the conversation they carry, which may change how the replies to them are read
    /// (chatgpt: whether an act click's name is needed, until the model has been told). A summary's request is not a
    /// plan's.
    fn before_asking(&self, _conversation: &[Value]) {}

    /// A reply as the trace shows it: its thinking, words and calls, in order.
    fn shown(&self, reply: &[Value]) -> Vec<String>;

    /// The model's answer to a question asked by itself, without thinking, with a picture when there is one.
    fn question(&self, client: &dyn Client, c: &Context, text: &str, url: &str) -> Result<Reply, Error>;

    /// Lets older screenshots go before the next request; a format that keeps them all does nothing.
    fn collapse(&self, _s: &Settings, _turns: &mut [Exchange]) {}

    /// Budget-aware screenshot collapsing: enforces compact image-count and historical image-byte limits.
    fn collapse_budget(&self, s: &Settings, turns: &mut [Exchange], _budget: &ImageBudget) {
        self.collapse(s, turns);
    }

    /// Builds a zero-image, tool-free text fast-path request for this format (None falls back to `question`).
    fn text_request(&self, _c: &Context, _req: &TextPlanRequest) -> Option<Asked> {
        None
    }

    /// The steps a call runs on the screen (none for a closer look, or one that changes nothing), as decide makes them:
    /// what of a reply ran is told the model call by call from them (brief's answers).
    fn parts(&self, c: &ToolCall) -> usize;

    /// What reads a reply's actions as it is written, each as soon as it is whole, its points scaled from the screenshot
    /// to the screen by (sx, sy); None for a format whose replies are taken whole.
    fn act_reader(&self, _s: &Settings, _sx: f64, _sy: f64, _width: f64, _height: f64) -> Option<Box<dyn ReadsActs>> {
        None
    }
}

/// Reads a reply's actions as the reply is written (Format::act_reader): told each piece as the client hears it (reply's
/// Piece), it gives the actions read whole by then, each as the model wrote it and as the core's step, or why the next
/// one cannot be read (after which it gives nothing more).
pub trait ReadsActs: Send {
    fn heard(&mut self, piece: Piece) -> Vec<(String, Result<Step, String>)>;
}

/// A reply some of whose actions the core acted on as it was read, and that broke off: when it was asked for (the
/// records there were), and its actions read, each as the model wrote it and the steps it makes. It joins no
/// conversation; the next request says what became of each of them (broke_off).
#[derive(Clone, Debug, Default)]
struct Broken {
    seen: usize,
    actions: Vec<(String, usize)>,
}

/// The core's decision for one reply: its calls as one action, those that cannot run left out; with no call, its words
/// as the last word to the user. `steps`: what one call does on the screen.
pub fn decided(who: &str, words: &str, calls: &[ToolCall], steps: impl Fn(&ToolCall) -> Result<Vec<Step>, Failed>)
               -> Result<Decision, Failed> {
    if calls.is_empty() {
        if words.is_empty() {
            return Err(Failed::Runtime(format!("{who}'s reply holds neither a call nor words")));
        }
        return Ok(Decision { kind: "say".into(), text: words.into(), ..Decision::default() });
    }
    if stays_quiet(&calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>()) {
        return Ok(Decision { kind: "say".into(), ..Decision::default() });
    }
    let each: Vec<Vec<Step>> = calls.iter().filter(|c| c.fault.is_empty()).map(&steps).collect::<Result<_, _>>()?;
    Ok(as_action(each.into_iter().flatten().collect(), words))
}

/// What the user hears when no more requests can be made: why, and what to do about it. None for an error that is no
/// such stop.
pub fn stop_line(e: &Error) -> Option<String> {
    Some(match e {
        Error::Plan { code, .. } => if code == LIMIT { plan_limit_line() } else { plan_refused_line() },
        Error::Account(a) => if a.why == "credit" { no_credit_line() } else { key_refused_line() },
        Error::Spend(Refused::Unpriced(model)) => unpriced_line(model, &priced_like(model)),
        Error::Spend(Refused::Uncounted { path, why }) => {
            let file = path.display().to_string();
            tr("SkyVox cannot keep count of what this API costs in {file} ({error}), so it makes no paid calls. \
                Stopping here.", &[("file", &file), ("error", why)])
        }
        Error::Spend(Refused::Cap(_)) => spend_limit_line(),
        _ => return None,
    })
}

/// A value with every object's keys in order, as json.dumps(sort_keys=True) writes it.
fn sorted_keys(v: &Value) -> Value {
    match v {
        Value::Object(m) => {
            let sorted: BTreeMap<&String, Value> = m.iter().map(|(k, x)| (k, sorted_keys(x))).collect();
            Value::Object(sorted.into_iter().map(|(k, x)| (k.clone(), x)).collect())
        }
        Value::Array(a) => Value::Array(a.iter().map(sorted_keys).collect()),
        other => other.clone(),
    }
}

/// A reply as far as it has come, for `writing` (telling): its words, and each call's name ("" until told) and arguments
/// by the call's place.
#[derive(Default)]
struct Written {
    words: String,
    calls: Vec<(String, String)>,
}

impl Written {
    fn call(&mut self, at: usize) -> (&mut String, &mut String) {
        while self.calls.len() <= at {
            self.calls.push(Default::default());
        }
        let (name, args) = &mut self.calls[at];
        (name, args)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InferencePreferences {
    pub reasoning: String,
    pub fast: bool,
}

#[derive(Default)]
struct State {
    preferences: Option<InferencePreferences>,
    budget: ImageBudget,
    turns: Vec<Exchange>,
    pending: HashMap<String, Exchange>,
    /// requests one of whose actions was told as the reply came (set_acts), with those actions as the model wrote them
    /// and their steps, and those of them the core accepted before their reply was in: those join the conversation once
    /// it is; one that breaks off is said in the next request (broken)
    told: HashMap<String, Vec<(String, usize)>>,
    early: HashSet<String>,
    broken: Option<Broken>,
    stops: HashMap<String, Stop>,
    /// requests the core gave up before their worker asked for them (a cancel can come first)
    cancelled: GivenUp,
    today: String,
    size: (u32, u32),
    summary: Compaction,
    steps: Steps,
    calls: Vec<Call>,
    metrics: Vec<RequestMetrics>,
    capped: bool,
}

fn add_preferences(asked: &mut Asked, text: &str) {
    for key in ["instructions", "system"] {
        if let Some(Value::String(system)) = asked.get_mut(key) {
            kalino_base::instructions::append(system, text);
            break;
        }
    }
}

struct Shared<F: Format> {
    client: Box<dyn Client>,
    format: F,
    s: Settings,
    state: Mutex<State>,
    writing: Mutex<Option<Writing>>,
    acts: Mutex<Option<Acts>>,
    begins: Mutex<Option<Begins>>,
}

/// A planner on a hosted model, in the message format `F`.
pub struct HostedPlanner<F: Format> {
    shared: Arc<Shared<F>>,
}

impl<F: Format> HostedPlanner<F> {
    pub fn new(client: Box<dyn Client>, format: F, s: Settings) -> HostedPlanner<F> {
        HostedPlanner { shared: Arc::new(Shared { client, format, s, state: Mutex::new(State::default()),
                                                  writing: Mutex::new(None), acts: Mutex::new(None),
                                                  begins: Mutex::new(None) }) }
    }

    pub fn settings(&self) -> &Settings {
        &self.shared.s
    }

    /// Configures per-turn zoom and historical image budget limits.
    pub fn set_image_budget(&self, budget: ImageBudget) {
        self.shared.lock().budget = budget;
    }

    /// Returns the active per-turn image and zoom budget.
    pub fn image_budget(&self) -> ImageBudget {
        self.shared.lock().budget.clone()
    }

    /// Until the summary under way is back, at most `seconds` (tests).
    pub fn summary_wait(&self, seconds: f64) {
        let job_wait = {
            let st = self.shared.lock();
            st.summary.wait_handle()
        };
        if let Some(wait) = job_wait {
            wait(seconds);
        }
    }
}

impl<F: Format> Shared<F> {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn context<'a>(&'a self, st: &'a State) -> Context<'a> {
        Context { s: &self.s, today: &st.today, size: st.size, model: self.client.model() }
    }

    /// A question of the planner's own (a second look, a yes), asked with the lock let go: the answer can take as long
    /// as the client waits, and the main loop's cancel and accept take the lock meanwhile.
    fn question(&self, said: &str, url: &str) -> Result<Reply, Error> {
        let (today, size) = {
            let st = self.lock();
            (st.today.clone(), st.size)
        };
        let c = Context { s: &self.s, today: &today, size, model: self.client.model() };
        self.format.question(self.client.as_ref(), &c, said, url)
    }

    /// A reply asked for again in another's place goes in after it (its before): the one whose thinking was cut off
    /// at the cap, which thought, then any asked for again without thinking.
    fn record(&self, st: &mut State, request: &str, r: &Reply, aside: bool) {
        if let Some(earlier) = r.before.as_deref() {
            self.record(st, request, earlier, aside);
        }
        st.calls.push(Call { request: request.into(), seconds: r.seconds, prompt_tokens: r.prompt_tokens(),
                             completion_tokens: r.output_tokens, cached_tokens: r.cache_read,
                             reply: self.format.shown(&r.content).join("\n"), finish: r.stop.clone(),
                             think: st.preferences.as_ref().map_or(self.s.think != "off", |p| p.reasoning != "off")
                                 && !aside && r.before.is_none(),
                             first: (r.first * 1000.0).round_ties_even() / 1000.0,
                             parts: -1, written: r.cache_write, cost: (r.cost * 1e6).round_ties_even() / 1e6,
                             model: r.model.clone() });
    }

    /// The actions of the replies since the model last spoke to the user, oldest first, as sorted JSON; a screenshot
    /// asked for is none.
    fn run(&self, st: &State) -> Vec<String> {
        let mut run: Vec<String> = Vec::new();
        for t in st.turns.iter().rev() {
            let calls = self.format.calls(&t.reply);
            if calls.is_empty() || stays_quiet(&calls.iter().map(|c| c.name.as_str()).collect::<Vec<_>>()) {
                break;
            }
            let these: Vec<String> = calls.iter().filter(|c| !c.fault.is_empty() || c.name != "screenshot")
                .map(|c| pyjson::dumps(&sorted_keys(&json!([c.name, c.args])), PLAIN)).collect();
            run.splice(0..0, these);
        }
        run
    }

    /// The conversation as a request carries it: the summary, then each step's messages and reply; with `cut`, the
    /// request that asked for step `cut` (up to its own messages).
    fn conversation(&self, st: &State, cut: Option<usize>) -> Vec<Value> {
        let mut out = st.summary.head.clone();
        let upto = cut.map_or(st.turns.len(), |c| c + 1);
        for (k, t) in st.turns[..upto.min(st.turns.len())].iter().enumerate() {
            out.extend(t.user.iter().cloned());
            if cut.map_or(true, |c| k < c) {
                out.extend(t.between.iter().cloned());
                out.extend(self.format.said(&t.reply));
            }
        }
        out
    }

    /// The messages after the conversation so far: with the screenshot, when it was taken (taken); the last call that
    /// ran answered with how it ran where the runtime said (how_it_ran).
    fn user(&self, st: &State, url: &str, said: &Heard, history: &[Record], unfinished: &str, since: &Since)
            -> Vec<Value> {
        let broke = st.broken.as_ref().map_or(String::new(), |b| broke_off(&b.actions, &history[b.seen.min(history.len())..]));
        let history = &history[..st.broken.as_ref().map_or(history.len(), |b| b.seen.min(history.len()))];
        let when = noted(&[&broke, &taken(since)]);
        let Some(last) = st.turns.last() else {
            return self.format.next(url, &[], &when, &laid_out(&[said.clone()], self.s.spoken, "")[0]);
        };
        let words = laid_out(&[last.heard.clone(), said.clone()], self.s.spoken, "")[1].clone();
        let calls = self.format.calls(&last.reply);
        if calls.is_empty() {
            let note = if unfinished.is_empty() { String::new() } else { UNFINISHED.replace("{why}", unfinished) };
            return self.format.next(url, &[], &noted(&[&note, &when]), &words);
        }
        let records = &history[last.seen.min(history.len())..];
        let names: Vec<&str> = calls.iter().map(|c| c.name.as_str()).collect();
        let each: Vec<(usize, String)> = calls.iter().map(|c| (self.format.parts(c), c.fault.clone())).collect();
        let said = if stays_quiet(&names) {
            each.iter().map(|(_, f)| if f.is_empty() { ("OK".to_string(), false) } else { (f.clone(), true) }).collect()
        } else {
            answers(&each, &became(records))
        };
        let stopped = said.iter().zip(&each).any(|((_, not), (_, fault))| *not && fault.is_empty());
        let mut ran: Vec<(ToolCall, String, bool)> = calls.into_iter().zip(said).map(|(c, (s, not))| (c, s, not)).collect();
        for (c, s, not) in ran.iter_mut() {
            let more = self.format.ran_with(c);
            if !*not && !more.is_empty() {
                *s = format!("{s}. {more}");
            }
        }
        if stopped {
            return self.format.next(url, &ran, &when, &words);
        }
        let how = how_it_ran(records);
        if let Some(r) = ran.iter_mut().rev().find(|r| !r.2 && r.0.name != "screenshot").filter(|_| !how.is_empty()) {
            r.1 = how;
        }
        self.format.next(url, &ran, &noted(&[&round_and_round(&self.run(st)), &when]), &words)
    }

    /// Hears one reply as it comes and tells `writing` of it. Only what `type` types is typed (Format::types): another
    /// tool's text is keys to press. An API that does not name the tool gives text to `type` alone. With a `reader`
    /// (set_acts), each action read whole is told as it comes. Its first piece of words or of a call is told to
    /// `begins` (set_begins): the model has begun to write it. What came so far is kept as it grows, each call's
    /// arguments apart (a piece is put after those before it, never copied with them). Once the request is given up
    /// (`stop`), no more of its actions is told.
    fn telling(self: &Arc<Self>, request: &str, reader: Option<Box<dyn ReadsActs>>, stop: &Stop,
               began_at: Instant, first_action_ms: Arc<Mutex<Option<u64>>>)
               -> impl Fn(Piece) + Sync + '_ {
        let heard: Mutex<Written> = Mutex::default();
        let reader = Mutex::new(reader);
        let request = request.to_string();
        let begun = AtomicBool::new(false);
        let stop = stop.clone();
        move |piece: Piece| {
            let (kind, said) = piece.named();
            if (kind != "text" || !said.is_empty()) && !begun.swap(true, Ordering::SeqCst) {
                if let Some(b) = self.begins.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                    b(&request);
                }
            }
            let got = reader.lock().unwrap_or_else(|e| e.into_inner()).as_mut().map(|r| r.heard(piece))
                .unwrap_or_default();
            if !got.is_empty() {
                let read: Vec<(String, usize)> = got.iter().filter_map(|(said, step)| step.as_ref().ok()
                    .map(|s| (said.clone(), step_parts(&s.kind, &s.args).len()))).collect();
                if !read.is_empty() {
                    let mut slot = first_action_ms.lock().unwrap_or_else(|e| e.into_inner());
                    if slot.is_none() {
                        *slot = Some(ms_from_secs(began_at.elapsed().as_secs_f64()));
                    }
                }
                self.lock().told.entry(request.clone()).or_default().extend(read);
                let acts = self.acts.lock().unwrap_or_else(|e| e.into_inner());
                for (_, each) in got {
                    if let Some(a) = acts.as_ref().filter(|_| !stop.is_set()) {
                        a(&request, each);
                    }
                }
            }
            let mut h = heard.lock().unwrap_or_else(|e| e.into_inner());
            match piece {
                Piece::Text(p) => h.words.push_str(p),
                Piece::Tool(at, name) => {
                    *h.call(at).0 = name.to_string();
                    return;
                }
                Piece::Call(at, p) => {
                    let (name, args) = h.call(at);
                    if !name.is_empty() && !self.format.types(name) {
                        return;
                    }
                    args.push_str(p);
                }
            }
            let writing = self.writing.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(w) = writing.as_ref() {
                let typed: Vec<String> = h.calls.iter().filter(|(name, _)| name.is_empty() || self.format.types(name))
                    .map(|(_, args)| to_type(args)).filter(|t| !t.is_empty()).collect();
                if typed.is_empty() { w(&request, &h.words, false) } else { w(&request, &typed.join("\n"), true) }
            }
        }
    }

    fn plan(self: &Arc<Self>, req: &Plan, stop: &Stop) -> Result<Decision, Failed> {
        let plan_t0 = Instant::now();
        let said = Heard::of(req);
        // Check step budget before capturing or resizing the screenshot so capped turns do 0 image work.
        let budget = {
            let mut st = self.lock();
            let turns = std::mem::take(&mut st.turns);
            st.turns = st.summary.swap(turns).0;
            if starts_over(&st.turns, said.first, &st.summary) {
                st.turns.clear();
                st.summary.restart();
            }
            let taken = st.steps.of(said.first);
            if taken >= self.s.max_calls {
                return Ok(Decision { kind: "say".into(), text: steps_line(taken), ..Decision::default() });
            }
            st.budget.clone()
        };
        let url = picture(&req.observation, self.s.width).map_err(Failed::Picture)?;
        let sent = url_size(&url).map_err(Failed::Picture)?;
        let (conversation, user, gen, current_tail_len) = {
            let mut st = self.lock();
            if st.today.is_empty() {
                st.today = screen_date(&req.observation);
                st.size = sent;
            }
            let user = self.user(&st, &url, &said, &req.history, &req.unfinished, &req.since);
            self.format.collapse_budget(&self.s, &mut st.turns, &budget);
            let mut conversation = self.conversation(&st, None);
            let tail_len = user.len();
            conversation.extend(user.iter().cloned());
            (conversation, user, st.summary.gen, tail_len)
        };
        self.format.before_asking(&conversation);
        let mut between: Vec<Value> = Vec::new();
        let s = &req.observation.screen;
        let scale = (s.width.f() / sent.0 as f64, s.height.f() / sent.1 as f64, s.width.f(), s.height.f());
        let streams = self.acts.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        // The conversation goes into the request as it is, and is taken back out of it for a closer look's request:
        // copied for each request, a long one made a step's work, and its memory, twice what it needed.
        let (asked_with, key) = (conversation.len(), self.format.conversation_key());
        // A single snapshot for this step, including any follow-up zoom requests.
        let preferences = self.lock().preferences.clone();
        let mut settings = self.s.clone();
        if let Some(p) = &preferences {
            settings.think = if p.reasoning == "off" { "off" } else { "on" }.into();
            if p.reasoning != "off" { settings.effort = p.reasoning.clone(); }
        }
        let mut kept = Some(conversation);
        let first_action_ms: Arc<Mutex<Option<u64>>> = Arc::new(Mutex::new(None));
        let mut agg_metrics = RequestMetrics::default();
        let requested_effort = if settings.think == "off" { "off".to_string() } else { settings.effort.clone() };
        // Each request hears its own reply from the start.
        let mut custom = kalino_base::instructions::current();
        if let Some(w)=req.transcript.last(){
            custom.push_str(&kalino_base::memory::personal::context(&w.text,kalino_base::memory::personal::local(self.client.url()),&format!("主助手 {}",req.request)));
        }
        let mut ask = |between: &[Value]| -> Result<Reply, Error> {
            let mut asked = {
                let st = self.lock();
                let mut all = kept.take().expect("the conversation, taken back after each request");
                all.truncate(asked_with);
                all.extend(between.iter().cloned());
                let context = Context { s: &settings, ..self.context(&st) };
                let mut request = self.format.request(&context, all);
                if preferences.as_ref().is_some_and(|p| p.fast) {
                    request.insert("service_tier".into(), Value::String("priority".into()));
                }
                request
            };
            add_preferences(&mut asked, &custom);
            let (fallback_img_bytes, fallback_hist_bytes, fallback_img_count) = asked.get(key)
                .and_then(Value::as_array)
                .map_or((0, 0, 0), |all| measure_with_current_tail(all, current_tail_len + between.len()));
            let fallback_req_bytes = serde_json::to_vec(&asked).map_or(0, |b| b.len());
            let reader = if streams { self.format.act_reader(&self.s, scale.0, scale.1, scale.2, scale.3) } else { None };
            let grew = self.telling(&req.request, reader, stop, plan_t0, first_action_ms.clone());
            let r = self.client.send(&asked, Some(stop), Some(&grew));
            kept = match asked.get_mut(key).map(Value::take) {
                Some(Value::Array(all)) => Some(all),
                _ => None,
            };
            if let Ok(ref rep) = r {
                if let Some(ref m) = rep.metrics {
                    agg_metrics.request_bytes += m.request_bytes;
                    agg_metrics.attempts += m.attempts.max(1);
                    if agg_metrics.ttft_ms.is_none() {
                        agg_metrics.ttft_ms = m.ttft_ms;
                    }
                    agg_metrics.image_bytes = fallback_img_bytes.max(m.image_bytes);
                    agg_metrics.history_image_bytes = fallback_hist_bytes;
                    agg_metrics.image_count = fallback_img_count.max(m.image_count);
                    agg_metrics.requested_effort = m.requested_effort.clone();
                    agg_metrics.effective_effort = m.effective_effort.clone();
                    agg_metrics.effort_downgraded = m.effort_downgraded;
                    agg_metrics.effort_reason = m.effort_reason.clone();
                } else {
                    agg_metrics.request_bytes += fallback_req_bytes;
                    agg_metrics.attempts += 1;
                    if agg_metrics.ttft_ms.is_none() {
                        agg_metrics.ttft_ms = opt_ms_from_secs(rep.first);
                    }
                    agg_metrics.image_bytes = fallback_img_bytes;
                    agg_metrics.history_image_bytes = fallback_hist_bytes;
                    agg_metrics.image_count = fallback_img_count;
                    if let Some(ref eff) = rep.effort {
                        agg_metrics.apply_effort(eff);
                    } else {
                        let provider = if key == "messages" { "claude" } else { "chatgpt" };
                        let res = resolve_effort(provider, self.client.model(), &requested_effort, false);
                        agg_metrics.apply_effort(&res);
                    }
                }
            }
            r
        };
        let mut r = match ask(&between) {
            Ok(r) => r,
            Err(e) => return self.stopped(e),
        };
        for _ in 0..budget.max_zooms {
            // a reply some of whose actions were told as it came is the one acted on: no closer look after them
            if !self.format.looks(&r, stop) || !self.format.calls(&r.content).iter().any(|c| c.name == "zoom")
                || self.lock().told.contains_key(&req.request) {
                break;
            }
            self.record(&mut self.lock(), &req.request, &r, false);
            between.extend(self.format.said(&r.content));
            between.extend(self.format.closer(&r.content, &req.observation, sent, self.s.width)?);
            r = match ask(&between) {
                Ok(r) => r,
                Err(e) => return self.stopped(e),
            };
        }
        self.record(&mut self.lock(), &req.request, &r, false);
        agg_metrics.first_action_ms = *first_action_ms.lock().unwrap_or_else(|e| e.into_inner());
        agg_metrics.total_ms = ms_from_secs(plan_t0.elapsed().as_secs_f64());
        self.lock().metrics.push(agg_metrics);
        if r.stop == "refusal" {
            return Ok(Decision { kind: "say".into(), text: refused_line(), ..Decision::default() });
        }
        if CUT_SHORT.contains(&r.stop.as_str()) {
            return Err(Failed::Runtime(format!("{}'s reply ran out of tokens", self.format.who())));
        }
        let d = self.format.decide(&r.content, scale.0, scale.1, scale.2, scale.3)?;
        let turn = Exchange { user, reply: r.content.clone(), seen: req.history.len(), heard: said, tokens: r.prompt_tokens(),
                              gen, between, collapsed: false };
        let mut st = self.lock();
        st.told.remove(&req.request);
        if st.early.remove(&req.request) {        // accepted as it came: some of its actions ran
            self.join(&mut st, turn);
        } else if !only_waits(req, &d) && !stop.is_set() {
            st.pending.insert(req.request.clone(), turn);
        }
        Ok(d)
    }

    /// Zero-image text fast path: bypasses screen capture, visual history, and desktop tool schemas.
    fn plan_text(self: &Arc<Self>, req: &TextPlanRequest, stop: &Stop, background: bool) -> Result<TextPlanReply, Failed> {
        let t0 = Instant::now();
        let (today, size, preferences) = {
            let st = self.lock();
            (st.today.clone(), st.size, st.preferences.clone())
        };
        let mut settings = self.s.clone();
        if req.effort.is_empty() || req.effort == "off" || req.effort == "none" {
            settings.think = "off".into();
        } else {
            settings.think = "on".into();
            settings.effort = req.effort.clone();
        }
        let c = Context { s: &settings, today: &today, size, model: self.client.model() };
        let key = self.format.conversation_key();
        let mut asked = match self.format.text_request(&c, req) {
            Some(a) => a,
            None => {
                let r = self.format.question(self.client.as_ref(), &c, &req.user_text(), "")
                    .map_err(Failed::Client)?;
                let mut metrics = r.metrics.clone().unwrap_or_else(|| RequestMetrics {
                    ttft_ms: opt_ms_from_secs(r.first),
                    total_ms: ms_from_secs(t0.elapsed().as_secs_f64()),
                    attempts: 1,
                    ..RequestMetrics::default()
                });
                metrics.image_bytes = 0;
                metrics.history_image_bytes = 0;
                metrics.image_count = 0;
                metrics.total_ms = ms_from_secs(t0.elapsed().as_secs_f64());
                let mut st = self.lock();
                self.record(&mut st, &req.request, &r, true);
                st.metrics.push(metrics.clone());
                return Ok(TextPlanReply {
                    text: reply_text(&Value::Array(r.content.clone())),
                    stop: r.stop,
                    model: r.model,
                    metrics,
                });
            }
        };
        if preferences.as_ref().is_some_and(|p| p.fast) {
            asked.insert("service_tier".into(), Value::String("priority".into()));
        }
        // The background worker already attached its own snapshot at dispatch.
        if !background {
            let mut custom=kalino_base::instructions::current();
            custom.push_str(&kalino_base::memory::personal::context(&req.prompt,kalino_base::memory::personal::local(self.client.url()),&format!("主助手 {}",req.request)));
            add_preferences(&mut asked, &custom);
        }
        if background && key == "items" { asked.insert("apart".into(), Value::Bool(true)); }
        let fallback_req_bytes = serde_json::to_vec(&asked).map_or(0, |b| b.len());
        let r = if background {
            self.client.send(&asked, Some(stop), None)
        } else {
            let grew = self.telling(&req.request, None, stop, t0, Arc::new(Mutex::new(None)));
            self.client.send(&asked, Some(stop), Some(&grew))
        }.map_err(Failed::Client)?;
        let mut metrics = r.metrics.clone().unwrap_or_else(|| {
            let mut m = RequestMetrics {
                request_bytes: fallback_req_bytes,
                image_bytes: 0,
                history_image_bytes: 0,
                image_count: 0,
                ttft_ms: opt_ms_from_secs(r.first),
                first_action_ms: None,
                total_ms: ms_from_secs(t0.elapsed().as_secs_f64()),
                attempts: 1,
                ..RequestMetrics::default()
            };
            if let Some(ref eff) = r.effort {
                m.apply_effort(eff);
            } else {
                let provider = if key == "messages" { "claude" } else { "chatgpt" };
                let req_eff = if req.effort.is_empty() { "off" } else { req.effort.as_str() };
                m.apply_effort(&resolve_effort(provider, self.client.model(), req_eff, false));
            }
            m
        });
        metrics.image_bytes = 0;
        metrics.history_image_bytes = 0;
        metrics.image_count = 0;
        metrics.total_ms = ms_from_secs(t0.elapsed().as_secs_f64());
        {
            let mut st = self.lock();
            self.record(&mut st, &req.request, &r, true);
            st.metrics.push(metrics.clone());
        }
        Ok(TextPlanReply {
            text: reply_text(&Value::Array(r.content.clone())),
            stop: r.stop,
            model: r.model,
            metrics,
        })
    }

    /// A reply the core acted on joins the conversation; once that is long enough, its older steps are summarized, in
    /// the background.
    fn join(self: &Arc<Self>, st: &mut State, turn: Exchange) {
        let first = turn.heard.first;
        st.broken = None;                         // what became of a reply that broke off is said in this step's request
        st.turns.push(turn);
        st.steps.add(first);
        let State { summary, turns, .. } = &mut *st;
        let cut = summary.due(turns);
        if cut > 0 {
            let sent = self.conversation(st, Some(cut));
            let shared = self.clone();
            st.summary.start(cut, move || shared.compact(sent));
        }
    }

    /// A request no reply came of: the session stops when it is the spending cap, or the account or the plan turned
    /// down (a line for the user says why); else the failure.
    fn stopped(&self, e: Error) -> Result<Decision, Failed> {
        match stop_line(&e) {
            Some(line) => {
                self.lock().capped = true;
                Ok(Decision { kind: "say".into(), text: line, ..Decision::default() })
            }
            None => Err(Failed::Client(e)),
        }
    }

    /// The summary of a request as it was sent (Compaction runs this in its thread).
    fn compact(self: &Arc<Self>, sent: Vec<Value>) -> Result<Vec<Value>, Failed> {
        let asked = {
            let st = self.lock();
            self.format.request(&self.context(&st), sent)
        };
        let (r, head) = self.client.compact(&asked).map_err(Failed::Client)?;
        self.record(&mut self.lock(), "compaction", &r, false);
        Ok(head)
    }
}

impl<F: Format> Planner for HostedPlanner<F> {
    fn set_preferences(&self, preferences: InferencePreferences) {
        self.shared.lock().preferences = Some(preferences);
    }

    fn disconnect(&self) {
        self.shared.client.disconnect();
    }

    fn plan(&self, req: &Plan) -> Result<Decision, Failed> {
        let stop = Stop::new();
        {
            let mut st = self.shared.lock();
            if st.cancelled.take(&req.request) {      // given up already: the paid request is not made
                return Err(Failed::Client(Error::Api(api::Error::Dropped(format!("{}: given up", req.request)))));
            }
            st.stops.insert(req.request.clone(), stop.clone());
        }
        let d = self.shared.plan(req, &stop);
        let mut st = self.shared.lock();
        st.stops.remove(&req.request);
        let told = st.told.remove(&req.request); // a reply that broke off is not kept, accepted or not
        if st.early.remove(&req.request) && d.is_err() {
            // but the core acted on it: the next request says what became of its actions read (the 12-24 review, P1-2)
            st.broken = Some(Broken { seen: req.history.len(), actions: told.unwrap_or_default() });
        }
        d
    }

    fn address(&self) -> String {
        self.shared.client.url().to_string()
    }

    fn connect(&self) {
        self.shared.client.connect();
    }

    /// The core acted on this reply: it joins the conversation, and replies asked for alongside it are void. A
    /// conversation long enough has its older steps summarized, in the background.
    fn accept(&self, request: &str) {
        let me = &self.shared;
        let mut st = me.lock();
        let Some(turn) = st.pending.remove(request) else {
            st.pending.clear();
            if st.told.contains_key(request) {    // accepted as it comes: it joins once it is in (plan)
                st.early.insert(request.to_string());
            }
            return;
        };
        st.pending.clear();
        me.join(&mut st, turn);
    }

    /// The core no longer wants this reply: it stays out of the conversation. One still coming is told so, and one not
    /// yet asked for is not asked for.
    fn cancel(&self, request: &str) {
        let stop = {
            let mut st = self.shared.lock();
            st.pending.remove(request);
            st.early.remove(request);
            let stop = st.stops.get(request).cloned();
            if stop.is_none() {
                st.cancelled.add(request);
            }
            stop
        };
        if let Some(s) = stop {
            s.set();
        }
    }

    fn check_yes(&self, c: &CheckYes) -> Result<bool, Failed> {
        let me = &self.shared;
        let r = me.question(&yes_question(c), "").map_err(Failed::Client)?;
        me.record(&mut me.lock(), &c.request, &r, true);
        Ok(yes_answer(&reply_text(&Value::Array(r.content.clone())), &r.stop))
    }

    fn check_done(&self, c: &CheckDone) -> Result<(bool, String), Failed> {
        let me = &self.shared;
        let url = picture(&c.observation, me.s.width).map_err(Failed::Picture)?;
        let r = me.question(&done_question(c, false), &url).map_err(Failed::Client)?;
        me.record(&mut me.lock(), &c.request, &r, true);
        Ok(check_answer(&reply_text(&Value::Array(r.content))))
    }

    /// The ledger's file is read with the lock let go: another process may hold the ledger while it counts a call.
    fn spend(&self) -> Json {
        let me = &self.shared;
        let Some(ledger) = me.client.ledger() else { return Json::new() };
        let (calls, capped) = {
            let st = me.lock();
            (st.calls.clone(), st.capped)
        };
        spend_of(me.client.model(), &calls, ledger, capped)
    }

    fn calls(&self) -> Vec<Call> {
        self.shared.lock().calls.clone()
    }

    fn capped(&self) -> bool {
        self.shared.lock().capped
    }

    fn set_writing(&self, writing: Option<Writing>) {
        *self.shared.writing.lock().unwrap_or_else(|e| e.into_inner()) = writing;
    }

    fn set_begins(&self, begins: Option<Begins>) {
        *self.shared.begins.lock().unwrap_or_else(|e| e.into_inner()) = begins;
    }

    fn in_pieces(&self) -> bool {
        self.shared.client.pieces()
    }

    fn set_acts(&self, acts: Option<Acts>) {
        *self.shared.acts.lock().unwrap_or_else(|e| e.into_inner()) = acts;
    }

    fn plan_text(&self, req: &TextPlanRequest) -> Result<TextPlanReply, Failed> {
        self.text_turn(req, false)
    }

    fn plan_background(&self, req: &TextPlanRequest) -> Result<TextPlanReply, Failed> {
        self.text_turn(req, true)
    }

    fn last_metrics(&self) -> Option<RequestMetrics> {
        self.shared.lock().metrics.last().cloned()
    }

    fn metrics_history(&self) -> Vec<RequestMetrics> {
        self.shared.lock().metrics.clone()
    }
}

impl<F: Format> HostedPlanner<F> {
    fn text_turn(&self, req: &TextPlanRequest, background: bool) -> Result<TextPlanReply, Failed> {
        let stop = Stop::new();
        {
            let mut st = self.shared.lock();
            if !req.request.is_empty() && st.cancelled.take(&req.request) {
                return Err(Failed::Client(Error::Api(api::Error::Dropped(format!("{}: given up", req.request)))));
            }
            if !req.request.is_empty() {
                st.stops.insert(req.request.clone(), stop.clone());
            }
        }
        let res = self.shared.plan_text(req, &stop, background);
        if !req.request.is_empty() {
            self.shared.lock().stops.remove(&req.request);
        }
        res
    }
}

#[cfg(test)]
#[path = "../../../tests/rust/planner/hosted.rs"]
pub(crate) mod tests;
