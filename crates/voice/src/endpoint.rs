//! Open microphone: has the user finished? A judge hears the audio as it
//! is recorded, WINDOW samples (160 ms) at a time, and is asked of every window whether someone is speaking. Once a
//! pause has lasted `need` windows it is also asked, of all the audio so far, whether the speaker has finished their
//! turn; the turn ends when it says so (THETA), or after HOLD quiet windows whatever it says.

use crate::mel::SR;
use std::time::Instant;

pub const WINDOW: usize = 2560;      // samples: 160 ms
pub const QUIET: f64 = 0.35;         // a window whose speech probability is below this is silence
pub const LULL: usize = 2;           // quiet windows that make a lull (0.32 s): the user may have finished (turns)
pub const NEED: usize = 3;           // quiet windows before asking whether the turn is over (0.48 s)
pub const THETA: f64 = 0.5;
pub const HOLD: usize = 8;           // 1.28 s hard limit when Smart Turn remains uncertain
pub const EARLY_NEED: usize = 2;     // quiet windows (0.32 s) allowed for closed deterministic short commands
pub const DANGLING_HOLD_BONUS: usize = 4; // extra quiet windows (+0.64 s) when trailing Chinese conjunction is open
pub const DICTATION_HOLD_BONUS: usize = 4; // extra quiet windows (+0.64 s) in long dictation mode

/// Operating mode of the endpointer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndpointMode {
    /// Open-mic command mode: standard Smart Turn silence windows, optional early commit for closed commands.
    OpenMicCommand,
    /// Open-mic long dictation mode: early commit disabled and HOLD relaxed to avoid cutting off pauses.
    OpenMicDictation,
    /// Push-to-talk mode: never auto-commits on silence (allows mid-sentence pauses/corrections);
    /// commits immediately upon `force_finish()` / `release_commit()`.
    PushToTalk,
}

impl Default for EndpointMode {
    fn default() -> Self {
        Self::OpenMicCommand
    }
}

/// Mode-aware silence and early-commit configuration for [`Endpointer`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EndpointConfig {
    pub mode: EndpointMode,
    pub need: usize,
    pub theta: f64,
    pub hold: usize,
    pub early_need: usize,
    pub dangling_hold_bonus: usize,
    pub dictation_hold_bonus: usize,
}

impl EndpointConfig {
    pub const fn open_mic(need: usize, theta: f64, hold: usize) -> Self {
        Self {
            mode: EndpointMode::OpenMicCommand,
            need,
            theta,
            hold,
            early_need: EARLY_NEED,
            dangling_hold_bonus: DANGLING_HOLD_BONUS,
            dictation_hold_bonus: DICTATION_HOLD_BONUS,
        }
    }

    pub const fn dictation(need: usize, theta: f64, hold: usize) -> Self {
        Self {
            mode: EndpointMode::OpenMicDictation,
            need,
            theta,
            hold,
            early_need: need,
            dangling_hold_bonus: DANGLING_HOLD_BONUS,
            dictation_hold_bonus: DICTATION_HOLD_BONUS,
        }
    }

    pub const fn push_to_talk() -> Self {
        Self {
            mode: EndpointMode::PushToTalk,
            need: NEED,
            theta: THETA,
            hold: HOLD,
            early_need: EARLY_NEED,
            dangling_hold_bonus: DANGLING_HOLD_BONUS,
            dictation_hold_bonus: DICTATION_HOLD_BONUS,
        }
    }
}

/// Streaming/fast-command hint supplied to [`Endpointer`] to decouple early commit from silence guessing.
///
/// - When `is_deterministic_command` is true and `partial_text` has no trailing dangling Chinese conjunction,
///   open-mic command mode may commit after `early_need` quiet windows instead of waiting for full `need`/`hold`.
/// - When `partial_text` ends with a dangling conjunction (e.g. "然后", "但是", "那个", "把", "如果"),
///   early commit is suppressed and `hold` is automatically relaxed so the speaker is never cut off mid-thought.
#[derive(Clone, Debug, PartialEq)]
pub struct EarlyCommitHint {
    pub partial_text: String,
    pub is_deterministic_command: bool,
    pub confidence: f32,
}

