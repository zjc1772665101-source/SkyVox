//! What the agent needs from a desktop: a platform adapter or a stand-in.

use crate::action::Action;
use crate::frame::{Frame, Region};
use crate::geometry::CloseupCrop;
use crate::picture::Format;
use crate::rest::Redraws;
use crate::wire::{unable, Error, Json};
use serde_json::{json, Value};
use std::sync::Arc;
use std::time::Duration;

/// Optional scroll container telemetry attached to `POST /run` scroll responses.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollInfo {
    pub scrollable: bool,
    pub before: f64,
    pub after: f64,
    pub at_top: bool,
    pub at_bottom: bool,
}

impl ScrollInfo {
    pub fn to_json(&self) -> Value {
        json!({
            "scrollable": self.scrollable,
            "before": self.before,
            "after": self.after,
            "at_top": self.at_top,
            "at_bottom": self.at_bottom,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        Some(Self {
            scrollable: obj.get("scrollable")?.as_bool()?,
            before: obj.get("before")?.as_f64()?,
            after: obj.get("after")?.as_f64()?,
            at_top: obj.get("at_top")?.as_bool()?,
            at_bottom: obj.get("at_bottom")?.as_bool()?,
        })
    }
}

/// Live window identity snapshot checked against [`SingleWindowScope`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LiveWindowState {
    pub hwnd: u64,
    pub pid: u32,
    pub pid_created_at: u64,
    pub generation: u64,
    pub alive: bool,
    pub foreground: bool,
}

/// Reason why a [`SingleWindowScope`] authorization has become invalid.
///
/// Any invalidation must halt scoped execution immediately — never silently fall back to fullscreen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScopeInvalidReason {
    EmptyScope,
    WindowDestroyed,
    NotForeground,
    HwndMismatch,
    PidMismatch,
    PidReused,
    GenerationMismatch,
}

/// Single-window authorization metadata bound to one exact window handle, process lifetime,
/// and observation generation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SingleWindowScope {
    pub hwnd: u64,
    pub pid: u32,
    pub pid_created_at: u64,
    pub generation: u64,
}

impl SingleWindowScope {
    pub const fn new(hwnd: u64, pid: u32, pid_created_at: u64, generation: u64) -> Self {
        Self {
            hwnd,
            pid,
            pid_created_at,
            generation,
        }
    }

    /// Strict validation against the live window state.
    ///
    /// Returns `Err(...)` immediately if the window was destroyed, lost foreground focus,
    /// its PID was reused, or the generation changed. Never falls back to fullscreen.
    pub fn validate_against(&self, live: &LiveWindowState) -> Result<(), ScopeInvalidReason> {
        if self.hwnd == 0 || self.pid == 0 {
            return Err(ScopeInvalidReason::EmptyScope);
        }
        if !live.alive {
            return Err(ScopeInvalidReason::WindowDestroyed);
        }
        if !live.foreground {
            return Err(ScopeInvalidReason::NotForeground);
        }
        if live.hwnd != self.hwnd {
            return Err(ScopeInvalidReason::HwndMismatch);
        }
        if live.pid != self.pid {
            return Err(ScopeInvalidReason::PidMismatch);
        }
        if live.pid_created_at != self.pid_created_at {
            return Err(ScopeInvalidReason::PidReused);
        }
        if live.generation != self.generation {
            return Err(ScopeInvalidReason::GenerationMismatch);
        }
        Ok(())
    }

    /// Boolean validation check against a live window snapshot.
    #[inline]
    pub fn is_valid_against(&self, live: &LiveWindowState) -> bool {
        self.validate_against(live).is_ok()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "hwnd": self.hwnd,
            "pid": self.pid,
            "pid_created_at": self.pid_created_at,
            "generation": self.generation,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        Some(Self {
            hwnd: obj.get("hwnd")?.as_u64()?,
            pid: obj.get("pid")?.as_u64()?.try_into().ok()?,
            pid_created_at: obj.get("pid_created_at")?.as_u64()?,
            generation: obj.get("generation")?.as_u64()?,
        })
    }
}

