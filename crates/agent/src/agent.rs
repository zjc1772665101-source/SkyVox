//! The agent's HTTP API, the same as the Mac agent's (client/mac/Sources/KalinoCore/Agent.swift), so the core's client
//! (crates/desktop/src/agent.rs) drives either:
//!
//! ```text
//!     POST /run      {"action": {...}, "settle": true}  -> {"ok": true, "waited": s, "changed": bool, "grabs": n}
//!                    ("show": {...} puts the overlay up as the action starts, as POST /show does; "scrolled": n
//!                    in the answer where a scroll went n notches, less far than asked: action::MOST_NOTCHES)
//!                    {"watch": 2.0}                     a wait that ends as soon as the screen changes and rests
//!                    {"action": {...}, "look": true}     answers once the action has taken effect, with "look": the
//!                                                       screen as /observe gives it
//!     GET  /settled                                     -> {"moved": bool, ...} once the screen has come to rest
//!                                                          after the last look
//!     GET  /observe[?format=jpeg][&width=N][&elements=1] -> {"image", "format", "screen": [w, h], "scale",
//!                                                          "focused", "frontmost", "windows", "clock", "tz"}
//!     GET  /observe?tiles=1&base=F[&check=1]            the picture as the squares that changed since picture F
//!                                                       (all of them when the agent no longer has F): the JSON, a
//!                                                       newline, then the squares as one PNG
//!     GET  /watch[?width=N][&check=1]                   the pictures pushed as they change (push.rs)
//!     GET  /mic[?played=1]                              the microphone, 16 kHz 16-bit little-endian samples; with
//!                                                       played, where /health has "played", stereo: left the
//!                                                       microphone, right what the computer plays (duplex.rs)
//!     GET  /inbox?after=N                               -> {"seq", "events"}: what the user did in the menu
//!     POST /signin   {"url", "port", "path"}            the page opened in the browser, its answer caught on
//!                                                       127.0.0.1:port and handed on through the inbox
//!     GET  /near?x=X&y=Y&reach=R[&budget=MS]           -> {"near": [{"role", "label", "frame"}], "ms"[, "partial"]}
//!                                                       what bears a name within R of (X, Y), read for no longer
//!                                                       than MS (controls::BUDGET, controls::PARTIAL); a reach whose
//!                                                       square covers the screen reads the focused window whole
//!                                                       (controls::covers), from (-1, -1) too (controls::NO_POINT)
//!     GET  /focus, /user?after=N, /esc?after=N, /health, /listen, /state; POST /listen, /show
//! ```

use crate::action::{Action, SCROLLED};
use crate::controls::{budget_of, BUDGET};
use crate::desktop::Desktop;
use crate::duplex;
use crate::frame::{changed_tiles, rgb_sum, strip, tile_grid, written, Frame, Region};
use crate::hand::{obj, Ear, Hand, MenuState};
use crate::http::{Request, Response, Writer};
use crate::inbox::Inbox;
use crate::lang;
use crate::loudness::Loudness;
use crate::picture::{format_of, Format};
use crate::push::Viewer;
use crate::rest::{self, Eyes, Rest};
use crate::sign_in::SignInCatch;
use crate::wire::{self, bad, base64, millis, monotonic, Error, Json};
use serde_json::{json, Value};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

pub const VERSION: &str = "0.1";
/// The routes every desktop serves, listed in /health: the core asks only the routes listed there (one it needs and
/// finds missing, it does without).
pub const ROUTES: [&str; 16] = ["POST /run", "GET /observe", "GET /watch", "GET /settled", "GET /focus", "GET /user", "POST /background-window",
                                "GET /esc", "GET /health", "GET /mic", "GET /state", "GET /listen", "POST /listen",
                                "GET /inbox", "POST /signin", "POST /show"];
/// Those a desktop that reads its controls (Desktop::reads_controls) serves besides.
pub const CONTROL_ROUTES: [&str; 2] = ["GET /element", "GET /near"];
/// Optional route listed when a desktop implements lossless close-up crops (Desktop::supports_closeup).
pub const CLOSEUP_ROUTES: [&str; 1] = ["GET /closeup"];
pub const SQUARES: &str = "application/x-kalino-squares";
pub const PICTURES: &str = "application/x-kalino-pictures";

/// The screen still coming to rest after a look: once it has, the answer.
struct Resting {
    answer: Mutex<Option<Json>>,
    cond: Condvar,
}

impl Resting {
    fn finish(&self, a: Json) {
        *self.answer.lock().unwrap() = Some(a);
        self.cond.notify_all();
    }

    fn wait(&self, timeout: f64) -> Option<Json> {
        let g = self.answer.lock().unwrap();
        let (g, _) = self.cond.wait_timeout_while(g, Duration::from_secs_f64(timeout), |a| a.is_none()).unwrap();
        g.clone()
    }
}