impl EarlyCommitHint {
    pub fn deterministic_command(text: impl Into<String>) -> Self {
        Self {
            partial_text: text.into(),
            is_deterministic_command: true,
            confidence: 1.0,
        }
    }

    pub fn partial(text: impl Into<String>) -> Self {
        Self {
            partial_text: text.into(),
            is_deterministic_command: false,
            confidence: 1.0,
        }
    }

    /// Whether the partial transcript ends with an unfinished Chinese conjunction or particle.
    pub fn has_dangling_conjunction(&self) -> bool {
        has_dangling_conjunction(&self.partial_text)
    }

    /// Whether this hint permits an early commit in open-mic command mode.
    pub fn allows_early_commit(&self) -> bool {
        self.is_deterministic_command
            && self.confidence.is_finite()
            && self.confidence >= 0.5
            && !self.partial_text.trim().is_empty()
            && !self.has_dangling_conjunction()
    }
}

/// Returns `true` when `text` ends with a dangling Chinese conjunction or open lead-in word
/// ("然后", "但是", "那个", "把", "如果", etc.), indicating the speaker is likely continuing.
pub fn has_dangling_conjunction(text: &str) -> bool {
    let trimmed = text.trim().trim_end_matches(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '…' | '.' | ',' | '，' | '、' | ';' | '；' | ':' | '：' | '—' | '-' | '~'
            )
    });
    if trimmed.is_empty() {
        return false;
    }

    const MULTI_CHAR_DANGLING: &[&str] = &[
        "然后", "但是", "那个", "如果", "如果说", "而且", "不过", "所以", "因为", "或者",
        "并且", "接着", "另外", "要是", "只要", "虽然", "就是说", "就是", "比如说", "比如",
        "还有", "以及", "关于", "对于", "帮我把", "先把", "把这个",
    ];
    if MULTI_CHAR_DANGLING.iter().any(|suffix| trimmed.ends_with(suffix)) {
        return true;
    }

    // Handle standalone trailing "把" without falsely flagging closed nouns like "拖把"/"扫把"/"门把".
    if trimmed.ends_with('把') {
        const CLOSED_BA_NOUNS: &[&str] = &["拖把", "扫把", "门把", "车把", "手把", "火把", "一把"];
        if !CLOSED_BA_NOUNS.iter().any(|noun| trimmed.ends_with(noun)) {
            return true;
        }
    }

    false
}

/// Answers the endpointer's two questions.
pub trait Judge {
    /// The probability that someone is speaking in this window (16-bit little-endian samples).
    fn speech(&mut self, window: &[u8]) -> Result<f64, String>;
    /// The probability that the speaker has finished their turn, from all the audio so far.
    fn done(&mut self, audio: &[u8]) -> Result<f64, String>;
}

impl<J: Judge + ?Sized> Judge for Box<J> {
    fn speech(&mut self, window: &[u8]) -> Result<f64, String> {
        (**self).speech(window)
    }
    fn done(&mut self, audio: &[u8]) -> Result<f64, String> {
        (**self).done(audio)
    }
}

/// One window as the endpointer judged it: its end (s), its speech, whether the turn was over (when asked), and how
/// long the judge took (ms).
#[derive(Clone, Debug)]
pub struct Window {
    pub t: f64,
    pub speech: f64,
    pub done: Option<f64>,
    pub ms: f64,
}

impl Window {
    /// As a record keeps it, rounded as Python's endpointer rounds it: its end to the millisecond, the probabilities to
    /// four places, the judge's time to a tenth of a millisecond.
    pub fn as_json(&self) -> serde_json::Value {
        let round = |x: f64, places: i32| {
            let k = 10f64.powi(places);
            (x * k).round() / k
        };
        serde_json::json!({"t": round(self.t, 3), "speech": round(self.speech, 4), "done": self.done.map(|d| round(d, 4)),
                           "ms": round(self.ms, 1)})
    }
}

