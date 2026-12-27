//! Restrained speech feedback policy and interruptible (barge-in) playback state machine.
//!
//! - [`SpeechPolicy`] enforces a calm, non-chatty voice UX: quick command successes emit only a
//!   light earcon/visual cue (`EarconOnly`), while long-task timeouts, human intervention requests,
//!   blockers, and direct user questions produce concise, character-capped spoken responses
//!   (`SpeakBrief`).
//! - [`BargeInController`] tracks the active playback generation (`utterance_id`), total and
//!   actually played audio samples, and queued chunks. When the acoustic front-end (paired with
//!   [`crate::echo::EchoState`]) detects real near-end human speech, `interrupt()` immediately
//!   emits `StopPlayback`, invalidates stale queued audio for that generation, and computes an
//!   accurate [`TruncatedProgress`] split (`spoken_text`, `unspoken_text`, `played_ms`) so the
//!   caller never assumes the user heard words that were cut off.

use crate::echo::EchoState;
use crate::mel::SR;

/// Default maximum spoken length under the restrained speech policy (in Unicode scalar values).
pub const DEFAULT_MAX_BRIEF_CHARS: usize = 48;
/// Default threshold (ms) after which an ongoing task may emit a brief spoken progress update.
pub const DEFAULT_LONG_TASK_THRESHOLD_MS: u64 = 8_000;

/// Events evaluated by [`SpeechPolicy`] to decide whether to speak aloud or play an earcon only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeechEvent {
    /// A fast desktop/voice command succeeded normally.
    QuickCommandSucceeded { summary: String },
    /// A long-running task exceeded its expected duration.
    LongTaskTimeout { summary: String, elapsed_ms: u64 },
    /// Human confirmation, sign-in, CAPTCHA, or manual takeover is required.
    HumanInterventionRequired { reason: String },
    /// The task hit an explicit blocker or failure.
    Blocked { reason: String },
    /// The user directly asked a question expecting a spoken reply.
    UserQuestion { answer: String },
    /// Routine intermediate status update.
    StatusUpdate {
        summary: String,
        elapsed_ms: u64,
        requires_attention: bool,
    },
}

/// Output decision of [`SpeechPolicy::decide`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SpeechDecision {
    /// Play a light earcon / visual cue only; do not speak aloud.
    EarconOnly,
    /// Speak a concise message clipped to the policy's character limit.
    SpeakBrief(String),
}

/// Restrained voice feedback policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeechPolicy {
    pub max_chars: usize,
    pub long_task_threshold_ms: u64,
    pub speak_on_quick_success: bool,
}

impl Default for SpeechPolicy {
    fn default() -> Self {
        Self {
            max_chars: DEFAULT_MAX_BRIEF_CHARS,
            long_task_threshold_ms: DEFAULT_LONG_TASK_THRESHOLD_MS,
            speak_on_quick_success: false,
        }
    }
}

impl SpeechPolicy {
    pub fn decide(&self, event: &SpeechEvent) -> SpeechDecision {
        match event {
            SpeechEvent::QuickCommandSucceeded { summary } => {
                if self.speak_on_quick_success {
                    self.brief_or_earcon(summary)
                } else {
                    SpeechDecision::EarconOnly
                }
            }
            SpeechEvent::LongTaskTimeout { summary, elapsed_ms } => {
                if *elapsed_ms >= self.long_task_threshold_ms {
                    self.brief_or_earcon(summary)
                } else {
                    SpeechDecision::EarconOnly
                }
            }
            SpeechEvent::HumanInterventionRequired { reason } => self.brief_or_earcon(reason),
            SpeechEvent::Blocked { reason } => self.brief_or_earcon(reason),
            SpeechEvent::UserQuestion { answer } => self.brief_or_earcon(answer),
            SpeechEvent::StatusUpdate {
                summary,
                elapsed_ms,
                requires_attention,
            } => {
                if *requires_attention || *elapsed_ms >= self.long_task_threshold_ms {
                    self.brief_or_earcon(summary)
                } else {
                    SpeechDecision::EarconOnly
                }
            }
        }
    }

    fn brief_or_earcon(&self, text: &str) -> SpeechDecision {
        let clipped = clip_brief(text, self.max_chars);
        if clipped.is_empty() {
            SpeechDecision::EarconOnly
        } else {
            SpeechDecision::SpeakBrief(clipped)
        }
    }
}

