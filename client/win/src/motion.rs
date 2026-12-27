//! Pure-logic mouse guard policies, fixed-anchor Euclidean deadzone, and agent-action self-trigger suppression.

use crate::lang;

/// Logical pixels (DIP) deadzone in `Relaxed` mode.
pub const RELAXED_DEADZONE: f64 = 10.0;
/// Logical pixels (DIP) deadzone in `Strict` mode (legacy 3 DIP behavior).
pub const STRICT_DEADZONE: f64 = 3.0;
/// Minimum seconds between reported pointer moves.
pub const MOVE_THROTTLE: f64 = 0.03;
/// Brief window after an agent input finishes where stray unmarked `WM_MOUSEMOVE` jitters are ignored.
pub const SELF_ACTION_GRACE: f64 = 0.15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseGuard {
    /// Default: free coexistence — user can freely move and click the mouse without pausing SkyVox;
    /// SkyVox borrows the cursor briefly on click/scroll and returns it immediately.
    /// Only explicit stop (Esc / Stop hotkey / Island stop button) halts execution.
    Coexist,
    /// Ignore all `WM_MOUSEMOVE`; only clicks, wheels, or keys pause/take over.
    ClickOnly,
    /// 10 DIP fixed-anchor Euclidean deadzone; small bumps do not reset waiting.
    Relaxed,
    /// Legacy 3 DIP deadzone behavior.
    Strict,
}

impl Default for MouseGuard {
    fn default() -> Self {
        MouseGuard::Coexist
    }
}