/// Feed it the audio as it is recorded; it says when the turn is over, and keeps a log of every window.
pub struct Endpointer<J: Judge> {
    pub judge: J,
    config: EndpointConfig,
    hint: Option<EarlyCommitHint>,
    audio: Vec<u8>,
    done_to: usize,                  // bytes already judged, a whole number of windows (or tail-flushed)
    run: usize,
    armed: bool,
    pub log: Vec<Window>,
}

impl<J: Judge> Endpointer<J> {
    pub fn new(judge: J, need: usize, theta: f64, hold: usize) -> Self {
        Self::with_config(judge, EndpointConfig::open_mic(need, theta, hold))
    }

    pub fn with_config(judge: J, config: EndpointConfig) -> Self {
        Endpointer {
            judge,
            config,
            hint: None,
            audio: Vec::new(),
            done_to: 0,
            run: 0,
            armed: false,
            log: Vec::new(),
        }
    }

    pub fn config(&self) -> EndpointConfig {
        self.config
    }

    pub fn set_config(&mut self, config: EndpointConfig) {
        self.config = config;
    }

    pub fn mode(&self) -> EndpointMode {
        self.config.mode
    }

    pub fn set_mode(&mut self, mode: EndpointMode) {
        self.config.mode = mode;
    }

    /// Update the streaming/fast-command hint for open-mic endpoint decisions.
    pub fn set_early_commit_hint(&mut self, hint: Option<EarlyCommitHint>) {
        self.hint = hint;
    }

    pub fn early_commit_hint(&self) -> Option<&EarlyCommitHint> {
        self.hint.as_ref()
    }

    /// Effective `(need, hold, early_commit_allowed)` under current mode and hint.
    pub fn effective_thresholds(&self) -> (usize, usize, bool) {
        let dangling = self
            .hint
            .as_ref()
            .is_some_and(EarlyCommitHint::has_dangling_conjunction);
        let early_allowed = self.config.mode == EndpointMode::OpenMicCommand
            && self
                .hint
                .as_ref()
                .is_some_and(EarlyCommitHint::allows_early_commit);

        let mut need = self.config.need.max(1);
        let mut hold = self.config.hold.max(need);

        if self.config.mode == EndpointMode::OpenMicDictation {
            hold = hold.saturating_add(self.config.dictation_hold_bonus);
        }
        if dangling {
            need = need.saturating_add(1);
            hold = hold.saturating_add(self.config.dangling_hold_bonus);
        }
        if early_allowed {
            let early = self.config.early_need.max(1).min(need);
            need = early;
        }
        hold = hold.max(need);
        (need, hold, early_allowed)
    }

    /// Whether speech has been heard.
    pub fn armed(&self) -> bool {
        self.armed
    }

    /// Whether the last windows were quiet, LULL of them or more, after speech.
    pub fn lull(&self) -> bool {
        self.run >= LULL
    }

    /// All the audio it was fed.
    pub fn audio(&self) -> &[u8] {
        &self.audio
    }

    /// Number of bytes already evaluated by the judge.
    pub fn done_to(&self) -> usize {
        self.done_to
    }

    /// Remainder bytes not yet forming a complete `WINDOW` (preserved across arbitrary chunk sizes).
    pub fn unjudged_audio(&self) -> &[u8] {
        &self.audio[self.done_to..]
    }

    /// Seed unjudged remainder bytes carried over from the previous turn so no samples are lost.
    pub(crate) fn seed_unjudged(&mut self, tail: &[u8]) {
        if !tail.is_empty() {
            self.audio.extend_from_slice(tail);
        }
    }