/// Clip spoken text cleanly to at most `max_chars` Unicode characters with a trailing ellipsis
/// when truncated.
pub fn clip_brief(text: &str, max_chars: usize) -> String {
    let normalized: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if normalized.is_empty() || max_chars == 0 {
        return String::new();
    }
    let count = normalized.chars().count();
    if count <= max_chars {
        return normalized;
    }
    if max_chars == 1 {
        return "…".to_string();
    }
    let mut clipped: String = normalized.chars().take(max_chars - 1).collect();
    clipped = clipped.trim_end().to_string();
    clipped.push('…');
    clipped
}

/// Lifecycle state of [`BargeInController`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackState {
    Idle,
    Speaking,
    Interrupted,
}

/// Immediate hardware/audio command emitted when barge-in interrupts active playback.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaybackCommand {
    StopPlayback { utterance_id: u64 },
}

/// Exact playback progress snapshot returned upon interruption so upper layers know precisely
/// what the user already heard versus what was never spoken.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TruncatedProgress {
    pub utterance_id: u64,
    pub spoken_text: String,
    pub unspoken_text: String,
    pub played_samples: u64,
    pub total_samples: u64,
    pub played_ms: u64,
}

/// Action returned by [`BargeInController::interrupt`] or [`BargeInController::on_near_end_speech`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BargeInAction {
    pub command: PlaybackCommand,
    pub cancelled_generation: u64,
    pub dropped_chunks: usize,
    pub progress: TruncatedProgress,
}

/// Threshold configuration for acoustic near-end speech barge-in detection.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BargeInThresholds {
    /// Minimum near-end speech confidence when AEC3 is converged (`Active`), isolated (`Headphones`), or idle.
    pub normal_confidence: f32,
    /// Stricter confidence threshold when AEC3 failed to converge (`EchoState::Failed`) to avoid self-interrupts.
    pub failed_echo_confidence: f32,
    /// Consecutive near-end frames required to trigger barge-in in normal states.
    pub normal_frames: usize,
    /// Consecutive near-end frames required when `EchoState::Failed`.
    pub failed_echo_frames: usize,
}

impl Default for BargeInThresholds {
    fn default() -> Self {
        Self {
            normal_confidence: 0.55,
            failed_echo_confidence: 0.85,
            normal_frames: 2,
            failed_echo_frames: 5,
        }
    }
}

#[derive(Clone, Debug)]
struct ActiveUtterance {
    id: u64,
    text: String,
    sample_rate: u32,
    total_samples: u64,
    played_samples: u64,
    queued_chunks: Vec<u64>,
}

/// Generation-tracked interruptible playback state machine.
#[derive(Clone, Debug)]
pub struct BargeInController {
    next_utterance_id: u64,
    state: PlaybackState,
    active: Option<ActiveUtterance>,
    last_cancelled_id: Option<u64>,
    near_end_streak: usize,
    pub thresholds: BargeInThresholds,
}

impl Default for BargeInController {
    fn default() -> Self {
        Self::new()
    }
}

impl BargeInController {
    pub fn new() -> Self {
        Self {
            next_utterance_id: 1,
            state: PlaybackState::Idle,
            active: None,
            last_cancelled_id: None,
            near_end_streak: 0,
            thresholds: BargeInThresholds::default(),
        }
    }

    #[inline]
    pub fn state(&self) -> PlaybackState {
        self.state
    }

    #[inline]
    pub fn current_utterance_id(&self) -> Option<u64> {
        self.active.as_ref().map(|u| u.id)
    }

    #[inline]
    pub fn played_samples(&self) -> u64 {
        self.active.as_ref().map_or(0, |u| u.played_samples)
    }

    #[inline]
    pub fn total_samples(&self) -> u64 {
        self.active.as_ref().map_or(0, |u| u.total_samples)
    }

    #[inline]
    pub fn queued_chunk_count(&self) -> usize {
        self.active.as_ref().map_or(0, |u| u.queued_chunks.len())
    }

    /// Whether `utterance_id` still refers to the live, uninterrupted playback generation.
    #[inline]
    pub fn is_utterance_valid(&self, utterance_id: u64) -> bool {
        self.state == PlaybackState::Speaking
            && self.active.as_ref().is_some_and(|u| u.id == utterance_id)
    }

    /// Begin a new spoken utterance generation, superseding any prior utterance.
    ///
    /// If `sample_rate == 0`, defaults to `crate::mel::SR` (16 kHz).
    pub fn start_utterance(
        &mut self,
        text: impl Into<String>,
        total_samples: u64,
        sample_rate: u32,
    ) -> u64 {
        let id = self.next_utterance_id;
        self.next_utterance_id = self.next_utterance_id.saturating_add(1);
        let sr = if sample_rate == 0 { SR as u32 } else { sample_rate };
        self.active = Some(ActiveUtterance {
            id,
            text: text.into(),
            sample_rate: sr,
            total_samples,
            played_samples: 0,
            queued_chunks: Vec::new(),
        });
        self.state = PlaybackState::Speaking;
        self.near_end_streak = 0;
        id
    }

