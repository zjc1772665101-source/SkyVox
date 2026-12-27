//! Versioned, reviewed local recipes. Playback cannot run scripts, arbitrary keys or coordinates.
use kalino_base::{
    places,
    protocol::{Action, InteractionMode, Observation, Record},
};
use kalino_desktop::{app_packs, drive::Desktop};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Assertion {
    Selected(String),
    Unselected(String),
    Checked(String),
    Unchecked(String),
    FocusedApp(String),
}
impl Assertion {
    pub fn matches(&self, o: &Observation) -> bool {
        use Assertion::*;
        let name = match self {
            FocusedApp(app) => return !app.is_empty() && o.frontmost.eq_ignore_ascii_case(app),
            Selected(s) | Unselected(s) | Checked(s) | Unchecked(s) => s,
        };
        let mut candidates = o
            .elements
            .iter()
            .filter(|e| !name.is_empty() && e.r#ref == *name);
        let Some(e) = candidates.next() else {
            return false;
        };
        if candidates.next().is_some() {
            return false;
        }
        match self {
            Selected(_) => e.selected,
            Unselected(_) => !e.selected,
            Checked(_) | Unchecked(_) => {
                e.info
                    .get("checked")
                    .and_then(|v| v.as_bool())
                    .or_else(|| match e.value.as_str() {
                        "true" | "1" => Some(true),
                        "false" | "0" => Some(false),
                        _ => None,
                    })
                    == Some(matches!(self, Checked(_)))
            }
            _ => false,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Keys(String),
    Type(String),
    Scroll(i32),
    Observe,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub app: String,
    pub action: Operation,
    pub expect: Option<Assertion>,
    pub wait_for: Option<Assertion>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Workflow {
    pub version: u32,
    pub name: String,
    pub steps: Vec<Step>,
}
pub type Params = BTreeMap<String, String>;
fn expand(s: &str, params: &Params) -> Result<String, String> {
    let mut rest = s;
    let mut out = String::new();
    while let Some((prefix, tail)) = rest.split_once("{{") {
        if prefix.contains("}}") {
            return Err("invalid placeholder".into());
        }
        let (key, next) = tail.split_once("}}").ok_or("unclosed parameter")?;
        if key.is_empty() || !key.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_') {
            return Err("invalid parameter".into());
        }
        out.push_str(prefix);
        out.push_str(
            params
                .get(key)
                .ok_or_else(|| format!("missing parameter {key}"))?,
        );
        rest = next;
    }
    if rest.contains("}}") {
        return Err("invalid placeholder".into());
    }
    out.push_str(rest);
    if out.len() > 4096 || out.chars().any(char::is_control) {
        return Err("invalid text".into());
    }
    Ok(out)
}
impl Workflow {
    pub fn replay_named(
        name: &str,
        params: &Params,
        mode: InteractionMode,
        d: &dyn Desktop,
    ) -> Result<(), String> {
        Self::load(name)?.replay(params, mode, d)
    }
    pub fn from_trace(
        name: &str,
        app: &str,
        trace: &[Record],
        params: &Params,
    ) -> Result<Self, String> {
        let mut steps = vec![];
        for r in trace {
            if r.status != "done" {
                return Err("unsuccessful trace".into());
            }
            let a = &r.action;
            let arg = |k: &str| {
                a.args
                    .get(k)
                    .and_then(|v| v.as_str())
                    .ok_or("missing argument")
            };
            let action = match a.kind.as_str() {
                "keys" => Operation::Keys(arg("combo")?.into()),
                "type" => {
                    let mut text = arg("text")?.to_owned();
                    for (key, value) in params {
                        if !value.is_empty() {
                            text = text.replace(value, &format!("{{{{{key}}}}}"))
                        }
                    }
                    Operation::Type(text)
                }
                "scroll" => Operation::Scroll(
                    a.args
                        .get("amount")
                        .and_then(|v| v.as_i64())
                        .and_then(|n| n.try_into().ok())
                        .ok_or("invalid scroll")?,
                ),
                _ => return Err("unsupported trace action".into()),
            };
            steps.push(Step {
                app: app.into(),
                action,
                expect: None,
                wait_for: None,
            });
        }
        let w = Self {
            version: 1,
            name: name.into(),
            steps,
        };
        w.validate()?;
        Ok(w)
    }
    fn validate(&self) -> Result<(), String> {
        if self.version != 1 || self.name.trim().is_empty() || !(1..=64).contains(&self.steps.len())
        {
            return Err("invalid workflow".into());
        }
        for (i, s) in self.steps.iter().enumerate() {
            let pack =
                app_packs::pack(&s.app).ok_or_else(|| format!("step {}: untrusted app", i + 1))?;
            let valid = match &s.action {
                Operation::Keys(k) => pack.combos.contains(&k.as_str()),
                Operation::Scroll(n) => (1..=30).contains(&n.unsigned_abs()),
                Operation::Type(_) => {
                    matches!(
                        s.app.to_ascii_lowercase().trim_end_matches(".exe"),
                        "notepad" | "记事本"
                    ) || i > 0
                        && self.steps[i - 1].app == s.app
                        && matches!(&self.steps[i-1].action,Operation::Keys(k) if k=="ctrl+f")
                }
                Operation::Observe => true,
            };
            if !valid {
                return Err(format!("step {}: action denied", i + 1));
            }
        }
        Ok(())
    }
    pub fn replace_locator(&mut self, index: usize, new_id: &str) -> Result<(), String> {
        let s = self.steps.get_mut(index).ok_or("step out of range")?;
        let mut changed = false;
        for a in [&mut s.expect, &mut s.wait_for].into_iter().flatten() {
            use Assertion::*;
            if let Selected(id) | Unselected(id) | Checked(id) | Unchecked(id) = a {
                *id = new_id.into();
                changed = true
            }
        }
        if !changed {
            return Err("no locator".into());
        }
        Ok(())
    }
    pub fn save_reviewed(&self) -> Result<(), String> {
        self.validate()?;
        let path = places::data().join("workflows.json");
        let mut all = places::read_private(&path).map_err(|e| e.to_string())?;
        all.as_object_mut()
            .ok_or("invalid store")?
            .insert(self.name.clone(), json!(self));
        places::write_private(&path, &all).map_err(|e| e.to_string())
    }
    pub fn load(name: &str) -> Result<Self, String> {
        let all = places::read_private(&places::data().join("workflows.json"))
            .map_err(|e| e.to_string())?;
        let w: Self = serde_json::from_value(all.get(name).ok_or("unknown workflow")?.clone())
            .map_err(|e| e.to_string())?;
        w.validate()?;
        if w.name != name {
            return Err("workflow name mismatch".into());
        }
        Ok(w)
    }
    pub fn replay(
        &self,
        params: &Params,
        mode: InteractionMode,
        d: &dyn Desktop,
    ) -> Result<(), String> {
        self.validate()?;
        if mode != InteractionMode::Command {
            return Err("workflow requires command mode".into());
        }
        let actions = self
            .steps
            .iter()
            .enumerate()
            .map(|(i, s)| {
                let (kind, args) = match &s.action {
                    Operation::Keys(k) => ("keys", json!({"combo":k})),
                    Operation::Type(t) => (
                        "type",
                        json!({"text":expand(t,params).map_err(|e|format!("step {}: {e}",i+1))?}),
                    ),
                    Operation::Scroll(n) => ("scroll", json!({"amount":n})),
                    Operation::Observe => ("observe", json!({})),
                };
                Ok::<_, String>(Action {
                    kind: kind.into(),
                    args: args.as_object().unwrap().clone(),
                    ..Default::default()
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        // Review all expanded parameters before sending even the first key.
        for action in &actions {
            let step = kalino_base::protocol::Step {
                kind: action.kind.clone(),
                args: action.args.clone(),
                ..Default::default()
            };
            if !kalino_judge::safety::refuse(&step, None, true, kalino_judge::safety::DEFAULT_ASKS).is_empty() {
                return Err("approval_required".into());
            }
        }
        let mut bound = None;
        for (i, (s, mut a)) in self.steps.iter().zip(actions).enumerate() {
            let step = i + 1;
            let fail = |why: &str| format!("step {step}: {why}");
            let (window, app) = d.focused().map_err(|_| fail("focus unavailable"))?;
            if window.is_empty()
                || !s.app.eq_ignore_ascii_case(&app)
                || bound.as_ref().is_some_and(|w| w != &window)
            {
                return Err(fail("focus changed"));
            }
            bound = Some(window.clone());
            a.window = window;
            if a.kind != "observe" {
                let (status, why) = d.execute(&a, false).map_err(|e| fail(&e.to_string()))?;
                if status != "done" {
                    return Err(fail(&format!("{status} {why}")));
                }
            }
            for (condition, wait) in [(&s.expect, false), (&s.wait_for, true)] {
                let Some(condition) = condition else { continue };
                let start = Instant::now();
                loop {
                    let o = d
                        .observe(&format!("workflow-{step}"), start.elapsed().as_secs_f64())
                        .map_err(|e| fail(&e.to_string()))?;
                    if o.focused != a.window {
                        return Err(fail("focus changed"));
                    }
                    if condition.matches(&o) {
                        break;
                    }
                    if !wait || start.elapsed() >= Duration::from_secs(2) {
                        return Err(fail("assertion failed"));
                    }
                    std::thread::sleep(Duration::from_millis(50))
                }
            }
        }
        Ok(())
    }
}
