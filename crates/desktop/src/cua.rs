//! Persistent `cua-driver` MCP stdio session with generation-scoped target invalidation.
//!
//! No daemon startup, focus activation, arbitrary driver arguments or permission changes.
//! Reuses a single long-lived `cua-driver.exe mcp` child process over newline-delimited
//! JSON-RPC 2.0 (with `Content-Length` framing compatibility and explicit `NotSent`-only
//! fallback to one-shot `cua-driver.exe call`). Whenever the persistent connection drops,
//! exits, times out, or re-handshakes, the session generation increments immediately and
//! every previously captured snapshot token in `TargetRegistry` is invalidated.

use crate::local_tools::{
    bounded, bounded_input, cancel_token, cancelled_since, hidden, terminate,
};
use kalino_base::protocol::ActionResultState;
pub use kalino_base::targets::{Target, TargetRegistry, TARGETS};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    io::{BufRead, BufReader, Read, Write},
    process::{Child, Stdio},
    sync::{
        mpsc::{self, Receiver, SyncSender},
        Arc, LazyLock, Mutex,
    },
    thread,
    time::{Duration, Instant},
};

const MAX_FRAME_BYTES: usize = 4 * 1024 * 1024;
const INIT_TIMEOUT: Duration = Duration::from_millis(1500);
const PROBE_TIMEOUT: Duration = Duration::from_millis(750);
const CALL_TIMEOUT: Duration = Duration::from_secs(12);
const CANCEL_POLL_SLICE: Duration = Duration::from_millis(25);

#[path = "cua_capabilities.rs"]
mod capabilities;
pub use crate::browser_scope::run_isolated_browser_steps;
pub use capabilities::*;

impl CuaSessionClient {
    pub(crate) fn invalidate_window(&self, window: u64) {
        if matches!(self.registry, RegistryRef::Global(_)) && !std::ptr::eq(self, &*GLOBAL_CLIENT) {
            GLOBAL_CLIENT.invalidate_window(window);
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let registry = self.registry.get();
        inner.tracked_tokens.retain(|token| {
            if registry
                .resolve_target(token)
                .is_some_and(|t| t.window_id == window)
            {
                registry.capture(0, 0, &json!({"element_token":token,"role":"__revoked__"}));
                false
            } else {
                true
            }
        });
    }

    pub fn capabilities(&self) -> Result<CuaCapabilities, String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = Instant::now() + INIT_TIMEOUT;
        let token = cancel_token();
        self.ensure_connected_locked(&mut inner, deadline, token)
            .map_err(|e| e.message)?;
        let id = inner.next_id;
        inner.next_id += 1;
        let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/list","params":{}});
        let result = inner
            .pipe
            .as_mut()
            .unwrap()
            .exchange(&req, Some(id), deadline, token)
            .map_err(|e| e.message)?;
        let tools = result["result"]["tools"]
            .as_array()
            .ok_or("missing CUA tool list")?;
        Ok(CuaCapabilities::parse(&inner.version, tools))
    }

    pub(crate) fn packed_call(
        &self,
        args: &Value,
        stop: Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<Value, String> {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let id = inner.next_id;
        inner.next_id += 1;
        let pipe = inner.pipe.as_mut().ok_or("no negotiated browser session")?;
        pipe.stop = Some(stop);
        let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"browser","arguments":args}});
        let mut reply = pipe
            .exchange(
                &req,
                Some(id),
                Instant::now() + Duration::from_secs(60),
                cancel_token(),
            )
            .map_err(|_| "browser delivery unknown; do not retry")?;
        if !reply["result"].is_object() || !reply["error"].is_null() {
            return Err("browser request refused".into());
        }
        Ok(reply["result"].take())
    }
}

/// Structured error returned by CUA transport/execution calls so the single write commit
/// point can strictly separate `NotSent` from `Unknown` (possibly delivered).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CuaCallError {
    pub state: ActionResultState,
    pub message: String,
}

impl CuaCallError {
    pub fn not_sent(msg: impl Into<String>) -> Self {
        Self {
            state: ActionResultState::NotSent,
            message: msg.into(),
        }
    }

    pub fn unknown(msg: impl Into<String>) -> Self {
        Self {
            state: ActionResultState::Unknown,
            message: msg.into(),
        }
    }

    pub fn failed(msg: impl Into<String>) -> Self {
        Self {
            state: ActionResultState::Failed,
            message: msg.into(),
        }
    }
}

impl std::fmt::Display for CuaCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

/// Configurable process transport for `CuaSessionClient` (production default or test mock).
#[derive(Clone, Debug)]
pub struct CuaTransport {
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
    pub allow_cli_fallback: bool,
}

fn driver_program() -> String {
    #[cfg(windows)]
    if let Some(root) = std::env::var_os("LOCALAPPDATA") {
        let exe = std::path::PathBuf::from(root).join(r"Programs\Cua\cua-driver\bin\cua-driver.exe");
        if exe.is_file() {return exe.to_string_lossy().into_owned();}
    }
    "cua-driver.exe".into()
}

impl Default for CuaTransport {
    fn default() -> Self {
        let mut args = vec!["mcp".to_string()];
        if let Ok(sock) = std::env::var("SKYVOX_CUA_SOCKET") {
            let trimmed = sock.trim();
            if !trimmed.is_empty() {
                args.push("--socket".into());
                args.push(trimmed.into());
            }
        }
        Self {
            program: driver_program(),
            args,
            env: Vec::new(),
            allow_cli_fallback: true,
        }
    }
}