    /// Enqueue a synthesized audio chunk for `utterance_id`.
    ///
    /// Returns `false` and rejects the chunk if `utterance_id` is stale or already cancelled.
    pub fn enqueue_chunk(&mut self, utterance_id: u64, chunk_samples: u64) -> bool {
        if !self.is_utterance_valid(utterance_id) {
            return false;
        }
        if let Some(active) = self.active.as_mut() {
            active.queued_chunks.push(chunk_samples);
            if active.total_samples < active.played_samples.saturating_add(active.queued_chunks.iter().sum::<u64>()) {
                active.total_samples = active
                    .played_samples
                    .saturating_add(active.queued_chunks.iter().sum::<u64>());
            }
            return true;
        }
        false
    }

    /// Advance the actually rendered/played sample counter for `utterance_id`.
    ///
    /// Ignores updates from cancelled/stale generations and returns `false`.
    /// Transitions automatically to `Idle` once `played_samples >= total_samples` (when `total_samples > 0`).
    pub fn advance_played(&mut self, utterance_id: u64, delta_samples: u64) -> bool {
        if !self.is_utterance_valid(utterance_id) {
            return false;
        }
        let finished = {
            let active = self.active.as_mut().unwrap();
            active.played_samples = active.played_samples.saturating_add(delta_samples);
            if active.total_samples > 0 && active.played_samples > active.total_samples {
                active.played_samples = active.total_samples;
            }
            // Drain fully consumed queued chunks.
            let mut rem = delta_samples;
            while rem > 0 {
                let Some(front) = active.queued_chunks.first_mut() else {
                    break;
                };
                if rem >= *front {
                    rem -= *front;
                    active.queued_chunks.remove(0);
                } else {
                    *front -= rem;
                    rem = 0;
                }
            }
            active.total_samples > 0
                && active.played_samples >= active.total_samples
                && active.queued_chunks.is_empty()
        };
        if finished {
            self.state = PlaybackState::Idle;
            self.active = None;
            self.near_end_streak = 0;
        }
        true
    }

    /// Feed a near-end speech confidence reading from the acoustic front-end (e.g., `echo::Canceller`
    /// `signs` combined with Silero VAD) and current [`EchoState`].
    ///
    /// Triggers [`Self::interrupt`] immediately once genuine near-end speech is confirmed.
    pub fn on_near_end_speech(
        &mut self,
        confidence: f32,
        echo_state: EchoState,
    ) -> Option<BargeInAction> {
        if self.state != PlaybackState::Speaking {
            self.near_end_streak = 0;
            return None;
        }
        let (min_conf, need_frames) = match echo_state {
            EchoState::Failed => (
                self.thresholds.failed_echo_confidence,
                self.thresholds.failed_echo_frames,
            ),
            EchoState::Active | EchoState::Headphones | EchoState::Unknown => (
                self.thresholds.normal_confidence,
                self.thresholds.normal_frames,
            ),
        };
        if confidence.is_finite() && confidence >= min_conf {
            self.near_end_streak += 1;
            if self.near_end_streak >= need_frames.max(1) {
                return self.interrupt();
            }
        } else {
            self.near_end_streak = 0;
        }
        None
    }

    /// Immediately interrupt the active utterance:
    /// - Emits `PlaybackCommand::StopPlayback`;
    /// - Drops and invalidates every remaining queued chunk of this generation;
    /// - Returns the estimated [`TruncatedProgress`] (`spoken_text`, `unspoken_text`, `played_ms`).
    pub fn interrupt(&mut self) -> Option<BargeInAction> {
        if self.state != PlaybackState::Speaking {
            return None;
        }
        let active = self.active.take()?;
        let dropped_chunks = active.queued_chunks.len();
        let progress = compute_truncated_progress(&active);
        let id = active.id;

        self.state = PlaybackState::Interrupted;
        self.last_cancelled_id = Some(id);
        self.near_end_streak = 0;

        Some(BargeInAction {
            command: PlaybackCommand::StopPlayback { utterance_id: id },
            cancelled_generation: id,
            dropped_chunks,
            progress,
        })
    }

    /// Return the most recently interrupted utterance generation id, if any.
    pub fn last_cancelled_generation(&self) -> Option<u64> {
        self.last_cancelled_id
    }
}