impl MouseGuard {
    pub const ALL: [MouseGuard; 4] = [
        MouseGuard::Coexist,
        MouseGuard::ClickOnly,
        MouseGuard::Relaxed,
        MouseGuard::Strict,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            MouseGuard::Coexist => "coexist",
            MouseGuard::ClickOnly => "click_only",
            MouseGuard::Relaxed => "relaxed",
            MouseGuard::Strict => "strict",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "coexist" | "free" | "shared" => Some(MouseGuard::Coexist),
            "click_only" => Some(MouseGuard::ClickOnly),
            "relaxed" => Some(MouseGuard::Relaxed),
            "strict" => Some(MouseGuard::Strict),
            _ => None,
        }
    }

    pub fn from_str_or_default(s: &str) -> Self {
        Self::parse(s).unwrap_or_default()
    }

    pub fn deadzone_dip(self) -> Option<f64> {
        match self {
            MouseGuard::Coexist => None,
            MouseGuard::ClickOnly => None,
            MouseGuard::Relaxed => Some(RELAXED_DEADZONE),
            MouseGuard::Strict => Some(STRICT_DEADZONE),
        }
    }

    /// Whether physical clicks and targeted scrolls should briefly borrow and immediately restore
    /// the user's cursor while politely yielding to active user drags.
    pub fn borrows_cursor(self) -> bool {
        matches!(self, MouseGuard::Coexist | MouseGuard::ClickOnly)
    }

    /// Compact localized label for 4-segment Control Center pickers.
    pub fn short_label(self) -> String {
        match self {
            MouseGuard::Coexist => {
                if lang::code() == "zh" {
                    "共生".into()
                } else {
                    "Coexist".into()
                }
            }
            MouseGuard::ClickOnly => lang::tr("Click only", &[]),
            MouseGuard::Relaxed => lang::tr("Relaxed", &[]),
            MouseGuard::Strict => lang::tr("Strict", &[]),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MotionOutcome {
    /// Ignored (within deadzone, throttled, in self-action grace window, Coexist, or ClickOnly move).
    Ignore,
    /// Intentional pointer move beyond deadzone (`agent.hand.moved(false)` -> WaitForRest).
    PointerMove,
    /// User click, wheel, or interrupting key (`agent.hand.moved(true)` + generation takeover).
    Takeover,
}

/// Stateful fixed-anchor motion filter shared between the mouse/keyboard hooks and `Input`.
#[derive(Clone, Debug)]
pub struct MotionGuard {
    mode: MouseGuard,
    anchor: Option<(f64, f64)>,
    last_move: f64,
    active_actions: usize,
    active_keyboard_actions: usize,
    suppress_until: f64,
}

impl MotionGuard {
    pub fn new(mode: MouseGuard) -> Self {
        Self {
            mode,
            anchor: None,
            last_move: f64::NEG_INFINITY,
            active_actions: 0,
            active_keyboard_actions: 0,
            suppress_until: f64::NEG_INFINITY,
        }
    }

    pub fn mode(&self) -> MouseGuard {
        self.mode
    }

    pub fn set_mode(&mut self, mode: MouseGuard) {
        self.mode = mode;
    }

    pub fn anchor(&self) -> Option<(f64, f64)> {
        self.anchor
    }

    /// Explicitly sets the reference anchor (e.g. where the agent placed the pointer).
    pub fn set_anchor(&mut self, pos: (f64, f64)) {
        self.anchor = Some(pos);
    }

    /// Marks the start of an agent input action to suppress stray unmarked `WM_MOUSEMOVE` events.
    pub fn begin_action(&mut self, now: f64) {
        self.active_actions += 1;
        self.suppress_until = self.suppress_until.max(now + SELF_ACTION_GRACE);
    }

    /// Marks the end of an agent input action, optionally anchoring the pointer at `pos`.
    pub fn end_action(&mut self, pos: Option<(f64, f64)>, now: f64) {
        self.active_actions = self.active_actions.saturating_sub(1);
        if let Some(p) = pos {
            self.anchor = Some(p);
        }
        self.suppress_until = self.suppress_until.max(now + SELF_ACTION_GRACE);
    }

    /// Marks that the agent is actively injecting keyboard text or key combos into the focused window.
    pub fn begin_keyboard_action(&mut self) {
        self.active_keyboard_actions += 1;
    }

    /// Marks the end of an active agent keyboard injection.
    pub fn end_keyboard_action(&mut self) {
        self.active_keyboard_actions = self.active_keyboard_actions.saturating_sub(1);
    }

    pub fn keyboard_active(&self) -> bool {
        self.active_keyboard_actions > 0
    }

    pub fn in_grace(&self, now: f64) -> bool {
        self.active_actions > 0 || now < self.suppress_until
    }

    /// Evaluates a `WM_MOUSEMOVE` at logical coordinates `pos` and monotonic timestamp `now`.
    pub fn on_move(&mut self, pos: (f64, f64), now: f64) -> MotionOutcome {
        let Some(deadzone) = self.mode.deadzone_dip() else {
            if self.anchor.is_none() {
                self.anchor = Some(pos);
            }
            return MotionOutcome::Ignore;
        };
        if self.in_grace(now) {
            return MotionOutcome::Ignore;
        }
        let Some(anchor) = self.anchor else {
            // Establish the initial reference point without firing a false positive.
            self.anchor = Some(pos);
            return MotionOutcome::Ignore;
        };
        let dist = (pos.0 - anchor.0).hypot(pos.1 - anchor.1);
        if dist <= deadzone {
            // Keep the anchor fixed so repeated small bumps never drift it or reset waits.
            return MotionOutcome::Ignore;
        }
        if now - self.last_move < MOVE_THROTTLE {
            // Throttled: do not move the anchor yet so displacement is not lost.
            return MotionOutcome::Ignore;
        }
        self.anchor = Some(pos);
        self.last_move = now;
        MotionOutcome::PointerMove
    }

    /// Evaluates a user mouse button press or wheel event.
    /// In `Coexist` mode, user clicks/wheels are ignored so the user can freely browse/click elsewhere.
    /// In all other modes, presses never get suppressed by `ClickOnly` or grace windows.
    pub fn on_press(&mut self, pos: Option<(f64, f64)>, now: f64) -> MotionOutcome {
        if let Some(p) = pos {
            self.anchor = Some(p);
        }
        self.last_move = now;
        if self.mode == MouseGuard::Coexist {
            return MotionOutcome::Ignore;
        }
        MotionOutcome::Takeover
    }

    /// Evaluates a non-hotkey user key press (excluding solo modifiers).
    /// `Esc` always returns `MotionOutcome::Takeover` in every mode.
    /// In `Coexist` mode, ordinary typing only yields `Takeover` while SkyVox is actively sending
    /// keyboard input (`active_keyboard_actions > 0`), so typing in another window never aborts tasks.
    pub fn on_key(&mut self, is_escape: bool, _now: f64) -> MotionOutcome {
        if is_escape {
            return MotionOutcome::Takeover;
        }
        if self.mode == MouseGuard::Coexist && self.active_keyboard_actions == 0 {
            return MotionOutcome::Ignore;
        }
        MotionOutcome::Takeover
    }
}
