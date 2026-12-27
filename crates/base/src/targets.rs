//! Shared between the driver adapter and judge. Only driver observations populate this table.
use serde_json::Value;
use std::{
    collections::VecDeque,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

#[derive(Clone, Debug)]
pub struct Target {
    pub pid: u64,
    pub window_id: u64,
    pub snapshot_id: String,
    pub role: String,
    pub label: String,
    pub is_password: bool,
    pub captured_at: Instant,
    pub foreground: Option<String>,
}
pub struct TargetRegistry {
    entries: Mutex<VecDeque<(String, Target)>>,
    ttl: Duration,
}
impl Default for TargetRegistry {
    fn default() -> Self {
        Self::new(Duration::from_secs(30))
    }
}
impl TargetRegistry {
    pub fn new(ttl: Duration) -> Self {
        Self {
            entries: Mutex::default(),
            ttl,
        }
    }
    pub fn capture(&self, pid: u64, window_id: u64, tree: &Value) {
        self.capture_at(pid, window_id, tree, None)
    }
    pub fn capture_at(&self, pid: u64, window_id: u64, tree: &Value, foreground: Option<&str>) {
        let now = Instant::now();
        let mut entries = self.entries.lock().unwrap();
        entries.retain(|(_, t)| t.captured_at.elapsed() < self.ttl);
        let mut stack = vec![(tree, None)];
        while let Some((node, parent_snapshot)) = stack.pop() {
            match node {
                Value::Array(a) => stack.extend(a.iter().map(|child| (child, parent_snapshot))),
                Value::Object(o) => {
                    if node["pid"].as_u64().is_some_and(|p| p != pid)
                        || node["window_id"].as_u64().is_some_and(|w| w != window_id)
                    {
                        continue;
                    }
                    let snapshot = node["snapshot_id"].as_str().or(parent_snapshot);
                    stack.extend(o.values().map(|child| (child, snapshot)));
                    let Some(token) = node["element_token"].as_str() else {
                        continue;
                    };
                    let Some((id, i)) = token.rsplit_once(':') else {
                        continue;
                    };
                    if id.is_empty()
                        || i.parse::<u32>().is_err()
                        || snapshot.is_some_and(|s| s != id)
                        || node["index"]
                            .as_u64()
                            .is_some_and(|n| Some(n) != i.parse().ok())
                    {
                        continue;
                    }
                    let password = node["is_password"] == true;
                    let label = if password {
                        String::new()
                    } else {
                        ["label", "name", "title", "text", "accessible_name"]
                            .iter()
                            .filter_map(|k| node[*k].as_str())
                            .collect::<Vec<_>>()
                            .join(" ")
                    };
                    let role = node["role"].as_str().unwrap_or_default().to_owned();
                    if let Some((_, old)) = entries.iter_mut().find(|(k, _)| k == token) {
                        // A reused token must never redirect an outstanding approval.
                        if (
                            old.pid,
                            old.window_id,
                            &old.role,
                            &old.label,
                            old.is_password,
                        ) != (pid, window_id, &role, &label, password)
                        {
                            old.pid = 0
                        }
                        continue;
                    }
                    if entries.len() == 512 {
                        entries.pop_front();
                    }
                    entries.push_back((
                        token.into(),
                        Target {
                            pid,
                            window_id,
                            snapshot_id: id.into(),
                            role,
                            label,
                            is_password: password,
                            captured_at: now,
                            foreground: foreground.map(str::to_owned),
                        },
                    ));
                }
                _ => {}
            }
        }
    }
    pub fn resolve_target(&self, token: &str) -> Option<Target> {
        self.entries
            .lock()
            .unwrap()
            .iter()
            .find(|(k, t)| k == token && t.pid != 0 && t.captured_at.elapsed() < self.ttl)
            .map(|(_, t)| t.clone())
    }
    pub fn validate_target_window(
        &self,
        pid: u64,
        window_id: u64,
        steps: &[Value],
        focused_window_id: Option<u64>,
    ) -> Result<(), String> {
        if steps.is_empty() || focused_window_id.is_some_and(|id| id != window_id) {
            return Err("stale_target: window changed or no target".into());
        }
        for s in steps {
            let t = self
                .resolve_target(s["element_token"].as_str().unwrap_or_default())
                .ok_or("stale_target: unknown or expired snapshot")?;
            if t.pid != pid || t.window_id != window_id || t.is_password || t.role.is_empty() {
                return Err("stale_target: identity mismatch or protected control".into());
            }
        }
        Ok(())
    }
}
pub static TARGETS: LazyLock<TargetRegistry> = LazyLock::new(TargetRegistry::default);
pub fn resolve_target(token: &str) -> Option<Target> {
    TARGETS.resolve_target(token)
}
pub fn validate_target_window(
    pid: u64,
    window_id: u64,
    steps: &[Value],
    focused_window_id: Option<u64>,
) -> Result<(), String> {
    TARGETS.validate_target_window(pid, window_id, steps, focused_window_id)
}