fn compute_truncated_progress(u: &ActiveUtterance) -> TruncatedProgress {
    let played_ms = if u.sample_rate > 0 {
        (u.played_samples.saturating_mul(1000)) / u.sample_rate as u64
    } else {
        0
    };
    let ratio = if u.total_samples == 0 {
        0.0
    } else {
        (u.played_samples as f64 / u.total_samples as f64).clamp(0.0, 1.0)
    };
    let (spoken_text, unspoken_text) = split_text_by_progress(&u.text, ratio);
    TruncatedProgress {
        utterance_id: u.id,
        spoken_text,
        unspoken_text,
        played_samples: u.played_samples,
        total_samples: u.total_samples,
        played_ms,
    }
}

/// Split `text` into `(spoken_text, unspoken_text)` using character-duration weights while keeping
/// valid UTF-8 and avoiding mid-word splits in ASCII tokens.
pub fn split_text_by_progress(text: &str, ratio: f64) -> (String, String) {
    if text.is_empty() || !ratio.is_finite() || ratio <= 0.0 {
        return (String::new(), text.to_string());
    }
    if ratio >= 1.0 {
        return (text.to_string(), String::new());
    }

    let mut positions: Vec<(usize, f64)> = Vec::with_capacity(text.chars().count() + 1);
    let mut cumulative = 0.0f64;
    positions.push((0, 0.0));
    for (byte_idx, ch) in text.char_indices() {
        let w = char_speech_weight(ch);
        cumulative += w;
        positions.push((byte_idx + ch.len_utf8(), cumulative));
    }
    if cumulative <= 0.0 {
        return (String::new(), text.to_string());
    }

    let target = cumulative * ratio;
    let mut best_byte = 0usize;
    let mut best_diff = f64::INFINITY;
    for &(byte_idx, cum) in &positions {
        // Avoid splitting right in the middle of an ASCII word.
        if byte_idx > 0 && byte_idx < text.len() {
            let prev = text[..byte_idx].chars().next_back().unwrap();
            let next = text[byte_idx..].chars().next().unwrap();
            if prev.is_ascii_alphanumeric() && next.is_ascii_alphanumeric() {
                continue;
            }
        }
        let diff = (cum - target).abs();
        if diff < best_diff {
            best_diff = diff;
            best_byte = byte_idx;
        }
    }

    let spoken = text[..best_byte].trim_end().to_string();
    let unspoken = text[best_byte..].trim_start().to_string();
    (spoken, unspoken)
}