pub trait Desktop: Send + Sync {
    /// Platforms with an input monitor invalidate actions on takeover until a fresh observation.
    fn generation(&self) -> u64 { 0 }
    fn observed(&self, _generation: u64) {}
    fn check_input(&self, _generation: u64) -> Result<(), Error> { Ok(()) }
    /// Whether near() and element_at() read this desktop's controls (GET /near and /element are listed only then).
    fn reads_controls(&self) -> bool { false }
    /// GET /near's answer (controls::BUDGET, controls::PARTIAL): what bears a name within `reach` of (x, y), read for
    /// no longer than `budget` (without one, as 0.2.0 read it); the window with the keyboard's focus, whole, with its
    /// app's open menus and popups, where the reach covers the screen (controls::covers).
    fn near(&self, _x: i32, _y: i32, _reach: i32, _budget: Option<Duration>) -> Option<Value> { None }
    fn element_at(&self, _x: i32, _y: i32) -> Option<Value> { None }

    /// The screen's redraws; None when the desktop cannot report them (then settling looks every rest::POLL).
    fn redraws(&self) -> Option<Arc<Redraws>>;
    /// The strip along an edge of the screen whose changes are not the screen moving (Redraws::set_quiet), as it is now.
    fn quiet(&self) -> Option<Region> { None }
    /// The screen now, without the pointer.
    fn grab(&self) -> Result<Frame, Error>;

    /// Mark observations as transient on the wire, including tiled and pushed frames.
    fn no_shots(&self) -> bool { false }
    /// Run one action. Never a seq or a wait: the agent runs those itself.
    fn perform(&self, action: &Action) -> Result<(), Error>;
    /// A frame as the host sees it: one pixel a logical unit, the pointer drawn in where it is, shrunk to `width`
    /// pixels wide when that is narrower.
    fn composed(&self, frame: &Frame, width: usize) -> Result<Frame, Error>;
    /// A picture written as JPEG or PNG.
    fn encode(&self, picture: &Frame, format: Format) -> Result<Vec<u8>, Error>;
    /// The windows front to back: [{"id", "app", "title", "x", "y", "w", "h", "pid"}], in logical units.
    fn windows(&self) -> Vec<Value>;
    /// Resolve one explicitly named window under the current scope. No activation.
    fn background_window(&self, _name: &str) -> Option<Value> { None }
    /// The focused window's id ("" when no window has the focus) and its app's name.
    fn focus(&self) -> (String, String);
    /// The focused window's controls: [{"ref", "role", "label", "value", "frame", "actions", "selected"}].
    fn elements(&self) -> Vec<Value>;
    /// The screen's size in logical units (the space actions are in) and how many pixels make one.
    fn screen(&self) -> (f64, f64, f64);
    /// What the desktop can and may do, for /health.
    fn health(&self) -> Json;
    /// The overlay: {"status", "label", "ring": [x, y], "box": [x, y, w, h]}, or {} to clear it; {"caption"} the
    /// subtitle; {"chat": {...}} a line of the conversation.
    fn show(&self, what: &Json);

