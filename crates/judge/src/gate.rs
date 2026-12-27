//! The executor gate and Single Write Commit Point: the last check before an action touches the screen.
//!
//! It sits on the desktop's side, next to the executor, so stopping never waits on the core. Esc and the pause button
//! flip it locally, and nothing the core sent before it saw that control can lift it again: Esc holds every action
//! back until the core answers, and by then whatever the stopped request had sent is out of date. A dropped bridge
//! revokes it; on reconnect the desktop mints a new lease, which voids everything sent under the old one.
//!
//! Single Write Commit Point invariants:
//! * Only `ActionResultState::NotSent` may switch channel and re-enter the gate.
//! * Once a step reaches `AcceptedPending` or `Unknown` (possibly delivered to a third-party app),
//!   automatic retry or silent fallback write is strictly forbidden.
//! * Each `(session, lease, version, action_id)` may be claimed for write dispatch at most once.

use kalino_base::protocol::{window_at, window_bound, Action, ActionResultState, Gate, InteractionMode, Window};
use serde_json::Value;
use std::collections::HashMap;

pub fn mode_allows(mode: InteractionMode, kind: &str) -> bool {
    use InteractionMode::*;
    match mode {
        Command => true,
        Dictation => kind == "type",
        Guide => matches!(
            kind,
            "observe"
                | "wait"
                | "show"
                | "guide_annotate"
                | "cua_inspect"
                | "cua_browser"
                | "mcp_list"
        ),
    }
}

/// Only an explicit `NotSent` receipt permits trying an alternate channel (which must re-enter the
/// safety gate). Once a write is `AcceptedPending`, `Unknown`, `Verified`, or `Failed`, silent
/// retry or fallback write is strictly forbidden.
pub fn may_retry_or_fallback(state: ActionResultState) -> bool {
    matches!(state, ActionResultState::NotSent)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GateState {
    pub session: String,
    pub lease: i64,
    pub version: i64,
    /// local controls so far (Esc, pause, resume)
    pub controls: i64,
    pub paused: bool,
    pub cancelled: bool,
    /// the link to the core dropped; a new lease clears it
    pub revoked: bool,
}

impl Default for GateState {
    fn default() -> GateState {
        GateState {
            session: String::new(),
            lease: 0,
            version: -1,
            controls: 0,
            paused: false,
            cancelled: false,
            revoked: false,
        }
    }
}

impl GateState {
    /// Apply a gate message from the core; whether it took effect.
    pub fn update(&mut self, g: &Gate) -> bool {
        if g.lease != self.lease || g.controls < self.controls {
            return false;
        }
        if g.session == self.session && g.version < self.version {
            return false;
        }
        (self.session, self.version) = (g.session.clone(), g.version);
        (self.paused, self.cancelled) = (g.paused, g.cancelled);
        true
    }

    /// A local control, applied here at once and then reported to the core.
    pub fn control(&mut self, kind: &str) -> i64 {
        self.controls += 1;
        match kind {
            "cancel" => self.cancelled = true,
            "pause" | "stop" | "halt" => self.paused = true,
            _ => {}
        }
        self.controls
    }

    pub fn revoke(&mut self) {
        self.revoked = true;
    }

    pub fn reconnect(&mut self) -> i64 {
        self.lease += 1;
        self.revoked = false;
        self.lease
    }

    /// Whether a delayed planning reply or status receipt still belongs to the active, uncancelled
    /// intent version. Late results from cancelled/revoked/old versions may only update historical
    /// logs and must never revive a task or trigger a new write.
    pub fn accepts_late_result(&self, session: &str, lease: i64, version: i64) -> bool {
        !self.revoked
            && !self.cancelled
            && !self.paused
            && self.lease == lease
            && self.session == session
            && self.version == version
    }
}

/// Why the gate refuses an action, in the order it checks.
pub const REASONS: &[&str] = &[
    "revoked",
    "old_lease",
    "cancelled",
    "paused",
    "wrong_session",
    "stale_version",
    "expired",
    "window_changed",
];

/// "" if the action may start now, otherwise why it may not. `started`: a later step of a batch whose first has run:
/// the batch's own steps move the focus (Spotlight after cmd+space) and take their time, so the gate's own state holds
/// it back (a stop, a pause, new words; the user's hand pauses the gate), and a click another window in front: its
/// point is from the picture the batch was planned on, and would land in what came up. A window that picture showed
/// (`shown`, its windows front to back) did not come up: a click goes where the one in front is one of them and it
/// lands in the window the picture showed at its point (lands_as_shown), as after a click of the batch into another
/// window, which brings it forward (a calculator beside the page it fills in, 12-24).
pub fn admit(
    state: &GateState,
    action: &Action,
    now: f64,
    focused_window: &str,
    started: bool,
    shown: &[Window],
) -> &'static str {
    if state.revoked {
        return "revoked";
    }
    if action.lease != state.lease {
        return "old_lease";
    }
    if state.cancelled {
        return "cancelled";
    }
    if state.paused {
        return "paused";
    }
    if action.session != state.session {
        return "wrong_session";
    }
    if action.version != state.version {
        return "stale_version";
    }
    if !started && now > action.expires_at.f() {
        return "expired";
    }
    let aimed = if started {
        action.kind == "click"
    } else {
        window_bound(&action.kind, &action.args)
    };
    if aimed
        && action.window != focused_window
        && !(started && lands_as_shown(action, focused_window, shown))
    {
        return "window_changed";
    }
    ""
}