fn char_speech_weight(ch: char) -> f64 {
    if ch.is_whitespace() {
        0.15
    } else if matches!(ch, '。' | '！' | '？' | '.' | '!' | '?' | ';' | '；') {
        1.2
    } else if matches!(ch, '，' | ',' | '、' | ':' | '：') {
        0.7
    } else if ('\u{3400}'..='\u{9fff}').contains(&ch) || ch.is_ascii_digit() {
        1.0
    } else if ch.is_ascii_alphabetic() {
        0.35
    } else {
        0.6
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_policy_is_restrained_for_quick_success_and_brief_when_needed() {
        let policy = SpeechPolicy::default();

        // Quick command success -> earcon only, never chatty.
        assert_eq!(
            policy.decide(&SpeechEvent::QuickCommandSucceeded {
                summary: "已经为你打开了记事本".into(),
            }),
            SpeechDecision::EarconOnly
        );

        // Short status update below timeout threshold -> earcon only.
        assert_eq!(
            policy.decide(&SpeechEvent::StatusUpdate {
                summary: "正在编译".into(),
                elapsed_ms: 2_000,
                requires_attention: false,
            }),
            SpeechDecision::EarconOnly
        );

        // Long task timeout -> brief spoken update.
        assert_eq!(
            policy.decide(&SpeechEvent::LongTaskTimeout {
                summary: "编译还在进行，请稍候".into(),
                elapsed_ms: 9_000,
            }),
            SpeechDecision::SpeakBrief("编译还在进行，请稍候".into())
        );

        // Human intervention / blocked / user question -> SpeakBrief with clipping.
        let long_reason = "当前页面弹出了双重验证验证码窗口，请你手动完成身份确认后再继续执行后续步骤，我这边会保持等待状态直到你确认完成";
        let decision = policy.decide(&SpeechEvent::HumanInterventionRequired {
            reason: long_reason.into(),
        });
        match decision {
            SpeechDecision::SpeakBrief(msg) => {
                assert!(msg.chars().count() <= policy.max_chars);
                assert!(msg.ends_with('…'));
            }
            SpeechDecision::EarconOnly => panic!("expected SpeakBrief"),
        }

        assert!(matches!(
            policy.decide(&SpeechEvent::Blocked {
                reason: "找不到目标文件".into()
            }),
            SpeechDecision::SpeakBrief(_)
        ));
        assert!(matches!(
            policy.decide(&SpeechEvent::UserQuestion {
                answer: "现在是下午两点".into()
            }),
            SpeechDecision::SpeakBrief(_)
        ));
    }

    #[test]
    fn barge_in_interrupts_invalidates_stale_generation_and_reports_progress() {
        let mut ctrl = BargeInController::new();
        let text = "我已经帮你整理好会议纪要，接下来是否需要发送到项目群里？";
        // 3 seconds at 16 kHz = 48_000 samples.
        let gen1 = ctrl.start_utterance(text, 48_000, 16_000);
        assert_eq!(ctrl.state(), PlaybackState::Speaking);
        assert!(ctrl.is_utterance_valid(gen1));

        // Enqueue 3 chunks of 16_000 samples each.
        assert!(ctrl.enqueue_chunk(gen1, 16_000));
        assert!(ctrl.enqueue_chunk(gen1, 16_000));
        assert!(ctrl.enqueue_chunk(gen1, 16_000));
        assert_eq!(ctrl.queued_chunk_count(), 3);

        // Play 1.5 seconds (24_000 samples) -> 50% progress.
        assert!(ctrl.advance_played(gen1, 24_000));
        assert_eq!(ctrl.played_samples(), 24_000);
        assert_eq!(ctrl.queued_chunk_count(), 2);

        // Near-end speech detected in Active AEC3 state (needs 2 frames by default).
        assert!(ctrl.on_near_end_speech(0.8, EchoState::Active).is_none());
        let action = ctrl
            .on_near_end_speech(0.85, EchoState::Active)
            .expect("should trigger barge-in");

        assert_eq!(action.command, PlaybackCommand::StopPlayback { utterance_id: gen1 });
        assert_eq!(action.cancelled_generation, gen1);
        assert_eq!(action.dropped_chunks, 2);
        assert_eq!(action.progress.played_ms, 1_500);
        assert_eq!(action.progress.played_samples, 24_000);
        assert_eq!(action.progress.total_samples, 48_000);
        assert!(!action.progress.spoken_text.is_empty());
        assert!(!action.progress.unspoken_text.is_empty());
        assert_eq!(
            format!("{}{}", action.progress.spoken_text, action.progress.unspoken_text),
            text
        );

        // Stale generation is now strictly rejected.
        assert_eq!(ctrl.state(), PlaybackState::Interrupted);
        assert!(!ctrl.is_utterance_valid(gen1));
        assert!(!ctrl.enqueue_chunk(gen1, 4_000));
        assert!(!ctrl.advance_played(gen1, 1_000));

        // New utterance gets a fresh generation id.
        let gen2 = ctrl.start_utterance("好的，已取消发送", 16_000, 16_000);
        assert!(gen2 > gen1);
        assert!(ctrl.is_utterance_valid(gen2));
        assert!(!ctrl.is_utterance_valid(gen1));
    }

    #[test]
    fn barge_in_guards_against_false_triggers_during_failed_echo_and_handles_edge_progress() {
        let mut ctrl = BargeInController::new();
        let gen = ctrl.start_utterance("Hello world from SkyVox", 32_000, 16_000);

        // In EchoState::Failed, moderate confidence must NOT trigger self-interruption.
        for _ in 0..10 {
            assert!(ctrl.on_near_end_speech(0.7, EchoState::Failed).is_none());
        }
        assert_eq!(ctrl.state(), PlaybackState::Speaking);

        // Immediate interrupt at 0 played samples -> spoken_text empty, unspoken_text full.
        let action = ctrl.interrupt().unwrap();
        assert_eq!(action.progress.utterance_id, gen);
        assert_eq!(action.progress.played_ms, 0);
        assert_eq!(action.progress.spoken_text, "");
        assert_eq!(action.progress.unspoken_text, "Hello world from SkyVox");

        // ASCII word boundary protection on partial progress.
        let (spoken, unspoken) = split_text_by_progress("Please open SkyVox settings", 0.5);
        assert!(!spoken.ends_with("Sky") && !unspoken.starts_with("Vox"));
        assert_eq!(format!("{spoken} {unspoken}"), "Please open SkyVox settings");
    }

    #[test]
    fn natural_completion_transitions_to_idle() {
        let mut ctrl = BargeInController::new();
        let gen = ctrl.start_utterance("完成", 8_000, 16_000);
        assert!(ctrl.advance_played(gen, 8_000));
        assert_eq!(ctrl.state(), PlaybackState::Idle);
        assert!(ctrl.interrupt().is_none());
    }
}