enum RegistryRef {
    Global(&'static TargetRegistry),
    Owned(Arc<TargetRegistry>),
}

impl RegistryRef {
    fn get(&self) -> &TargetRegistry {
        match self {
            Self::Global(r) => r,
            Self::Owned(r) => r.as_ref(),
        }
    }
}

struct PersistentPipe {
    stop: Option<Arc<std::sync::atomic::AtomicBool>>,
    child: Child,
    input: SyncSender<(Vec<u8>, SyncSender<bool>)>,
    output: Receiver<Result<(Value, bool), String>>,
    framed: bool,
}

fn read_jsonrpc_frame(r: &mut impl BufRead) -> Result<(Value, bool), String> {
    loop {
        let mut bytes = Vec::new();
        let n = r
            .by_ref()
            .take(MAX_FRAME_BYTES as u64 + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|_| "cua stdio read failed".to_string())?;
        if n == 0 {
            return Err("cua stdio closed".into());
        }
        if n > MAX_FRAME_BYTES {
            return Err("oversized cua frame".into());
        }
        let mut framed = false;
        if let Some((name, len)) = std::str::from_utf8(&bytes)
            .ok()
            .and_then(|s| s.split_once(':'))
        {
            if name.eq_ignore_ascii_case("Content-Length") {
                let size = len
                    .trim()
                    .parse::<usize>()
                    .ok()
                    .filter(|sz| *sz <= MAX_FRAME_BYTES)
                    .ok_or_else(|| "invalid cua Content-Length".to_string())?;
                let mut headers = r.by_ref().take(8192);
                loop {
                    bytes.clear();
                    if headers
                        .read_until(b'\n', &mut bytes)
                        .map_err(|_| "cua header read failed".to_string())?
                        == 0
                    {
                        return Err("incomplete cua headers".into());
                    }
                    if bytes == b"\r\n" || bytes == b"\n" {
                        break;
                    }
                }
                bytes.resize(size, 0);
                r.read_exact(&mut bytes)
                    .map_err(|_| "incomplete cua frame".to_string())?;
                framed = true;
            }
        }
        if let Ok(v) = serde_json::from_slice::<Value>(&bytes) {
            return Ok((v, framed));
        }
        if framed {
            return Err("invalid cua json frame".into());
        }
    }
}

fn matches_jsonrpc_id(msg: &Value, expected_id: u64) -> bool {
    msg.get("id").and_then(Value::as_u64) == Some(expected_id)
}

impl PersistentPipe {
    fn open(transport: &CuaTransport) -> Result<Self, String> {
        let mut cmd = hidden(&transport.program);
        cmd.args(&transport.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for (k, v) in &transport.env {
            cmd.env(k, v);
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cua process start failed: {e}"))?;
        let mut reader = BufReader::new(
            child
                .stdout
                .take()
                .ok_or_else(|| "cua stdout unavailable".to_string())?,
        );
        let mut writer = child
            .stdin
            .take()
            .ok_or_else(|| "cua stdin unavailable".to_string())?;
        let (tx, output) = mpsc::sync_channel(4);
        let (input, rx) = mpsc::sync_channel::<(Vec<u8>, SyncSender<bool>)>(1);
        thread::Builder::new()
            .name("skyvox-cua-reader".into())
            .spawn(move || loop {
                let frame = read_jsonrpc_frame(&mut reader);
                let err = frame.is_err();
                if tx.send(frame).is_err() || err {
                    break;
                }
            })
            .map_err(|_| "cannot start cua reader thread".to_string())?;
        thread::Builder::new()
            .name("skyvox-cua-writer".into())
            .spawn(move || {
                while let Ok((data, ack)) = rx.recv() {
                    let ok = writer.write_all(&data).and_then(|_| writer.flush()).is_ok();
                    if ack.send(ok).is_err() || !ok {
                        break;
                    }
                }
            })
            .map_err(|_| "cannot start cua writer thread".to_string())?;
        Ok(Self {
            stop: None,
            child,
            input,
            output,
            framed: false,
        })
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    fn write_payload(&mut self, mut bytes: Vec<u8>, deadline: Instant) -> Result<(), String> {
        let rem = deadline
            .checked_duration_since(Instant::now())
            .ok_or_else(|| "cua write timeout".to_string())?;
        let data = if self.framed {
            let mut header = format!("Content-Length: {}\r\n\r\n", bytes.len()).into_bytes();
            header.append(&mut bytes);
            header
        } else {
            bytes.push(b'\n');
            bytes
        };
        let (ack, done) = mpsc::sync_channel(1);
        self.input
            .try_send((data, ack))
            .map_err(|_| "cua stdin closed".to_string())?;
        match done.recv_timeout(rem) {
            Ok(true) => Ok(()),
            Ok(false) => Err("cua stdin write failed".into()),
            Err(_) => Err("cua write timeout".into()),
        }
    }

    /// Sends a JSON-RPC request/notification and waits for the matching response (if `id` is `Some`).
    /// Distinguishes write failures (`NotSent`) from post-send failures (`Unknown`).
    fn exchange(
        &mut self,
        payload: &Value,
        id: Option<u64>,
        deadline: Instant,
        cancel_at_start: u64,
    ) -> Result<Value, CuaCallError> {
        let stopped = |pipe: &Self| {
            pipe.stop
                .as_ref()
                .is_some_and(|s| s.load(std::sync::atomic::Ordering::Acquire))
        };
        if stopped(self) || cancelled_since(cancel_at_start) {
            return Err(CuaCallError::not_sent("cancelled before dispatch"));
        }
        let bytes = serde_json::to_vec(payload)
            .map_err(|e| CuaCallError::not_sent(format!("serialize failed: {e}")))?;
        self.write_payload(bytes, deadline)
            .map_err(CuaCallError::not_sent)?;
        let Some(expected_id) = id else {
            return Ok(Value::Null);
        };
        loop {
            if stopped(self) || cancelled_since(cancel_at_start) {
                return Err(CuaCallError::unknown(
                    "stopped while waiting for driver; verify state before retrying",
                ));
            }
            let Some(rem) = deadline.checked_duration_since(Instant::now()) else {
                return Err(CuaCallError::unknown(
                    "driver call timed out; verify state before retrying",
                ));
            };
            let slice = rem.min(CANCEL_POLL_SLICE);
            match self.output.recv_timeout(slice) {
                Ok(Ok((msg, framed))) => {
                    if matches_jsonrpc_id(&msg, expected_id) {
                        self.framed = framed;
                        return Ok(msg);
                    }
                }
                Ok(Err(e)) => {
                    return Err(CuaCallError::unknown(format!(
                        "driver connection dropped ({e}); verify state before retrying"
                    )));
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    return Err(CuaCallError::unknown(
                        "driver connection closed; verify state before retrying",
                    ));
                }
            }
        }
    }
}

impl Drop for PersistentPipe {
    fn drop(&mut self) {
        if self.stop.is_some() {
            // EOF lets packed MCP end its own lifecycle session (including isolated_new).
            let (empty, _) = mpsc::sync_channel(1);
            drop(std::mem::replace(&mut self.input, empty));
            let until = Instant::now() + Duration::from_millis(500);
            while Instant::now() < until && matches!(self.child.try_wait(), Ok(None)) {
                thread::sleep(Duration::from_millis(10));
            }
        }
        terminate(&mut self.child);
    }
}

struct SessionInner {
    version: String,
    transport: CuaTransport,
    pipe: Option<PersistentPipe>,
    initialized: bool,
    next_id: u64,
    generation: u64,
    connect_count: u64,
    tracked_tokens: HashSet<String>,
    token_generations: HashMap<String, u64>,
}

/// Thread-safe persistent CUA session client.
pub struct CuaSessionClient {
    inner: Mutex<SessionInner>,
    registry: RegistryRef,
}

impl CuaSessionClient {
    pub fn new_global(transport: CuaTransport) -> Self {
        Self {
            inner: Mutex::new(SessionInner {
                version: String::new(),
                transport,
                pipe: None,
                initialized: false,
                next_id: 1,
                generation: 1,
                connect_count: 0,
                tracked_tokens: HashSet::new(),
                token_generations: HashMap::new(),
            }),
            registry: RegistryRef::Global(&TARGETS),
        }
    }

    pub fn with_registry(transport: CuaTransport, registry: Arc<TargetRegistry>) -> Self {
        Self {
            inner: Mutex::new(SessionInner {
                version: String::new(),
                transport,
                pipe: None,
                initialized: false,
                next_id: 1,
                generation: 1,
                connect_count: 0,
                tracked_tokens: HashSet::new(),
                token_generations: HashMap::new(),
            }),
            registry: RegistryRef::Owned(registry),
        }
    }

    /// Current session generation; increments on every disconnect, restart, or re-handshake.
    pub fn generation(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .generation
    }

    /// Number of persistent child handshakes completed by this client.
    pub fn connect_count(&self) -> u64 {
        self.inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .connect_count
    }

    /// Whether a live, initialized persistent pipe is currently attached.
    pub fn is_connected(&self) -> bool {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if !inner.initialized {
            return false;
        }
        let alive = inner.pipe.as_mut().is_some_and(PersistentPipe::alive);
        if !alive {
            self.invalidate_locked(&mut inner);
        }
        alive
    }

    /// Explicitly drops the persistent child, bumps generation, and invalidates all tokens.
    pub fn reset_and_invalidate(&self) -> u64 {
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        self.invalidate_locked(&mut inner);
        inner.generation
    }

    /// Core safety invariant: on any disconnect/restart/re-handshake, bump generation and
    /// revoke every previously captured snapshot token in `TargetRegistry`.
    fn invalidate_locked(&self, inner: &mut SessionInner) {
        inner.generation = inner.generation.saturating_add(1);
        inner.initialized = false;
        // Drop and reap any lingering child process.
        drop(inner.pipe.take());
        let reg = self.registry.get();
        for tok in inner.tracked_tokens.drain() {
            if reg.resolve_target(&tok).is_some() {
                // `TargetRegistry::capture` poisons any mismatched existing token by setting `pid = 0`,
                // causing `TargetRegistry::resolve_target(&tok)` to immediately return `None`.
                reg.capture(
                    0,
                    0,
                    &json!({
                        "element_token": tok,
                        "role": "__revoked__",
                        "name": "__revoked__"
                    }),
                );
            }
        }
        inner.token_generations.clear();
    }

    fn record_captured_tokens(&self, value: &Value) {
        let mut tokens = Vec::new();
        collect_tokens(value, &mut tokens);
        if tokens.is_empty() {
            return;
        }
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let generation = inner.generation;
        for tok in tokens {
            inner.tracked_tokens.insert(tok.clone());
            inner.token_generations.insert(tok, generation);
        }
    }

    /// Resolves a token only if it exists in `TargetRegistry` and has not been invalidated
    /// by a session generation bump.
    pub fn resolve_target(&self, token: &str) -> Option<Target> {
        let target = self.registry.get().resolve_target(token)?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&gen) = inner.token_generations.get(token) {
            if gen != inner.generation {
                return None;
            }
        }
        Some(target)
    }

    pub fn validate_target_window(
        &self,
        pid: u64,
        window_id: u64,
        steps: &[Value],
        focused_window_id: Option<u64>,
    ) -> Result<(), String> {
        self.registry
            .get()
            .validate_target_window(pid, window_id, steps, focused_window_id)?;
        let inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        for s in steps {
            let tok = s["element_token"].as_str().unwrap_or_default();
            if let Some(&gen) = inner.token_generations.get(tok) {
                if gen != inner.generation {
                    return Err("stale_target: session generation changed".into());
                }
            }
        }
        Ok(())
    }

    fn ensure_connected_locked(
        &self,
        inner: &mut SessionInner,
        deadline: Instant,
        cancel_at_start: u64,
    ) -> Result<bool, CuaCallError> {
        let mut reconnected = false;
        if let Some(pipe) = inner.pipe.as_mut() {
            if inner.initialized && pipe.alive() {
                return Ok(false);
            }
            // Existing session died or was half-open -> bump generation & invalidate old tokens!
            self.invalidate_locked(inner);
            reconnected = true;
        } else if inner.connect_count > 0 && !inner.tracked_tokens.is_empty() {
            self.invalidate_locked(inner);
            reconnected = true;
        }

        if cancelled_since(cancel_at_start) {
            return Err(CuaCallError::not_sent("cancelled before connect"));
        }

        let mut pipe = PersistentPipe::open(&inner.transport).map_err(CuaCallError::not_sent)?;
        let init_id = inner.next_id;
        inner.next_id += 1;
        let init_deadline = deadline.min(Instant::now() + INIT_TIMEOUT);
        let init_req = json!({
            "jsonrpc": "2.0",
            "id": init_id,
            "method": "initialize",
            "params": {
                "protocolVersion": "2024-11-05",
                "capabilities": {},
                "clientInfo": { "name": "skyvox", "version": env!("CARGO_PKG_VERSION") }
            }
        });
        let resp = match pipe.exchange(&init_req, Some(init_id), init_deadline, cancel_at_start) {
            Ok(v) => v,
            Err(e) => {
                drop(pipe);
                return Err(CuaCallError::not_sent(format!(
                    "cua handshake failed: {}",
                    e.message
                )));
            }
        };
        if resp.get("error").is_some_and(|e| !e.is_null()) {
            drop(pipe);
            return Err(CuaCallError::not_sent("cua initialize rejected"));
        }
        inner.version = resp["result"]["serverInfo"]["version"]
            .as_str()
            .unwrap_or_default()
            .into();
        let notify = json!({
            "jsonrpc": "2.0",
            "method": "notifications/initialized",
            "params": {}
        });
        if let Err(e) = pipe.exchange(&notify, None, init_deadline, cancel_at_start) {
            drop(pipe);
            return Err(CuaCallError::not_sent(format!(
                "cua initialized notify failed: {}",
                e.message
            )));
        }

        if inner.connect_count > 0 && !reconnected {
            // Re-handshake after an earlier session always bumps generation and invalidates old tokens.
            self.invalidate_locked(inner);
            reconnected = true;
        }
        inner.pipe = Some(pipe);
        inner.initialized = true;
        inner.connect_count += 1;
        Ok(reconnected)
    }

    /// Calls a tool over the persistent MCP stdio session.
    ///
    /// For write tools (`run_steps`), if a disconnect occurred before dispatch, old tokens are
    /// invalidated and the call is rejected with `NotSent` (`stale_target:...`) instead of
    /// blindly replaying stale element tokens against a new session.
    /// If a disconnect/timeout/cancel occurs *after* writing to stdin, the session is torn down,
    /// tokens are invalidated, and `Unknown` is returned (never retried).
    pub fn call_tool(
        &self,
        tool: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<String, CuaCallError> {
        if tool.starts_with("browser") || tool == "get_browser_state" {
            return Err(CuaCallError::not_sent("browser scope required"));
        }
        self.dispatch(tool, params, timeout)
    }

    pub(crate) fn dispatch(
        &self,
        tool: &str,
        params: &Value,
        timeout: Duration,
    ) -> Result<String, CuaCallError> {
        let cancel_at_start = cancel_token();
        let deadline = Instant::now() + timeout;
        let is_write = !matches!(
            tool,
            "list_windows" | "get_window_state" | "get_desktop_state"
        );
        let mut inner = self.inner.lock().unwrap_or_else(|e| e.into_inner());

        let reconnected = match self.ensure_connected_locked(&mut inner, deadline, cancel_at_start)
        {
            Ok(r) => r,
            Err(err) => {
                if inner.transport.allow_cli_fallback
                    && (!is_write || tool == "run_steps")
                    && err.state == ActionResultState::NotSent
                {
                    drop(inner);
                    return cli_call_fallback(tool, params, timeout);
                }
                return Err(err);
            }
        };

        if is_write && reconnected {
            return Err(CuaCallError::not_sent(
                "stale_target: driver reconnected; old snapshot tokens invalidated",
            ));
        }

        let id = inner.next_id;
        inner.next_id += 1;
        let req = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": tool,
                "arguments": params
            }
        });

        let exchange_res = inner.pipe.as_mut().expect("connected pipe").exchange(
            &req,
            Some(id),
            deadline,
            cancel_at_start,
        );

        match exchange_res {
            Ok(envelope) => {
                if envelope.get("error").is_some_and(|e| !e.is_null()) {
                    return Err(CuaCallError::failed(
                        "driver refused or failed; verify state before retrying",
                    ));
                }
                let result_val = envelope.get("result").cloned().unwrap_or(Value::Null);
                Ok(result_val.to_string())
            }
            Err(err) => {
                // Any transport error / timeout / cancel invalidates session generation & old tokens.
                self.invalidate_locked(&mut inner);
                if !is_write && err.state == ActionResultState::NotSent {
                    // Read-only call never left the pipe -> safe to reconnect once and retry.
                    if self
                        .ensure_connected_locked(&mut inner, deadline, cancel_at_start)
                        .is_ok()
                    {
                        let retry_id = inner.next_id;
                        inner.next_id += 1;
                        let retry_req = json!({
                            "jsonrpc": "2.0",
                            "id": retry_id,
                            "method": "tools/call",
                            "params": {
                                "name": tool,
                                "arguments": params
                            }
                        });
                        if let Ok(env) = inner.pipe.as_mut().expect("reconnected pipe").exchange(
                            &retry_req,
                            Some(retry_id),
                            deadline,
                            cancel_at_start,
                        ) {
                            if env.get("error").is_none_or(Value::is_null) {
                                return Ok(env
                                    .get("result")
                                    .cloned()
                                    .unwrap_or(Value::Null)
                                    .to_string());
                            }
                        } else {
                            self.invalidate_locked(&mut inner);
                        }
                    }
                }
                Err(err)
            }
        }
    }