    /// Little-endian 16-bit samples recorded since the last call; true once the turn is over.
    /// Accepts arbitrary chunk granularities (e.g. 10 ms, 20 ms, 100 ms) while preserving sample remainders.
    pub fn feed(&mut self, pcm: &[u8]) -> Result<bool, String> {
        self.audio.extend_from_slice(pcm);
        while self.audio.len() - self.done_to >= 2 * WINDOW {
            self.done_to += 2 * WINDOW;
            if self.window()? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Push-to-Talk instant commit: stop waiting for silence windows, drain any remaining sub-window
    /// tail samples without discarding them, and immediately commit if speech was detected.
    ///
    /// Returns `Ok(true)` when a spoken turn is ready to commit (`endpointed: true`), or `Ok(false)`
    /// if the captured audio contained only silence.
    pub fn force_finish(&mut self) -> Result<bool, String> {
        let remaining = self.audio.len().saturating_sub(self.done_to);
        let rem_even = remaining & !1;
        if rem_even > 0 {
            let t0 = Instant::now();
            let mut padded = [0u8; 2 * WINDOW];
            let tail = &self.audio[self.done_to..self.done_to + rem_even];
            // If more than one full window remained unjudged (e.g. after a single oversized chunk),
            // evaluate whole windows first before zero-padding the final sub-window tail.
            let mut cursor = 0usize;
            while rem_even - cursor >= 2 * WINDOW {
                let slice = &tail[cursor..cursor + 2 * WINDOW];
                let speech = self.judge.speech(slice)?;
                if speech >= QUIET {
                    self.armed = true;
                }
                self.run = if self.armed && speech < QUIET { self.run + 1 } else { 0 };
                self.done_to += 2 * WINDOW;
                cursor += 2 * WINDOW;
                self.log.push(Window {
                    t: self.done_to as f64 / 2.0 / SR as f64,
                    speech,
                    done: None,
                    ms: t0.elapsed().as_secs_f64() * 1000.0,
                });
            }
            let sub_tail = &tail[cursor..];
            if !sub_tail.is_empty() {
                padded[..sub_tail.len()].copy_from_slice(sub_tail);
                let speech = self.judge.speech(&padded)?;
                if speech >= QUIET {
                    self.armed = true;
                }
                self.run = if self.armed && speech < QUIET { self.run + 1 } else { 0 };
                self.done_to += sub_tail.len();
                self.log.push(Window {
                    t: self.done_to as f64 / 2.0 / SR as f64,
                    speech,
                    done: if self.armed { Some(1.0) } else { None },
                    ms: t0.elapsed().as_secs_f64() * 1000.0,
                });
            }
        }
        Ok(self.armed)
    }

    /// Semantic alias for [`Self::force_finish`] when triggered by releasing a push-to-talk hotkey.
    pub fn release_commit(&mut self) -> Result<bool, String> {
        self.force_finish()
    }

    fn window(&mut self) -> Result<bool, String> {
        let t0 = Instant::now();
        let speech = self.judge.speech(&self.audio[self.done_to - 2 * WINDOW..self.done_to])?;
        if speech >= QUIET {
            self.armed = true;
        }
        self.run = if self.armed && speech < QUIET { self.run + 1 } else { 0 };
        let mut done = None;
        let mut over = false;
        if self.config.mode != EndpointMode::PushToTalk && self.armed {
            let (eff_need, eff_hold, early_allowed) = self.effective_thresholds();
            if self.run >= eff_need {
                if early_allowed || self.run >= eff_hold {
                    if early_allowed {
                        done = Some(1.0);
                    }
                    over = true;
                } else {
                    let d = self.judge.done(&self.audio[..self.done_to])?;
                    done = Some(d);
                    over = d >= self.config.theta;
                }
            }
        }
        self.log.push(Window { t: self.done_to as f64 / 2.0 / SR as f64, speech, done,
                               ms: t0.elapsed().as_secs_f64() * 1000.0 });
        Ok(over)
    }
}