/// Mode-aware wrapper around [`admit`].
pub fn admit_in_mode(
    mode: InteractionMode,
    state: &GateState,
    action: &Action,
    now: f64,
    focused_window: &str,
    started: bool,
    shown: &[Window],
) -> &'static str {
    if !mode_allows(mode, &action.kind) {
        return "interaction_mode_read_only";
    }
    admit(state, action, now, focused_window, started, shown)
}

/// At-Most-Once Single Write Commit Point guard.
///
/// Tracks claimed `(session, lease, version, step_id)` keys so no action step can be dispatched
/// twice, and enforces that only explicit `NotSent` outcomes may switch channel and re-enter the
/// safety gate.
#[derive(Clone, Debug, Default)]
pub struct WriteCommitGuard {
    records: HashMap<(String, i64, i64, String), ActionResultState>,
}

const MAX_COMMIT_RECORDS: usize = 2048;

impl WriteCommitGuard {
    pub fn new() -> Self {
        Self::default()
    }

    fn key_for(action: &Action) -> (String, i64, i64, String) {
        (
            action.session.clone(),
            action.lease,
            action.version,
            action.action_id.clone(),
        )
    }

    /// Atomically checks interaction mode, executor gate, and At-Most-Once claim state.
    ///
    /// On `Ok(())`, the step is immediately locked as `AcceptedPending` until the caller reports
    /// a definitive `NotSent` or terminal outcome via [`Self::record_outcome`].
    pub fn claim_write(
        &mut self,
        mode: InteractionMode,
        state: &GateState,
        action: &Action,
        now: f64,
        focused_window: &str,
        started: bool,
        shown: &[Window],
    ) -> Result<(), &'static str> {
        let why = admit_in_mode(mode, state, action, now, focused_window, started, shown);
        if !why.is_empty() {
            return Err(why);
        }
        if !action.action_id.is_empty() {
            let key = Self::key_for(action);
            if let Some(&prev) = self.records.get(&key) {
                if !may_retry_or_fallback(prev) {
                    return Err("already_dispatched");
                }
            }
            if self.records.len() >= MAX_COMMIT_RECORDS {
                // Keep current lease/version entries while pruning stale older entries.
                self.records
                    .retain(|(_, lease, version, _), _| *lease == state.lease && *version == state.version);
            }
            self.records.insert(key, ActionResultState::AcceptedPending);
        }
        Ok(())
    }

    /// Records the final observed receipt state for a claimed step.
    /// Once marked `AcceptedPending`, `Unknown`, `Verified`, or `Failed`, the step cannot be
    /// re-claimed or fall back to another channel.
    pub fn record_outcome(&mut self, action: &Action, state: ActionResultState) {
        if action.action_id.is_empty() {
            return;
        }
        self.records.insert(Self::key_for(action), state);
    }

    /// Returns whether the step is allowed to try an alternate channel (must still re-enter the gate).
    pub fn can_fallback(&self, action: &Action) -> bool {
        if action.action_id.is_empty() {
            return true;
        }
        self.records
            .get(&Self::key_for(action))
            .copied()
            .is_none_or(may_retry_or_fallback)
    }

    /// Returns the recorded state for an action step, if any.
    pub fn state_of(&self, action: &Action) -> Option<ActionResultState> {
        self.records.get(&Self::key_for(action)).copied()
    }
}