/// What one action or reading at a time holds: the picture last sent in squares, and the next picture's number.
pub struct Work {
    sent: Option<(i64, Arc<Frame>)>,
    next_picture: i64,
}

#[derive(Default)]
struct State {
    resting: Option<Arc<Resting>>,
    seen: Option<(Arc<Frame>, usize)>,     // the screen as the last reading showed it, and the redraws it shows
    viewer: Option<Arc<Viewer>>,
}

/// How the host wants a picture: JPEG or PNG, shrunk to a width, or as the squares that changed since picture
/// `base`, with a sum to check them by, or pushed on the /watch stream.
#[derive(Default, Clone, Copy)]
pub struct PictureAsk {
    pub jpeg: bool,
    pub width: usize,
    pub tiles: bool,
    pub base: i64,
    pub check: bool,
    pub push: bool,
}

impl PictureAsk {
    pub fn from_query(r: &Request) -> PictureAsk {
        let n = |k: &str| r.q(k).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        let f = |k: &str| r.q(k).map_or(false, wire::text_flag);
        PictureAsk { jpeg: r.q("format") == Some("jpeg"), width: n("width").max(0) as usize, tiles: f("tiles"),
                     base: n("base"), check: f("check"), push: f("push") }
    }

    pub fn from_body(b: &Json) -> PictureAsk {
        let n = |k: &str| wire::number(b.get(k)).unwrap_or(0.0) as i64;
        PictureAsk { jpeg: b.get("format").and_then(Value::as_str) == Some("jpeg"), width: n("width").max(0) as usize,
                     tiles: wire::flag(b.get("tiles")), base: n("base"), check: wire::flag(b.get("check")),
                     push: wire::flag(b.get("push")) }
    }
}

type Answer = (Json, Option<Vec<u8>>);

pub struct Agent {
    desktop: Arc<dyn Desktop>,
    pub hand: Hand,
    pub ear: Ear,
    /// How loud the microphone is, for Kalino's mark to move with.
    pub loudness: Loudness,
    /// What the user does in the menu, for the core (GET /inbox).
    pub inbox: Arc<Inbox>,
    catcher: SignInCatch,
    /// Called when what the tray icon shows may have changed (menu_state()), on the changer's thread.
    pub on_change: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
    shown: Mutex<(String, String, i64)>,  // the core's last status line (/show), its state id, the open /mic streams
    eyes: Arc<Eyes>,                      // how the waits after an action see the screen
    work: Mutex<Work>,                    // one action or reading at a time, in the order they come
    state: Mutex<State>,
}

fn not_found() -> Response {
    Response::Json(json!({"ok": false, "error": "not found"}), 404)
}

fn not_implemented(why: &str) -> Response {
    Response::Json(json!({"ok": false, "error": why}), 501)
}

fn last_scroll_step(action: Option<&Action>) -> Option<Action> {
    action?.steps().into_iter().filter(|s| s.kind == "scroll").last()
}

impl Agent {
    pub fn new(desktop: Arc<dyn Desktop>) -> Arc<Agent> {
        let start = (wire::epoch() * 1e6) as i64 ^ (std::process::id() as i64) << 20;
        let (screen, redraws) = (desktop.clone(), desktop.redraws());
        let a = Arc::new(Agent {
            desktop,
            eyes: Arc::new(Eyes::new(Arc::new(move || screen.grab()), redraws)),
            hand: Hand::new(),
            ear: Ear::new(true, Box::new(monotonic)),
            loudness: Loudness::default(),
            inbox: Arc::new(Inbox::new()),
            catcher: SignInCatch::new(),
            on_change: Mutex::new(None),
            shown: Mutex::new((String::new(), String::new(), 0)),
            work: Mutex::new(Work { sent: None, next_picture: start.rem_euclid(1 << 30) + 1 }),
            state: Mutex::new(State::default()),
        });
        let weak = Arc::downgrade(&a);
        *a.ear.changed.lock().unwrap() = Some(Box::new(move || {
            if let Some(a) = weak.upgrade() {
                a.changed();
            }
        }));
        a
    }

    fn changed(&self) {
        let f = self.on_change.lock().unwrap().clone();
        if let Some(f) = f {
            f();
        }
    }

    /// What the tray icon shows (GET /state answers it too).
    pub fn menu_state(&self) -> MenuState {
        let (line, state, streams) = self.shown.lock().unwrap().clone();
        MenuState::new(self.ear.listening(), self.ear.always(), streams > 0, &line, &state)
    }

    /// The core's status line from an overlay message, when it carries one (a subtitle or a conversation line does
    /// not).
    fn remember(&self, what: &Json) {
        if !(what.contains_key("status") || what.contains_key("label") || what.is_empty()) {
            return;
        }
        let line: Vec<&str> = ["status", "label"].iter().filter_map(|k| what.get(*k).and_then(Value::as_str))
            .filter(|s| !s.is_empty()).collect();
        let state = what.get("state").and_then(Value::as_str).unwrap_or("").to_string();
        {
            let mut shown = self.shown.lock().unwrap();
            (shown.0, shown.1) = (line.join(&lang::tr(": ", &[])), state);
        }
        self.changed();
    }