    /// The microphone reported the start of an utterance.
    fn speech_started(&self) {}
    /// Open a web page in the user's browser (a sign-in); whether it went.
    fn open(&self, url: &str) -> bool;
    /// Whether there is a microphone to stream.
    fn has_microphone(&self) -> bool;
    /// The microphone as 16 kHz mono 16-bit little-endian samples, handed over in about 0.1 s pieces until `take`
    /// answers false.
    fn microphone(&self, take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error>;
    /// Whether playing() can record what the computer plays (GET /mic?played=1 gives it beside the microphone).
    fn has_playing(&self) -> bool { false }
    /// What the computer plays, all of it together before it reaches the speakers, in samples like the microphone's
    /// but pieces of about 0.02 s (duplex::CUSHION covers one that comes late); silence while nothing plays. It ends
    /// when `take` answers false, or when it cannot go on (the output went away): then it is started again.
    fn playing(&self, _take: &mut dyn FnMut(&[u8]) -> bool) -> Result<(), Error> {
        unable("what the computer plays cannot be recorded here")
    }
    /// Whether `microphone_timed` and `playing_timed` attach timestamps from a shared monotonic clock (seconds).
    fn has_timed_audio(&self) -> bool { false }
    /// Microphone stream with optional capture timestamp (seconds of sample 0 on the shared clock).
    fn microphone_timed(&self, take: &mut dyn FnMut(Option<f64>, &[u8]) -> bool) -> Result<(), Error> {
        self.microphone(&mut |piece| take(None, piece))
    }
    /// Loopback render stream with optional timestamp (seconds of sample 0 on the shared clock).
    fn playing_timed(&self, take: &mut dyn FnMut(Option<f64>, &[u8]) -> bool) -> Result<(), Error> {
        self.playing(&mut |piece| take(None, piece))
    }
    /// Optional scroll telemetry after performing a scroll action. Default returns `None` for backwards compatibility.
    fn scroll_info(&self, _action: &Action) -> Option<ScrollInfo> { None }
    /// Whether this desktop implements `GET /closeup?x=..&y=..&w=..&h=..`.
    fn supports_closeup(&self) -> bool { false }
    /// Lossless native-pixel close-up crop for logical region `(x, y, w, h)`. Default returns `Ok(None)` (501).
    fn closeup(&self, _x: f64, _y: f64, _w: f64, _h: f64) -> Result<Option<CloseupCrop>, Error> { Ok(None) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_window_scope_rejects_destroyed_reused_switched_or_empty() {
        let scope = SingleWindowScope::new(0x1234, 4200, 1_700_000_001, 9);
        let ok = LiveWindowState {
            hwnd: 0x1234,
            pid: 4200,
            pid_created_at: 1_700_000_001,
            generation: 9,
            alive: true,
            foreground: true,
        };
        assert!(scope.is_valid_against(&ok));

        assert_eq!(
            scope.validate_against(&LiveWindowState { alive: false, ..ok }),
            Err(ScopeInvalidReason::WindowDestroyed)
        );
        assert_eq!(
            scope.validate_against(&LiveWindowState { foreground: false, ..ok }),
            Err(ScopeInvalidReason::NotForeground)
        );
        assert_eq!(
            scope.validate_against(&LiveWindowState { hwnd: 0x9999, ..ok }),
            Err(ScopeInvalidReason::HwndMismatch)
        );
        assert_eq!(
            scope.validate_against(&LiveWindowState { pid: 4201, ..ok }),
            Err(ScopeInvalidReason::PidMismatch)
        );
        assert_eq!(
            scope.validate_against(&LiveWindowState { pid_created_at: 1_700_000_999, ..ok }),
            Err(ScopeInvalidReason::PidReused)
        );
        assert_eq!(
            scope.validate_against(&LiveWindowState { generation: 10, ..ok }),
            Err(ScopeInvalidReason::GenerationMismatch)
        );

        let empty = SingleWindowScope::new(0, 4200, 1, 1);
        assert_eq!(empty.validate_against(&ok), Err(ScopeInvalidReason::EmptyScope));

        let parsed = SingleWindowScope::from_json(&scope.to_json()).unwrap();
        assert_eq!(parsed, scope);
    }

    #[test]
    fn scroll_info_json_roundtrip() {
        let info = ScrollInfo {
            scrollable: true,
            before: 0.25,
            after: 0.6,
            at_top: false,
            at_bottom: false,
        };
        assert_eq!(ScrollInfo::from_json(&info.to_json()), Some(info));
    }
}