    pub fn execute_at(
        &self,
        kind: &str,
        args: &Value,
        foreground: Option<&str>,
    ) -> Result<String, CuaCallError> {
        let (tool, p) = request(kind, args).map_err(CuaCallError::not_sent)?;
        if kind == "cua_act" {
            self.validate_target_window(
                args["pid"].as_u64().unwrap_or_default(),
                args["window_id"].as_u64().unwrap_or_default(),
                args["steps"].as_array().unwrap(),
                None,
            )
            .map_err(CuaCallError::not_sent)?;
            for step in args["steps"].as_array().unwrap() {
                let target = self
                    .resolve_target(step["element_token"].as_str().unwrap())
                    .ok_or_else(|| CuaCallError::not_sent("stale_target: expired"))?;
                if target.foreground.is_some() && target.foreground.as_deref() != foreground {
                    return Err(CuaCallError::not_sent(
                        "stale_target: foreground changed since inspection",
                    ));
                }
            }
        }
        let raw = self.call_tool(tool, &p, CALL_TIMEOUT)?;
        let identity = (tool != "list_windows").then(|| {
            (
                args["pid"].as_u64().unwrap(),
                args["window_id"].as_u64().unwrap(),
            )
        });
        result_for_client(&raw, identity, foreground, self).map_err(CuaCallError::failed)
    }
}

// The packed browser uses the standard MCP interface. UIA needs the individual window tools.
static GLOBAL_CLIENT: LazyLock<CuaSessionClient> = LazyLock::new(|| {
    let mut transport = CuaTransport::default();
    if transport.args.len() == 1 { transport.args.push("--legacy-mcp".into()); }
    CuaSessionClient::new_global(transport)
});

fn cli_call_fallback(
    tool: &str,
    params: &Value,
    timeout: Duration,
) -> Result<String, CuaCallError> {
    let payload = serde_json::to_vec(params)
        .map_err(|e| CuaCallError::not_sent(format!("serialize failed: {e}")))?;
    bounded_input(
        hidden(&driver_program()).args(["call", tool]),
        timeout,
        512 * 1024,
        Some(payload),
    )
    .map_err(|_| {
        CuaCallError::unknown("driver call failed or timed out; verify state before retrying")
    })
}

fn collect_tokens(v: &Value, out: &mut Vec<String>) {
    match v {
        Value::Array(items) => {
            for item in items {
                collect_tokens(item, out);
            }
        }
        Value::Object(obj) => {
            if let Some(tok) = obj.get("element_token").and_then(Value::as_str) {
                if tok
                    .rsplit_once(':')
                    .is_some_and(|(id, idx)| !id.is_empty() && idx.parse::<u32>().is_ok())
                {
                    out.push(tok.to_string());
                }
            }
            for child in obj.values() {
                collect_tokens(child, out);
            }
        }
        _ => {}
    }
}

/// Returns the current global CUA session generation.
pub fn session_generation() -> u64 {
    GLOBAL_CLIENT.generation()
}

/// Explicitly drops the global CUA session, bumps generation, and invalidates all tracked tokens.
pub fn invalidate_session_tokens() -> u64 {
    GLOBAL_CLIENT.reset_and_invalidate()
}

/// Resolves a target token from `TARGETS`, respecting session generation invalidation.
pub fn resolve_target(token: &str) -> Option<Target> {
    GLOBAL_CLIENT.resolve_target(token)
}

/// Validates target window & token freshness against `TARGETS` and the active session generation.
pub fn validate_target_window(
    pid: u64,
    window_id: u64,
    steps: &[Value],
    focused_window_id: Option<u64>,
) -> Result<(), String> {
    GLOBAL_CLIENT.validate_target_window(pid, window_id, steps, focused_window_id)
}

pub fn available(enabled: bool) -> bool {
    if !(enabled && cfg!(windows)) {
        return false;
    }
    if GLOBAL_CLIENT.is_connected() {
        return true;
    }
    if GLOBAL_CLIENT
        .call_tool("list_windows", &json!({"pid": 2147483647}), PROBE_TIMEOUT)
        .is_ok_and(|s| {
            serde_json::from_str::<Value>(&s)
                .is_ok_and(|v| (v.is_object() || v.is_array()) && !failed(&v))
        })
    {
        return true;
    }
    bounded(
        hidden(&driver_program()).args(["call", "list_windows", r#"{"pid":2147483647}"#]),
        PROBE_TIMEOUT,
        4096,
    )
    .is_ok_and(|s| {
        serde_json::from_str::<Value>(&s)
            .is_ok_and(|v| (v.is_object() || v.is_array()) && !failed(&v))
    })
}

pub fn request(kind: &str, a: &Value) -> Result<(&'static str, Value), String> {
    let pid = a["pid"]
        .as_u64()
        .filter(|n| u32::try_from(*n).is_ok())
        .ok_or("invalid pid")?;
    let window = a["window_id"].as_u64().ok_or("missing window_id")?;
    let query = a["query"].as_str().unwrap_or("");
    if kind == "cua_inspect" && window == 0 {
        let mut p = json!({});
        if pid != 0 {
            p["pid"] = json!(pid)
        }
        if !query.is_empty() {
            p["app"] = json!(query)
        }
        return Ok(("list_windows", p));
    }
    if pid == 0 || window == 0 {
        return Err("select a window first".into());
    }
    let mut p =
        json!({"pid":pid,"window_id":window,"session":format!("skyvox-{}",std::process::id())});
    match kind {
        "cua_inspect" => {
            p["include_screenshot"] = json!(false);
            p["max_elements"] = json!(100);
            if !query.is_empty() {
                p["query"] = json!(query)
            }
            Ok(("get_window_state", p))
        }
        "cua_browser" => Ok(("get_browser_state", p)),
        "cua_act" => {
            let actions = a["steps"]
                .as_array()
                .filter(|s| (1..=12).contains(&s.len()))
                .ok_or("expected 1-12 steps")?;
            let mut steps = vec![];
            for action in actions {
                let token = action["element_token"]
                    .as_str()
                    .filter(|s| {
                        s.rsplit_once(':')
                            .is_some_and(|(id, i)| !id.is_empty() && i.parse::<u32>().is_ok())
                    })
                    .ok_or("need snapshot_id:index")?;
                steps.push(match action["op"].as_str(){
                    Some("click")=>json!({"click":{"element_token":token}}),
                    Some("set_value")=>json!({"set_value":{"element_token":token,"value":action["value"].as_str().ok_or("missing value")?}}),
                    _=>return Err("use click or set_value".into())
                });
            }
            p["steps"] = Value::Array(steps);
            p["delivery_mode"] = json!("background");
            p["foreground_fallback"] = json!(false);
            p["observe"] = json!({"include_screenshot":false,"max_elements":80});
            Ok(("run_steps", p))
        }
        _ => Err("unsupported driver call".into()),
    }
}

/// Preserve original indices from filtered trees. Never manufacture a token from
/// the position in a filtered array or return passwords and image payloads.
pub fn compact(v: &mut Value, snapshot: Option<&str>) {
    match v {
        Value::Array(rows) => {
            for row in rows {
                compact(row, snapshot);
            }
        }
        Value::Object(obj) => {
            if obj.get("type").and_then(Value::as_str) == Some("image") {
                obj.remove("data");
            }
            for k in [
                "image",
                "screenshot",
                "accessibility_tree_raw",
                "raw_tree",
                "screenshot_frame",
                "frame",
                "bounds",
            ] {
                obj.remove(k);
            }
            kalino_base::protocol::redact_password_control(obj);
            let id = obj
                .get("snapshot_id")
                .and_then(Value::as_str)
                .or(snapshot)
                .map(str::to_owned);
            if let (Some(id), Some(i)) = (&id, obj.get("index").and_then(Value::as_u64)) {
                if obj.contains_key("role") && !obj.contains_key("element_token") {
                    obj.insert("element_token".into(), json!(format!("{id}:{i}")));
                }
            }
            for child in obj.values_mut() {
                compact(child, id.as_deref());
            }
        }
        _ => {}
    }
}

fn failed(v: &Value) -> bool {
    v["isError"] == true
        || v.get("error").is_some_and(|e| !e.is_null())
        || v["ok"] == false
        || v.get("refusal").is_some_and(|e| !e.is_null())
}

pub fn result(raw: &str) -> Result<String, String> {
    result_for(raw, None, None)
}

fn result_for(
    raw: &str,
    identity: Option<(u64, u64)>,
    foreground: Option<&str>,
) -> Result<String, String> {
    result_for_client(raw, identity, foreground, &GLOBAL_CLIENT)
}

fn result_for_client(
    raw: &str,
    identity: Option<(u64, u64)>,
    foreground: Option<&str>,
    client: &CuaSessionClient,
) -> Result<String, String> {
    let mut v: Value =
        serde_json::from_str(raw).map_err(|_| "invalid or oversized driver result")?;
    if failed(&v) || failed(&v["structuredContent"]) || !(v.is_object() || v.is_array()) {
        return Err("driver refused or failed; verify state before retrying".into());
    }
    // An MCP envelope can repeat the whole unredacted tree as text.
    if v["structuredContent"].is_object() || v["structuredContent"].is_array() {
        v = v["structuredContent"].take();
    }
    compact(&mut v, None);
    if let Some((pid, window)) = identity {
        client
            .registry
            .get()
            .capture_at(pid, window, &v, foreground);
        client.record_captured_tokens(&v);
    }
    let s = v.to_string();
    Ok(if s.len() > 12000 {
        format!(
            "{}… [truncated; narrow query]",
            s.chars().take(8000).collect::<String>()
        )
    } else {
        s
    })
}

pub fn execute(kind: &str, args: &Value) -> Result<String, String> {
    execute_at(kind, args, None)
}

/// Return only names and roles of controls from this inspection, never raw values or screenshots.
pub fn background_controls(pid: u64, window: u64) -> Result<Vec<(String,Target)>,String> {
    let (tool, mut args) = request("cua_inspect", &json!({"pid":pid, "window_id":window}))?;
    args["full_output"] = json!(true);
    let raw = GLOBAL_CLIENT.call_tool(tool, &args, CALL_TIMEOUT).map_err(|e| e.message)?;
    let mut v: Value = serde_json::from_str(&raw).map_err(|_| "invalid driver response")?;
    if failed(&v) || failed(&v["structuredContent"]) { return Err("inspection refused".into()); }
    if v["structuredContent"].is_object() || v["structuredContent"].is_array() {
        v = v["structuredContent"].take();
    }
    compact(&mut v,None);
    GLOBAL_CLIENT.registry.get().capture(pid,window,&v);
    GLOBAL_CLIENT.record_captured_tokens(&v);
    let mut tokens = Vec::new();
    collect_tokens(&v,&mut tokens);
    let mut controls = Vec::new();
    for token in tokens {
        let Some(target) = resolve_target(&token) else {continue};
        if target.pid == pid && target.window_id == window && !target.is_password &&
            !target.role.is_empty() && !target.label.is_empty() && target.label.len() <= 256 {
            controls.push((token,target));
        }
    }
    if controls.is_empty() {return Err("no eligible controls".into());}
    Ok(controls)
}

pub fn execute_at(kind: &str, args: &Value, foreground: Option<&str>) -> Result<String, String> {
    execute_at_with_state(kind, args, foreground).map_err(|e| e.message)
}

pub fn execute_at_with_state(
    kind: &str,
    args: &Value,
    foreground: Option<&str>,
) -> Result<String, CuaCallError> {
    GLOBAL_CLIENT.execute_at(kind, args, foreground)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::BufRead;

    /// In-process test helper binary mode: speaks newline-delimited MCP JSON-RPC 2.0 on stdio.
    fn run_mock_cua_mcp_server() {
        let stdin = std::io::stdin();
        let mut stdout = std::io::stdout();
        let pid = std::process::id();
        let mut init_calls = 0u64;
        let mut tool_calls = 0u64;
        let crash_after: Option<u64> = std::env::var("SKYVOX_MOCK_CUA_CRASH_AFTER")
            .ok()
            .and_then(|s| s.parse().ok());
        let stall_on_call: Option<u64> = std::env::var("SKYVOX_MOCK_CUA_STALL_ON")
            .ok()
            .and_then(|s| s.parse().ok());

        for line in stdin.lock().lines() {
            let Ok(line) = line else { break };
            if line.trim().is_empty() {
                continue;
            }
            let Ok(msg) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            let method = msg["method"].as_str().unwrap_or("");
            let id = msg.get("id").cloned();
            match method {
                "initialize" => {
                    init_calls += 1;
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "protocolVersion": "2024-11-05",
                            "serverInfo": { "name": "mock-cua","version":"0.87.0", "pid": pid, "init_calls": init_calls }
                        }
                    });
                    let _ = writeln!(stdout, "{resp}");
                    let _ = stdout.flush();
                }
                "notifications/initialized" => {}
                "tools/list" => {
                    let resp = json!({"jsonrpc":"2.0","id":id,"result":{"tools":["browser","browser_grant_scope","browser_revoke_grant","browser_scoped_action"]}});
                    writeln!(stdout, "{resp}").unwrap();
                    stdout.flush().unwrap();
                }
                "tools/call" => {
                    tool_calls += 1;
                    if stall_on_call == Some(tool_calls) {
                        std::thread::sleep(Duration::from_secs(10));
                    }
                    let tool_name = msg["params"]["name"].as_str().unwrap_or("");
                    if tool_name == "browser" {
                        let args = &msg["params"]["arguments"];
                        let ok = tool_calls == 1
                            && args["profile"] == "isolated"
                            && args["image"] == false
                            && args["steps"].as_array().is_some_and(|a| a.len() == 2);
                        let response = json!({"jsonrpc":"2.0","id":id,"result":{"isError":!ok,"_meta":{"ai.cua/live":{"missing_receipt":false,"requested":2,"completed":2}},"content":[{"type":"text","text":"price 42"}]}});
                        writeln!(stdout, "{response}").unwrap();
                        stdout.flush().unwrap();
                        continue;
                    }
                    let snapshot_id = format!("snap-{pid}-{tool_calls}");
                    let structured = match tool_name {
                        "browser_grant_scope" => {
                            json!({"ok":true,"grant_id":snapshot_id,"scope":msg["params"]["arguments"]})
                        }
                        "browser_revoke_grant" | "browser_scoped_action" => json!({"ok":true}),
                        "list_windows" => json!({
                            "ok": true,
                            "server_pid": pid,
                            "init_calls": init_calls,
                            "tool_calls": tool_calls,
                            "windows": [{"pid": 12, "window_id": 34}]
                        }),
                        "get_window_state" => json!({
                            "ok": true,
                            "server_pid": pid,
                            "init_calls": init_calls,
                            "tool_calls": tool_calls,
                            "snapshot_id": snapshot_id,
                            "items": [{"role": "Button", "name": "Play", "index": 7}]
                        }),
                        "run_steps" => json!({
                            "ok": true,
                            "server_pid": pid,
                            "init_calls": init_calls,
                            "tool_calls": tool_calls,
                            "snapshot_id": snapshot_id,
                            "items": [{"role": "Button", "name": "Pause", "index": 7}]
                        }),
                        _ => json!({"ok": false, "error": "unknown tool"}),
                    };
                    let resp = json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "result": {
                            "structuredContent": structured
                        }
                    });
                    let _ = writeln!(stdout, "{resp}");
                    let _ = stdout.flush();
                    if crash_after == Some(tool_calls) {
                        std::process::exit(1);
                    }
                }
                _ => {}
            }
        }
    }

    fn mock_transport(extra_env: &[(&str, &str)]) -> CuaTransport {
        let exe = std::env::current_exe().expect("test binary path");
        let mut env = vec![("SKYVOX_MOCK_CUA_SERVER".to_string(), "1".to_string())];
        for (k, v) in extra_env {
            env.push(((*k).to_string(), (*v).to_string()));
        }
        CuaTransport {
            program: exe.to_string_lossy().into_owned(),
            args: vec![
                "--exact".into(),
                "cua::tests::persistent_channel_reuses_process_without_cold_start".into(),
                "--nocapture".into(),
            ],
            env,
            allow_cli_fallback: false,
        }
    }

    #[test]
    #[ignore = "requires an off-screen fixture containing SkyVoxProofButton"]
    fn local_background_control() {
        let pid = std::env::var("SKYVOX_PROBE_PID").unwrap().parse::<u64>().unwrap();
        let window = std::env::var("SKYVOX_PROBE_HWND").unwrap().parse::<u64>().unwrap();
        let nodes = background_controls(pid,window).unwrap();
        let (token,_) = nodes.iter().find(|(_,t)|t.label=="SkyVoxProofButton").expect("missing test button");
        let args = json!({"pid":pid,"window_id":window,"steps":[{"op":"click","element_token":token}]});
        execute("cua_act",&args).unwrap();
    }

    #[test]
    fn packed_browser_uses_one_tool_call_and_no_existing_profile() {
        let client = CuaSessionClient::new_global(mock_transport(&[]));
        let reply = crate::browser_scope::run_session(
            &client,
            "https://shop.example",
            "job",
            &[json!({"op":"click","selector":"#prices"})],
            Arc::default(),
        )
        .unwrap();
        assert_eq!(reply, json!({"ok":true,"completed":2,"view":["price 42"]}));
        assert_eq!(client.connect_count(), 1);
        assert!(client
            .call_tool("browser", &json!({"profile":"existing"}), CALL_TIMEOUT)
            .is_err());
    }

    #[test]
    fn browser_grants_revoke_only_bound_window_and_reuse_session() {
        use crate::browser_scope::BrowserGrantManager;
        let reg = Arc::new(TargetRegistry::default());
        let client = Arc::new(CuaSessionClient::with_registry(
            mock_transport(&[]),
            reg.clone(),
        ));
        let manager = BrowserGrantManager::new(client.clone()).unwrap();
        let host = "https://shop.example";
        let grant = manager
            .grant_scope(host, Some("one"), 12, 34, Duration::from_secs(30))
            .unwrap();
        let observe = |window| {
            let s = client
                .execute_at("cua_inspect", &json!({"pid":12,"window_id":window}), None)
                .unwrap();
            serde_json::from_str::<Value>(&s).unwrap()["items"][0]["element_token"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let a = observe(34);
        let b = observe(35);
        assert!(manager.switch_tab(host, "one", 34).is_ok());
        assert!(manager.switch_tab(host, "two", 34).is_err());
        assert!(manager
            .authorize_action("https://shop.example.evil", Some("one"), 34)
            .is_err());
        assert!(manager.authorize_action(host, None, 34).is_err());
        assert!(manager.authorize_action(host, Some("one"), 35).is_err());
        manager.revoke_grant(&grant.grant_id).unwrap();
        assert!(manager.switch_tab(host, "one", 34).is_err());
        assert!(reg.resolve_target(&a).is_none() && reg.resolve_target(&b).is_some());
        manager
            .grant_scope(host, None, 12, 35, Duration::from_secs(30))
            .unwrap();
        manager.revoke_all().unwrap();
        assert!(reg.resolve_target(&b).is_none());
        assert_eq!(client.connect_count(), 1);
    }

    #[test]
    fn driver_snapshot_preserves_original_focus_and_index() {
        let raw = r#"{"snapshot_id":"focus-test","items":[{"role":"Button","name":"Delete","index":17}]}"#;
        result_for(raw, Some((12, 34)), Some("foreground-a")).unwrap();
        let target = resolve_target("focus-test:17").unwrap();
        assert_eq!(target.label, "Delete");
        let args = json!({"pid":12,"window_id":34,"steps":[{"op":"click","element_token":"focus-test:17"}]});
        assert!(execute_at("cua_act", &args, Some("foreground-b"))
            .unwrap_err()
            .starts_with("stale_target:"));
    }

    #[test]
    fn persistent_channel_reuses_process_without_cold_start() {
        if std::env::var_os("SKYVOX_MOCK_CUA_SERVER").is_some() {
            run_mock_cua_mcp_server();
            return;
        }
        let reg = Arc::new(TargetRegistry::default());
        let client = CuaSessionClient::with_registry(mock_transport(&[]), reg.clone());
        let gen0 = client.generation();

        let inspect_args = json!({"pid": 12, "window_id": 34});
        let r1: Value = serde_json::from_str(
            &client
                .execute_at("cua_inspect", &inspect_args, Some("win-a"))
                .unwrap(),
        )
        .unwrap();
        let r2: Value = serde_json::from_str(
            &client
                .execute_at("cua_inspect", &inspect_args, Some("win-a"))
                .unwrap(),
        )
        .unwrap();
        let tok2 = r2["items"][0]["element_token"]
            .as_str()
            .unwrap()
            .to_string();
        let act_args = json!({
            "pid": 12,
            "window_id": 34,
            "steps": [{"op": "click", "element_token": tok2}]
        });
        let r3: Value = serde_json::from_str(
            &client
                .execute_at("cua_act", &act_args, Some("win-a"))
                .unwrap(),
        )
        .unwrap();

        // All 3 calls reused the exact same child process & single initialize handshake.
        assert_eq!(client.connect_count(), 1);
        assert_eq!(client.generation(), gen0);
        assert_eq!(r1["server_pid"], r2["server_pid"]);
        assert_eq!(r2["server_pid"], r3["server_pid"]);
        assert_eq!(r1["init_calls"], 1);
        assert_eq!(r2["init_calls"], 1);
        assert_eq!(r3["init_calls"], 1);
        assert_eq!(r1["tool_calls"], 1);
        assert_eq!(r2["tool_calls"], 2);
        assert_eq!(r3["tool_calls"], 3);
        assert!(client.is_connected());
    }

    #[test]
    fn disconnect_and_reconnect_bumps_generation_and_invalidates_old_tokens() {
        let reg = Arc::new(TargetRegistry::default());
        let client = CuaSessionClient::with_registry(
            mock_transport(&[("SKYVOX_MOCK_CUA_CRASH_AFTER", "1")]),
            reg.clone(),
        );
        let gen0 = client.generation();
        let inspect_args = json!({"pid": 12, "window_id": 34});

        // Call 1 succeeds, captures token, then mock server exits immediately to simulate crash.
        let r1: Value = serde_json::from_str(
            &client
                .execute_at("cua_inspect", &inspect_args, Some("win-a"))
                .unwrap(),
        )
        .unwrap();
        let old_token = r1["items"][0]["element_token"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(reg.resolve_target(&old_token).is_some());
        assert!(client.resolve_target(&old_token).is_some());

        // Give the mock process a moment to finish exiting so disconnect is observable.
        std::thread::sleep(Duration::from_millis(80));

        // Attempting a write with the old token must NOT reuse or replay after crash;
        // triggering reconnect bumps generation and invalidates old tokens in TargetRegistry.
        let r2: Value = serde_json::from_str(
            &client
                .execute_at("cua_inspect", &inspect_args, Some("win-a"))
                .unwrap(),
        )
        .unwrap();
        assert_ne!(r1["server_pid"], r2["server_pid"]);
        assert_eq!(client.connect_count(), 2);
        assert!(client.generation() > gen0);

        // Old token is completely invalidated in BOTH TargetRegistry and CuaSessionClient.
        assert!(
            reg.resolve_target(&old_token).is_none(),
            "TargetRegistry must invalidate old token after reconnect"
        );
        assert!(client.resolve_target(&old_token).is_none());

        let stale_act = json!({
            "pid": 12,
            "window_id": 34,
            "steps": [{"op": "click", "element_token": old_token}]
        });
        let err = client
            .execute_at("cua_act", &stale_act, Some("win-a"))
            .unwrap_err();
        assert_eq!(err.state, ActionResultState::NotSent);
        assert!(
            err.message.starts_with("stale_target:"),
            "expected stale_target error, got: {}",
            err.message
        );
    }

    #[test]
    fn timeout_or_cancel_returns_unknown_and_invalidates_tokens_without_retry() {
        let reg = Arc::new(TargetRegistry::default());
        let client = CuaSessionClient::with_registry(
            mock_transport(&[("SKYVOX_MOCK_CUA_STALL_ON", "2")]),
            reg.clone(),
        );
        let inspect_args = json!({"pid": 12, "window_id": 34});
        let r1: Value = serde_json::from_str(
            &client
                .execute_at("cua_inspect", &inspect_args, Some("win-a"))
                .unwrap(),
        )
        .unwrap();
        let old_token = r1["items"][0]["element_token"]
            .as_str()
            .unwrap()
            .to_string();
        assert!(reg.resolve_target(&old_token).is_some());
        let gen_before = client.generation();

        // Call 2 stalls on the server; short timeout must abort, kill child, bump generation,
        // invalidate tokens, and report Unknown (never auto-retry writes).
        let err = client
            .call_tool(
                "run_steps",
                &json!({"steps": []}),
                Duration::from_millis(120),
            )
            .unwrap_err();
        assert_eq!(err.state, ActionResultState::Unknown);
        assert!(client.generation() > gen_before);
        assert!(reg.resolve_target(&old_token).is_none());
        assert!(!client.is_connected());
    }
}