    fn streaming(&self, d: i64) {
        self.shown.lock().unwrap().2 += d;
        self.changed();
    }

    pub fn handle(self: &Arc<Self>, req: Request) -> Response {
        match self.route(req) {
            Ok(r) => r,
            Err(Error::Bad(why)) => Response::Json(json!({"ok": false, "error": why}), 400),
            Err(Error::Unable(why)) => Response::ok(json!({"ok": false, "error": why})),
        }
    }

    /// The routes served here, as "METHOD /path".
    fn routes(&self) -> Vec<&'static str> {
        let controls: &[&str] = if self.desktop.reads_controls() { &CONTROL_ROUTES } else { &[] };
        let closeup: &[&str] = if self.desktop.supports_closeup() { &CLOSEUP_ROUTES } else { &[] };
        ROUTES.iter().chain(controls).chain(closeup).copied().collect()
    }

    fn route(self: &Arc<Self>, req: Request) -> Result<Response, Error> {
        let after = |r: &Request| r.q("after").and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
        Ok(match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/run") => answer(self.run(wire::decode(&req.body)?)?),
            ("GET", "/observe") => {
                let mut work = self.work.lock().unwrap();
                let elements = req.q("elements").map_or(false, wire::text_flag);
                let generation = self.desktop.generation();
                let result = self.reading(&mut work, None, PictureAsk::from_query(&req), elements)?;
                self.desktop.observed(generation);
                answer(result)
            }
            ("GET", "/near" | "/element") if !self.desktop.reads_controls() => not_found(),
            ("GET", "/near") => {
                let number = |k, least| req.q(k).and_then(|s| s.parse::<i32>().ok()).filter(|n| *n >= least)
                    .ok_or_else(|| Error::Bad("expected whole numbers x and y, and a nonnegative reach".into()));
                let (x, y, reach) = (number("x", i32::MIN)?, number("y", i32::MIN)?, number("reach", 0)?);
                match self.desktop.near(x, y, reach, budget_of(req.q(BUDGET))) {
                    Some(v) => Response::ok(v),
                    None => not_found(),
                }
            }
            ("GET", "/element") => {
                let coord = |k| req.q(k).and_then(|s| s.parse::<i32>().ok())
                    .ok_or_else(|| Error::Bad("expected x and y".into()));
                match self.desktop.element_at(coord("x")?, coord("y")?) {
                    Some(v) => Response::ok(v),
                    None => not_found(),
                }
            }
            ("GET", "/closeup") => {
                if !self.desktop.supports_closeup() {
                    return Ok(not_implemented("closeup is not supported on this desktop"));
                }
                let coord = |k: &str| {
                    req.q(k)
                        .and_then(|s| s.parse::<f64>().ok())
                        .filter(|n| n.is_finite())
                        .ok_or_else(|| Error::Bad(format!("expected finite number {k}")))
                };
                let (x, y, w, h) = (coord("x")?, coord("y")?, coord("w")?, coord("h")?);
                if w <= 0.0 || h <= 0.0 {
                    return bad("expected positive w and h");
                }
                let _work = self.work.lock().unwrap();
                let transient = self.desktop.no_shots();
                match self.desktop.closeup(x, y, w, h)? {
                    Some(crop) => {
                        let fmt = if req.q("format") == Some("jpeg") { Format::Jpeg } else { Format::Png };
                        let image = self.desktop.encode(&crop.frame, fmt)?;
                        let mut out = obj(json!({
                            "ok": true,
                            "image": base64(&image),
                            "format": format_of(&image),
                        }));
                        if let Value::Object(meta) = crop.metadata_json() {
                            out.extend(meta);
                        }
                        if transient || self.desktop.no_shots() { out.insert("no_shots".into(),json!(true)); }
                        Response::ok(Value::Object(out))
                    }
                    None => not_implemented("closeup is not supported on this desktop"),
                }
            }
            ("GET", "/watch") => self.watch(&req)?,
            ("POST", "/background-window") => {
                let input = wire::decode(&req.body)?;
                let name = input.get("name").and_then(Value::as_str).unwrap_or("").trim();
                if name.is_empty() || name.len() > 256 { return bad("missing or invalid window name"); }
                Response::ok(json!({"target": self.desktop.background_window(name)}))
            }
            ("GET", "/settled") => Response::ok(Value::Object(self.rested())),
            ("GET", "/focus") => {
                let (window, app) = {
                    let _work = self.work.lock().unwrap();
                    self.desktop.focus()
                };
                Response::ok(json!({"window": window, "app": app}))
            }
            ("GET", "/user") => Response::ok(Value::Object(self.hand.wait(after(&req), 20.0))),
            ("GET", "/esc") => Response::ok(Value::Object(self.hand.wait_escapes(after(&req), 20.0))),
            ("GET", "/health") => {
                let mut h = obj(json!({"ok": true, "version": VERSION, "redraws": self.desktop.redraws().is_some(),
                                        "mic": self.desktop.has_microphone(), "played": self.desktop.has_playing(),
                                        "routes": self.routes()}));
                h.extend(self.desktop.health());
                Response::ok(Value::Object(h))
            }
            ("GET", "/mic") => {
                if !self.desktop.has_microphone() {
                    return Ok(Response::Json(json!({"ok": false, "error": "no microphone"}), 404));
                }
                let me = self.clone();
                let both = req.q("played").map_or(false, wire::text_flag) && self.desktop.has_playing();
                let kind = if both { "audio/L16; rate=16000; channels=2" } else { "audio/L16; rate=16000; channels=1" };
                Response::Stream(kind, Box::new(move |write: Writer| {
                    me.streaming(1);
                    let mut take = |piece: &[u8]| {
                        me.loudness.put(piece, if both { 2 } else { 1 });
                        write(&me.ear.pass(piece))
                    };
                    let _ = if both { duplex::stream(&me.desktop, &mut take) } else { me.desktop.microphone(&mut take) };
                    me.loudness.end();
                    me.streaming(-1);
                }))
            }
            ("GET", "/state") => Response::ok(Value::Object(self.menu_state().dict())),
            ("GET", "/listen") => Response::ok(Value::Object(self.ear.state())),
            ("POST", "/listen") => {
                let body = wire::decode(&req.body)?;
                let on = wire::flag(body.get("on"));
                match wire::number(body.get("unless_within")) {
                    Some(within) if !on => self.ear.stop_unless_asked_within(within),
                    _ => self.ear.set_listening(on),
                }
                Response::ok(Value::Object(self.ear.state()))
            }
            ("GET", "/inbox") => {
                let after = req.q("after").and_then(|v| v.parse::<i64>().ok()).unwrap_or(-1);
                Response::ok(Value::Object(self.inbox.wait(after, 20.0)))
            }
            ("POST", "/signin") => {
                let body = wire::decode(&req.body)?;
                let text = |k: &str| body.get(k).and_then(Value::as_str).unwrap_or("").to_string();
                let (url, path) = (text("url"), text("path"));
                let port = wire::number(body.get("port")).unwrap_or(0.0);
                if !url.starts_with("https://") || !(1024.0..=65535.0).contains(&port) || !path.starts_with('/') {
                    return bad("a sign-in needs an https url, a port from 1024 up and a path");
                }
                self.catcher.listen(port as u16, &path, self.inbox.clone())?;
                if !self.desktop.open(&url) {
                    return wire::unable("cannot open the sign-in page");
                }
                Response::ok(json!({"ok": true}))
            }
            ("POST", "/show") => {
                let what = wire::decode(&req.body)?;
                if let Some(voice) = what.get("voice") {
                    if wire::flag(Some(voice)) { self.desktop.speech_started(); }
                    self.loudness.heed(wire::flag(Some(voice)));
                } else {
                    self.remember(&what);
                    self.desktop.show(&what);
                }
                Response::ok(json!({"ok": true}))
            }
            _ => not_found(),
        })
    }

    fn watch(self: &Arc<Self>, req: &Request) -> Result<Response, Error> {
        let width = req.q("width").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        let v = Arc::new(Viewer::new(width, req.q("check").map_or(false, wire::text_flag)));
        {
            let mut work = self.work.lock().unwrap();
            self.push(&mut work, &v, true)?;       // the whole picture first, so the host starts from it
        }
        {
            let mut s = self.state.lock().unwrap();
            if let Some(old) = s.viewer.replace(v.clone()) {
                old.close();
            }
        }
        let (me, pv) = (self.clone(), v.clone());
        std::thread::spawn(move || me.pushing(pv));
        let me = self.clone();
        Ok(Response::Stream(PICTURES, Box::new(move |write: Writer| {
            while v.open() {
                if let Some(m) = v.take(5.0) {
                    let ok = write(&m);
                    v.done();
                    if !ok {
                        break;
                    }
                } else if !write(&[0, 0, 0, 0]) {     // a heartbeat: finds a host that has gone away
                    break;
                }
            }
            v.close();
            let mut s = me.state.lock().unwrap();
            if s.viewer.as_ref().map_or(false, |x| Arc::ptr_eq(x, &v)) {
                s.viewer = None;
            }
        })))
    }

    fn redraw_count(&self) -> usize {
        self.desktop.redraws().map_or(0, |r| r.now().0)
    }

    /// The box of the screen busy on its own (a video playing), just before an action.
    fn busy(&self) -> Result<Option<Region>, Error> {
        self.eyes.set_quiet(self.desktop.quiet());
        self.eyes.busy()
    }

    /// The screen for the host: the picture, the screen's size, the windows, the focus and the clock. Called
    /// holding `work`.
    fn reading(&self, work: &mut Work, shot: Option<(Arc<Frame>, usize)>, ask: PictureAsk, elements: bool)
        -> Result<Answer, Error> {
        let t0 = monotonic();
        let transient = self.desktop.no_shots();
        let (frame, shows) = match shot {
            Some(s) => s,
            None => {
                let count = self.redraw_count();
                (Arc::new(self.desktop.grab()?), count)
            }
        };
        self.state.lock().unwrap().seen = Some((frame.clone(), shows));
        let picture = Arc::new(self.desktop.composed(&frame, ask.width)?);
        let viewer = if ask.tiles && ask.push { self.watching(ask.width) } else { None };
        let (mut out, strip) = if let Some(v) = viewer {
            let base = work.sent.as_ref().map_or(0, |s| s.0);
            let (head, bytes) = self.squares(work, &picture, base, v.check)?;
            v.send(&head, &bytes);
            (obj(json!({"pushed": true, "frame": head["frame"]})), None)
        } else if ask.tiles {
            let (head, bytes) = self.squares(work, &picture, ask.base, ask.check)?;
            (head, Some(bytes))
        } else {
            (self.whole(&picture, ask.jpeg)?, None)
        };
        let t1 = monotonic();
        let (w, h, scale) = self.desktop.screen();
        let (focused, frontmost) = self.desktop.focus();
        let more = json!({"screen": [w, h], "scale": scale, "focused": focused, "frontmost": frontmost,
                          "windows": self.desktop.windows(), "picture_ms": millis(t1 - t0),
                          "clock": wire::wall_clock(), "tz": wire::time_zone()});
        for (k, v) in obj(more) {
            out.entry(k).or_insert(v);
        }
        if elements {
            out.insert("elements".into(), Value::Array(self.desktop.elements()));
        }
        if transient || self.desktop.no_shots() {
            out.insert("no_shots".into(), Value::Bool(true));
        }
        out.insert("ms".into(), json!(millis(monotonic() - t0)));
        Ok((out, strip))
    }

    /// The whole picture as JPEG or PNG, base64 in the JSON.
    fn whole(&self, picture: &Frame, jpeg: bool) -> Result<Json, Error> {
        let image = self.desktop.encode(picture, if jpeg { Format::Jpeg } else { Format::Png })?;
        Ok(obj(json!({"image": base64(&image), "format": format_of(&image)})))
    }

    /// The squares of the picture that changed since picture `base` (all of them when that is not the one last
    /// sent, or is of another size), written in bands on several cores at once, with each band's length in
    /// "parts". None changed: the picture is the one sent, under its number. Called holding `work`.
    fn squares(&self, work: &mut Work, picture: &Arc<Frame>, base: i64, check: bool) -> Result<(Json, Vec<u8>), Error> {
        let size = json!([picture.width, picture.height]);
        let mut tiles = None;
        if let Some((id, sent)) = &work.sent {
            if *id == base && sent.width == picture.width && sent.height == picture.height {
                let t = changed_tiles(sent, picture, picture.whole());
                if t.is_empty() {
                    let mut head = obj(json!({"frame": base, "base": base, "format": "png", "tiles": [], "size": size}));
                    if check {
                        head.insert("sum".into(), json!(rgb_sum(picture)));
                    }
                    return Ok((head, Vec::new()));
                }
                tiles = Some(t);
            }
        }
        let (columns, rows) = tile_grid(picture.width, picture.height);
        let these = tiles.clone().unwrap_or_else(|| (0..columns * rows).collect());
        let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
        let desktop = &self.desktop;
        let (bytes, parts) = written(&strip(picture, &these), cores, &|b: &Frame| desktop.encode(b, Format::Png))?;
        let id = work.next_picture;
        work.next_picture += 1;
        work.sent = Some((id, picture.clone()));
        let mut head = obj(json!({"frame": id, "base": if tiles.is_none() { 0 } else { base }, "format": format_of(&bytes),
                                  "parts": parts, "size": size}));
        head.insert("tiles".into(), tiles.map_or(json!("all"), |t| json!(t)));
        if check {
            head.insert("sum".into(), json!(rgb_sum(picture)));
        }
        Ok((head, bytes))
    }

    /// The host watching, when it takes pictures of this width.
    fn watching(&self, width: usize) -> Option<Arc<Viewer>> {
        let s = self.state.lock().unwrap();
        s.viewer.as_ref().filter(|v| v.open() && v.width == width).cloned()
    }

    /// The screen now, pushed to a watching host as the squares that changed (every square with `all`); nothing
    /// when none did. Called holding `work`.
    fn push(&self, work: &mut Work, v: &Viewer, all: bool) -> Result<(), Error> {
        let picture = Arc::new(self.desktop.composed(&self.desktop.grab()?, v.width)?);
        let base = if all { 0 } else { work.sent.as_ref().map_or(0, |s| s.0) };
        let (head, bytes) = self.squares(work, &picture, base, v.check)?;
        if all || head["tiles"].as_array().map_or(false, |t| !t.is_empty()) {
            v.send(&head, &bytes);
        }
        Ok(())
    }

    /// While a host watches: each time the screen is redrawn and then holds still for rest::LOOK_REST (or has gone
    /// on being redrawn for rest::PUSH_EVERY), the squares that changed go to it, once the last picture is through.
    /// Without redraws the screen is looked at every rest::PUSH_EVERY.
    fn pushing(self: Arc<Self>, v: Arc<Viewer>) {
        let mut count = self.redraw_count();
        while v.open() {
            if let Some(redraws) = self.desktop.redraws() {
                if redraws.now().0 == count {
                    redraws.wait(count, 1.0);
                    continue;
                }
                let first = monotonic();
                while v.open() {
                    let (c, at) = redraws.now();
                    let t = monotonic();
                    if t - at >= rest::LOOK_REST || t - first >= rest::PUSH_EVERY {
                        count = c;
                        break;
                    }
                    redraws.wait(c, (at + rest::LOOK_REST).min(first + rest::PUSH_EVERY) - t);
                }
            } else {
                std::thread::sleep(Duration::from_secs_f64(rest::PUSH_EVERY));
            }
            v.drained(5.0);
            if !v.open() || !self.watching(v.width).map_or(false, |w| Arc::ptr_eq(&w, &v)) {
                return;
            }
            let mut work = self.work.lock().unwrap();
            let _ = self.push(&mut work, &v, false);
        }
    }

    /// Run an action's steps in order: a wait inside a seq is a pause.
    /// Run an action's steps in order, the user's hand or keys stopping them (check_input), and an action whose keys
    /// are for a window (Action.window) only with that window in front: else nothing more of it runs (window_changed;
    /// a window that came up between the host's look and the keys, the review of 12-25).
    fn perform(&self, a: &Action, generation: u64) -> Result<(), Error> {
        for step in a.steps() {
            self.desktop.check_input(generation)?;
            if !a.window.is_empty() {
                let (front, _) = self.desktop.focus();
                if front != a.window {
                    return Err(Error::Unable(format!("window_changed: the keys are for {}, and {front} is in front",
                                                     a.window)));
                }
            }
            if step.kind == "wait" {
                let seconds = step.number("seconds").filter(|n| n.is_finite()).unwrap_or(0.0);
                let end = std::time::Instant::now() + Duration::from_secs_f64(seconds.clamp(0.0, 60.0));
                while let Some(left) = end.checked_duration_since(std::time::Instant::now()) {
                    std::thread::sleep(left.min(Duration::from_millis(20)));
                    self.desktop.check_input(generation)?;
                }
            } else {
                self.desktop.perform(&step)?;
            }
        }
        Ok(())
    }

    fn run(self: &Arc<Self>, req: Json) -> Result<Answer, Error> {
        if req.contains_key("code") {
            return bad("send a structured action");
        }
        let generation = self.desktop.generation();
        let watch = wire::number(req.get("watch")).unwrap_or(0.0);
        if !watch.is_finite() || watch < 0.0 || watch > 3600.0 {
            return bad("invalid watch duration");
        }
        let action = match req.get("action") {
            Some(v) if !v.is_null() => Some(Action::from_json(v)?),
            _ => None,
        };
        if action.as_ref().map_or(false, |a| a.kind == "wait") {
            return bad(r#"a wait is {"watch": seconds}"#);
        }
        if let Some(Value::Object(show)) = req.get("show") {   // the overlay goes up as the action starts, in one call
            self.desktop.show(show);
        }
        let mut work = self.work.lock().unwrap();
        self.rested();                                        // a screen still coming to rest after a look ends first
        if wire::flag(req.get("look")) && watch == 0.0 {
            return self.act_and_look(&mut work, action.as_ref(), PictureAsk::from_body(&req), generation);
        }
        let settle = wire::flag(req.get("settle"));
        let last = self.state.lock().unwrap().seen.clone();
        let busy = if settle || watch > 0.0 { self.busy()? } else { None };
        let before = match last {
            Some(seen) if watch > 0.0 => Some(seen),          // a wait runs from the picture the model decided on
            _ if settle || watch > 0.0 => {
                let count = self.redraw_count();
                Some((Arc::new(self.desktop.grab()?), count))
            }
            _ => None,
        };
        if let Some(a) = &action {
            self.perform(a, generation)?;
        }
        let mut out = obj(json!({"ok": true, "waited": 0.0, "changed": false}));
        if let Some(went) = action.as_ref().and_then(Action::cut_short) {
            out.insert(SCROLLED.into(), json!(went));
        }
        if let Some(scroll_step) = last_scroll_step(action.as_ref()) {
            if let Some(info) = self.desktop.scroll_info(&scroll_step) {
                out.insert("scroll".into(), info.to_json());
            }
        }
        if let Some((frame, count)) = before {
            let mut r = Rest::new(frame, count, busy, self.eyes.clone());
            let waited = if watch > 0.0 {
                r.until(rest::REST, watch, watch + rest::LONGEST)?
            } else {
                r.until(rest::REST, rest::NO_CHANGE, rest::LONGEST)?
            };
            out.insert("waited".into(), json!(waited));
            out.insert("changed".into(), json!(r.changed));
            out.insert("grabs".into(), json!(r.grabs));
        }
        Ok((out, None))
    }

    /// Run an action and look at the screen as soon as it has taken effect: once it has changed and held still for
    /// rest::LOOK_REST, or not changed for rest::LOOK_NO_CHANGE. A thread goes on watching until the screen comes
    /// to rest, and /settled says whether it moved on from the look. Called holding `work`.
    fn act_and_look(self: &Arc<Self>, work: &mut Work, action: Option<&Action>, ask: PictureAsk, generation: u64) -> Result<Answer, Error> {
        let transient = self.desktop.no_shots();
        let t0 = monotonic();
        let busy = self.busy()?;
        let count = self.redraw_count();
        let before = Arc::new(self.desktop.grab()?);
        let t1 = monotonic();
        if let Some(a) = action {
            self.perform(a, generation)?;
        }
        let t2 = monotonic();
        let mut r = Rest::new(before, count, busy, self.eyes.clone());
        let waited = r.until(rest::LOOK_REST, rest::LOOK_NO_CHANGE, rest::LONGEST)?;
        let look = r.latest.clone();                          // small changes too: a ticked box, a digit typed
        let (grabs, was_changed) = (r.grabs, r.changed);
        let (mut reading, strip) = self.reading(work, Some((look.clone(), r.seen)), ask, false)?;
        if transient { reading.insert("no_shots".into(),json!(true)); }
        let resting = Arc::new(Resting { answer: Mutex::new(None), cond: Condvar::new() });
        self.state.lock().unwrap().resting = Some(resting.clone());
        std::thread::spawn(move || {
            let answer = match r.until(rest::REST, rest::AFTER_LOOK_NO_CHANGE, rest::LONGEST) {
                Ok(more) => json!({"moved": r.moved_from(&look), "waited": more,
                                   "changed": r.changed, "grabs": r.grabs}),
                Err(_) => json!({"moved": true, "waited": 0.0, "changed": true}),
            };
            resting.finish(obj(answer));
        });
        let mut out = obj(json!({"ok": true, "waited": waited, "changed": was_changed, "grabs": grabs, "look": reading,
                                 "phases": {"before": millis(t1 - t0), "act": millis(t2 - t1)}}));
        if let Some(went) = action.and_then(Action::cut_short) {
            out.insert(SCROLLED.into(), json!(went));
        }
        if let Some(scroll_step) = last_scroll_step(action) {
            if let Some(info) = self.desktop.scroll_info(&scroll_step) {
                out.insert("scroll".into(), info.to_json());
            }
        }
        Ok((out, strip))
    }

    /// The answer for the last look, once its screen has come to rest (at once when there is none).
    fn rested(&self) -> Json {
        let r = self.state.lock().unwrap().resting.clone();
        r.and_then(|r| r.wait(10.0)).unwrap_or_else(|| obj(json!({"moved": false, "waited": 0.0, "changed": false})))
    }
}