/// Whether a click lands in the window that `shown` (a picture's windows, front to back) showed at its point, the window
/// `focused` in front: it is one of them, and holds the point only where it was the one the picture showed there (the
/// others keep their order behind it). A click that gives no point does not.
pub fn lands_as_shown(action: &Action, focused: &str, shown: &[Window]) -> bool {
    let at = |k: &str| action.args.get(k).and_then(Value::as_f64);
    let (Some(x), Some(y)) = (at("x"), at("y")) else {
        return false;
    };
    let Some(front) = shown.iter().find(|w| !focused.is_empty() && w.id == focused) else {
        return false;
    };
    !front.frame.contains(x, y) || window_at(shown, x, y).is_some_and(|w| w.id == front.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample_gate() -> GateState {
        GateState {
            session: "s1".into(),
            lease: 1,
            version: 3,
            controls: 0,
            paused: false,
            cancelled: false,
            revoked: false,
        }
    }

    fn sample_action(id: &str) -> Action {
        Action {
            action_id: id.into(),
            session: "s1".into(),
            lease: 1,
            version: 3,
            window: "win-1".into(),
            kind: "click".into(),
            args: json!({"x": 100, "y": 200}).as_object().unwrap().clone(),
            expires_at: 50.0.into(),
            ..Action::default()
        }
    }

    #[test]
    fn only_not_sent_allows_retry_or_fallback() {
        assert!(may_retry_or_fallback(ActionResultState::NotSent));
        assert!(!may_retry_or_fallback(ActionResultState::AcceptedPending));
        assert!(!may_retry_or_fallback(ActionResultState::Unknown));
        assert!(!may_retry_or_fallback(ActionResultState::Verified));
        assert!(!may_retry_or_fallback(ActionResultState::Failed));
    }

    #[test]
    fn write_commit_guard_enforces_at_most_once_and_blocks_retry_after_unknown() {
        let gate = sample_gate();
        let act = sample_action("a1");
        let mut guard = WriteCommitGuard::new();

        // First claim succeeds and locks the step as AcceptedPending.
        assert_eq!(
            guard.claim_write(InteractionMode::Command, &gate, &act, 1.0, "win-1", false, &[]),
            Ok(())
        );
        // Second claim for the same step MUST be rejected (At-Most-Once).
        assert_eq!(
            guard.claim_write(InteractionMode::Command, &gate, &act, 1.1, "win-1", false, &[]),
            Err("already_dispatched")
        );
        assert!(!guard.can_fallback(&act));

        // Recording Unknown keeps the step sealed against any fallback or retry.
        guard.record_outcome(&act, ActionResultState::Unknown);
        assert!(!guard.can_fallback(&act));
        assert_eq!(
            guard.claim_write(InteractionMode::Command, &gate, &act, 1.2, "win-1", false, &[]),
            Err("already_dispatched")
        );

        // Recording explicit NotSent on a separate step allows switching channel & re-entering gate.
        let act2 = sample_action("a2");
        assert_eq!(
            guard.claim_write(InteractionMode::Command, &gate, &act2, 1.3, "win-1", false, &[]),
            Ok(())
        );
        guard.record_outcome(&act2, ActionResultState::NotSent);
        assert!(guard.can_fallback(&act2));
        // Re-entry still checks the gate (window change must block!).
        assert_eq!(
            guard.claim_write(InteractionMode::Command, &gate, &act2, 1.4, "win-2", false, &[]),
            Err("window_changed")
        );
        assert_eq!(
            guard.claim_write(InteractionMode::Command, &gate, &act2, 1.4, "win-1", false, &[]),
            Ok(())
        );
    }

    #[test]
    fn cancel_and_revoke_block_late_revival() {
        let mut gate = sample_gate();
        assert!(gate.accepts_late_result("s1", 1, 3));
        gate.control("cancel");
        assert!(!gate.accepts_late_result("s1", 1, 3));
        assert_eq!(
            admit(&gate, &sample_action("a3"), 1.0, "win-1", false, &[]),
            "cancelled"
        );

        let mut gate2 = sample_gate();
        gate2.revoke();
        assert!(!gate2.accepts_late_result("s1", 1, 3));
        let new_lease = gate2.reconnect();
        assert_eq!(new_lease, 2);
        assert!(!gate2.accepts_late_result("s1", 1, 3));
    }
}