/// An answer carrying squares goes as its JSON, a newline and the squares' bytes as they are, with no base64; any
/// other as JSON.
fn answer((d, strip): Answer) -> Response {
    match strip {
        Some(bytes) => {
            let mut body = wire::encode(&Value::Object(d));
            body.push(b'\n');
            body.extend(bytes);
            Response::Bytes(SQUARES, body)
        }
        None => Response::ok(Value::Object(d)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::ScrollInfo;
    use crate::fake::FakeDesktop;
    use crate::geometry::CloseupCrop;
    use std::collections::HashMap;

    fn req(method: &str, path: &str, query: &[(&str, &str)], body: &[u8]) -> Request {
        let mut q = HashMap::new();
        for (k, v) in query {
            q.insert((*k).to_string(), (*v).to_string());
        }
        Request {
            method: method.to_string(),
            path: path.to_string(),
            query: q,
            headers: HashMap::new(),
            body: body.to_vec(),
        }
    }

    fn into_json(res: Response) -> (u16, Value) {
        match res {
            Response::Json(v, code) => (code, v),
            _ => panic!("expected JSON response"),
        }
    }

    struct ExtendedDesktop {
        inner: FakeDesktop,
        scroll: ScrollInfo,
    }

    impl Desktop for ExtendedDesktop {
        fn no_shots(&self) -> bool { true }
        fn redraws(&self) -> Option<Arc<crate::rest::Redraws>> { self.inner.redraws() }
        fn grab(&self) -> Result<Frame, Error> { self.inner.grab() }
        fn perform(&self, action: &Action) -> Result<(), Error> { self.inner.perform(action) }
        fn composed(&self, frame: &Frame, width: usize) -> Result<Frame, Error> { self.inner.composed(frame, width) }
        fn encode(&self, picture: &Frame, format: Format) -> Result<Vec<u8>, Error> { self.inner.encode(picture, format) }
        fn windows(&self) -> Vec<Value> { self.inner.windows() }
        fn focus(&self) -> (String, String) { self.inner.focus() }
        fn elements(&self) -> Vec<Value> { self.inner.elements() }
        fn screen(&self) -> (f64, f64, f64) { self.inner.screen() }
        fn health(&self) -> Json { self.inner.health() }
        fn show(&self, what: &Json) { self.inner.show(what) }
        fn open(&self, url: &str) -> bool { self.inner.open(url) }
        fn has_microphone(&self) -> bool { self.inner.has_microphone() }
        fn microphone(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> { self.inner.microphone(take) }

        fn scroll_info(&self, _action: &Action) -> Option<ScrollInfo> {
            Some(self.scroll)
        }

        fn supports_closeup(&self) -> bool {
            true
        }

        fn closeup(&self, x: f64, y: f64, w: f64, h: f64) -> Result<Option<CloseupCrop>, Error> {
            let frame = self.inner.grab()?;
            let (_, _, scale) = self.inner.screen();
            CloseupCrop::from_single_screen_logical(&frame, x, y, w, h, scale)
                .map(Some)
                .map_err(Error::Unable)
        }
    }

    #[test]
    fn default_desktop_keeps_routes_compatible_and_returns_501_for_closeup() {
        let agent = Agent::new(Arc::new(FakeDesktop::new()));

        let (code, health) = into_json(agent.handle(req("GET", "/health", &[], b"")));
        assert_eq!(code, 200);
        let routes: Vec<&str> = health["routes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(routes.len(), ROUTES.len());
        assert!(!routes.contains(&"GET /closeup"));

        let (code, body) = into_json(agent.handle(req(
            "GET",
            "/closeup",
            &[("x", "10"), ("y", "10"), ("w", "50"), ("h", "40")],
            b"",
        )));
        assert_eq!(code, 501);
        assert_eq!(body["ok"], json!(false));

        let scroll_req = br#"{"action":{"kind":"scroll","args":{"amount":3}}}"#;
        let (code, run_body) = into_json(agent.handle(req("POST", "/run", &[], scroll_req)));
        assert_eq!(code, 200);
        assert_eq!(run_body["ok"], json!(true));
        assert!(run_body.get("scroll").is_none());
    }

    #[test]
    fn extended_desktop_exposes_closeup_and_scroll_info() {
        let desktop = ExtendedDesktop {
            inner: FakeDesktop::new(),
            scroll: ScrollInfo {
                scrollable: true,
                before: 0.1,
                after: 0.45,
                at_top: false,
                at_bottom: false,
            },
        };
        let agent = Agent::new(Arc::new(desktop));

        let (code, health) = into_json(agent.handle(req("GET", "/health", &[], b"")));
        assert_eq!(code, 200);
        let routes: Vec<&str> = health["routes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(routes.contains(&"GET /closeup"));
        let (code, frame) = into_json(agent.handle(req("GET", "/observe", &[], b"")));
        assert_eq!(code, 200);
        assert_eq!(frame["no_shots"],true);
        assert!(frame["image"].as_str().is_some_and(|s| !s.is_empty()));

        let (code, crop_body) = into_json(agent.handle(req(
            "GET",
            "/closeup",
            &[("x", "10"), ("y", "20"), ("w", "64"), ("h", "48")],
            b"",
        )));
        assert_eq!(code, 200);
        assert_eq!(crop_body["ok"], json!(true));
        assert_eq!(crop_body["width"], json!(64));
        assert_eq!(crop_body["height"], json!(48));
        assert!(!crop_body["image"].as_str().unwrap().is_empty());

        let (bad_code, _) = into_json(agent.handle(req(
            "GET",
            "/closeup",
            &[("x", "10"), ("y", "20"), ("w", "0"), ("h", "48")],
            b"",
        )));
        assert_eq!(bad_code, 400);

        let scroll_req = br#"{"action":{"kind":"scroll","args":{"amount":5}}}"#;
        let (code, run_body) = into_json(agent.handle(req("POST", "/run", &[], scroll_req)));
        assert_eq!(code, 200);
        let info = ScrollInfo::from_json(&run_body["scroll"]).expect("scroll info present");
        assert!(info.scrollable);
        assert!((info.before - 0.1).abs() < 1e-9);
        assert!((info.after - 0.45).abs() < 1e-9);
        assert!(!info.at_top);
        assert!(!info.at_bottom);
    }
}
