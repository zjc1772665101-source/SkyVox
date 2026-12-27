use kalino_voice::endpoint::{
    has_dangling_conjunction, EarlyCommitHint, EndpointConfig, EndpointMode, Endpointer, Judge,
    DANGLING_HOLD_BONUS, EARLY_NEED, HOLD, NEED, THETA, WINDOW,
};
use kalino_voice::listen::{
    decode_pcm16_streaming, open_mic_command_config, open_mic_dictation_config, push_to_talk_config,
    PAUSE, PAUSE_FAST,
};
use kalino_voice::mel::SR;
use kalino_voice::turns::{Piece, Turns};

const WINDOW_BYTES: usize = WINDOW * 2; // 5120 bytes = 160 ms at 16 kHz PCM16

/// Deterministic energy judge: any non-zero sample in the window counts as speech.
struct EnergyJudge {
    done_prob: f64,
    done_calls: usize,
}

impl EnergyJudge {
    fn new(done_prob: f64) -> Self {
        Self { done_prob, done_calls: 0 }
    }
}

impl Judge for EnergyJudge {
    fn speech(&mut self, window: &[u8]) -> Result<f64, String> {
        let active = window.chunks_exact(2).any(|b| i16::from_le_bytes([b[0], b[1]]).abs() > 100);
        Ok(if active { 0.95 } else { 0.02 })
    }

    fn done(&mut self, _audio: &[u8]) -> Result<f64, String> {
        self.done_calls += 1;
        Ok(self.done_prob)
    }
}

fn speech_bytes(ms: usize) -> Vec<u8> {
    let samples = SR * ms / 1000;
    let mut out = Vec::with_capacity(samples * 2);
    for _ in 0..samples {
        out.extend_from_slice(&4000i16.to_le_bytes());
    }
    out
}

fn silence_bytes(ms: usize) -> Vec<u8> {
    vec![0u8; SR * ms / 1000 * 2]
}

#[test]
fn ptt_release_commit_supports_mid_sentence_pause_and_drains_sub_window_tail() {
    // Push-to-talk: user says "打开 Edge" -> pauses 1.6s (> HOLD) -> corrects "不，打开设置" + 60ms tail -> releases key.
    let mut turns = Turns::new(|| Endpointer::with_config(EnergyJudge::new(0.0), push_to_talk_config()));

    // First phrase: 320 ms speech.
    let mut saw_began = false;
    for chunk in speech_bytes(320).chunks(640) {
        let b = turns.feed(Piece::plain(chunk)).unwrap();
        if b.began.is_some() {
            saw_began = true;
        }
        assert!(b.over.is_none(), "PTT must never auto-commit during speech");
    }
    assert!(saw_began);

    // Mid-sentence pause of 1600 ms (10 windows > HOLD=8): PTT must NOT cut off the user.
    for chunk in silence_bytes(1600).chunks(640) {
        let b = turns.feed(Piece::plain(chunk)).unwrap();
        assert!(
            b.over.is_none(),
            "PTT must hold the turn open across mid-sentence pauses for spoken self-correction"
        );
    }

    // Correction phrase: 160 ms full window + 60 ms sub-window tail (960 samples = 1920 bytes).
    for chunk in speech_bytes(220).chunks(640) {
        let b = turns.feed(Piece::plain(chunk)).unwrap();
        assert!(b.over.is_none());
    }
    assert_eq!(turns.endpointer().unjudged_audio().len(), 60 * SR / 1000 * 2);

    // Release hotkey -> instant commit without waiting 480-960 ms of silence!
    let committed = turns.release_commit().unwrap();
    let over = committed.over.expect("release_commit must immediately emit Over");
    assert!(over.endpointed, "PTT release commit must mark endpointed=true");
    // Total audio is 320 + 1600 + 220 = 2140 ms; sub-window tail must be drained into speech_end.
    assert!(
        (over.speech_end - 2.14).abs() < 1e-3,
        "expected speech_end ~2.14s after draining 60ms tail, got {}",
        over.speech_end
    );
    assert!((over.at - 2.14).abs() < 1e-3);
}

#[test]
fn ptt_short_stop_command_under_one_window_and_pure_silence_behave_cleanly() {
    // 1. Ultra-short emergency stop ("停") lasting only 100 ms (< 160 ms WINDOW) released immediately.
    let mut turns = Turns::new(|| Endpointer::with_config(EnergyJudge::new(0.0), push_to_talk_config()));
    let tail = speech_bytes(100); // 1600 samples = 3200 bytes < 5120 bytes
    let step = turns.release_commit_with_tail(Piece::plain(&tail)).unwrap();
    let began = step.began.expect("sub-window speech on key release must still emit Began");
    let over = step.over.expect("sub-window speech on key release must emit Over");
    assert!(over.endpointed);
    assert_eq!(began.audio.len(), tail.len());
    assert!((over.speech_end - 0.10).abs() < 1e-3);

    // 2. Pure silence key press + release emits nothing (no phantom command).
    let silent = silence_bytes(400);
    let step2 = turns.release_commit_with_tail(Piece::plain(&silent)).unwrap();
    assert!(step2.began.is_none());
    assert!(step2.over.is_none());
}

#[test]
fn open_mic_early_commit_hint_accelerates_closed_commands_and_guards_dangling_conjunctions() {
    // Verify dangling conjunction detector directly.
    for dangling in [
        "然后",
        "但是",
        "那个",
        "把",
        "如果",
        "打开设置，然后……",
        "我想改一下但是，",
        "帮我把",
        "如果说",
    ] {
        assert!(
            has_dangling_conjunction(dangling),
            "expected dangling conjunction for {dangling:?}"
        );
    }
    for closed in ["暂停", "下一首", "打开设置", "买一个拖把", "静音", "不要"] {
        assert!(
            !has_dangling_conjunction(closed),
            "expected closed utterance for {closed:?}"
        );
    }

    // Case A: Closed deterministic command commits early at PAUSE_FAST (2 windows = 320ms)
    // even if Smart Turn is pessimistic (done_prob = 0.0).
    let mut ep_fast = Endpointer::with_config(EnergyJudge::new(0.0), open_mic_command_config());
    ep_fast.set_early_commit_hint(Some(EarlyCommitHint::deterministic_command("暂停")));
    assert!(!ep_fast.feed(&speech_bytes(160)).unwrap());
    assert!(!ep_fast.feed(&silence_bytes(160)).unwrap()); // quiet window 1
    assert!(
        ep_fast.feed(&silence_bytes(160)).unwrap(),
        "closed deterministic command must early-commit at PAUSE_FAST={PAUSE_FAST} windows"
    );
    assert_eq!(ep_fast.judge.done_calls, 0, "early commit avoids waiting for Smart Turn");

    // Case B: Dangling Chinese conjunction disables early commit AND relaxes HOLD by DANGLING_HOLD_BONUS.
    let mut ep_dangling = Endpointer::with_config(EnergyJudge::new(0.0), EndpointConfig::open_mic(NEED, THETA, HOLD));
    ep_dangling.set_early_commit_hint(Some(EarlyCommitHint {
        partial_text: "打开设置然后".to_string(),
        is_deterministic_command: true, // even if mistakenly marked deterministic, dangling conjunction must block!
        confidence: 1.0,
    }));
    let (eff_need, eff_hold, early) = ep_dangling.effective_thresholds();
    assert!(!early, "dangling conjunction must suppress early commit");
    assert_eq!(eff_need, NEED + 1);
    assert_eq!(eff_hold, HOLD + DANGLING_HOLD_BONUS);

    assert!(!ep_dangling.feed(&speech_bytes(160)).unwrap());
    for quiet_win in 1..eff_hold {
        assert!(
            !ep_dangling.feed(&silence_bytes(160)).unwrap(),
            "dangling conjunction must NOT cut off at quiet window {quiet_win} (eff_hold={eff_hold})"
        );
    }
    assert!(
        ep_dangling.feed(&silence_bytes(160)).unwrap(),
        "must finally commit at relaxed eff_hold={eff_hold}"
    );

    // Case C: Long dictation mode suppresses early commit and relaxes HOLD.
    let mut ep_dict = Endpointer::with_config(EnergyJudge::new(0.0), open_mic_dictation_config());
    ep_dict.set_early_commit_hint(Some(EarlyCommitHint::deterministic_command("暂停")));
    let (_, dict_hold, dict_early) = ep_dict.effective_thresholds();
    assert!(!dict_early, "dictation mode must never early-commit");
    assert!(dict_hold > HOLD, "dictation mode must relax HOLD beyond command HOLD");
    assert!(!ep_dict.feed(&speech_bytes(160)).unwrap());
    for quiet_win in 1..dict_hold {
        assert!(
            !ep_dict.feed(&silence_bytes(160)).unwrap(),
            "dictation mode cut off too early at quiet window {quiet_win}"
        );
    }
    assert!(ep_dict.feed(&silence_bytes(160)).unwrap());
    assert_eq!(EARLY_NEED, 2);
}

#[test]
fn endpointer_and_turns_produce_identical_boundaries_across_10ms_20ms_30ms_100ms_chunks() {
    // Build a continuous two-turn audio stream:
    // Turn 1: 320 ms speech + 640 ms silence (PAUSE=4 windows -> commits at 0.96s)
    // Gap:    320 ms silence
    // Turn 2: 480 ms speech + 640 ms silence (commits at 2.40s)
    let mut stream = Vec::new();
    stream.extend_from_slice(&speech_bytes(320));
    stream.extend_from_slice(&silence_bytes(PAUSE * 160));
    stream.extend_from_slice(&silence_bytes(320));
    stream.extend_from_slice(&speech_bytes(480));
    stream.extend_from_slice(&silence_bytes(PAUSE * 160));

    // Verify Endpointer::feed alone on single turn across 10ms / 20ms / 30ms / 100ms chunks.
    let single_turn = &stream[..((320 + PAUSE * 160) * SR / 1000 * 2)];
    let mut baseline_ep_log_len = None;
    for chunk_ms in [10usize, 20, 30, 100] {
        let chunk_bytes = chunk_ms * SR / 1000 * 2;
        let mut ep = Endpointer::new(EnergyJudge::new(1.0), PAUSE, THETA, HOLD);
        let mut finished_at_window = None;
        for c in single_turn.chunks(chunk_bytes) {
            if ep.feed(c).unwrap() {
                finished_at_window = Some((ep.log.len(), ep.done_to()));
                break;
            }
        }
        let res = finished_at_window.expect("single turn must finish");
        if let Some(base) = baseline_ep_log_len {
            assert_eq!(res, base, "Endpointer mismatch at chunk_ms={chunk_ms}");
        } else {
            baseline_ep_log_len = Some(res);
        }
    }

    // Verify Turns::feed across two consecutive turns for 10ms / 20ms / 30ms / 100ms chunks:
    // remainder carry-over must guarantee identical Began.at, Over.at, Over.speech_end, and window counts.
    let run_turns = |chunk_ms: usize| -> Vec<(f64, f64, f64, usize, bool)> {
        let chunk_bytes = chunk_ms * SR / 1000 * 2;
        let mut turns = Turns::new(|| Endpointer::new(EnergyJudge::new(1.0), PAUSE, THETA, HOLD));
        let mut results = Vec::new();
        let mut cur_began_at: Option<f64> = None;
        for c in stream.chunks(chunk_bytes) {
            let b = turns.feed(Piece::plain(c)).unwrap();
            if let Some(bg) = b.began {
                cur_began_at = Some(bg.at);
            }
            if let Some(ov) = b.over {
                results.push((
                    cur_began_at.take().expect("began before over"),
                    ov.at,
                    ov.speech_end,
                    ov.windows.len(),
                    ov.endpointed,
                ));
            }
        }
        results
    };

    let ref_10ms = run_turns(10);
    assert_eq!(ref_10ms.len(), 2, "expected 2 complete turns");
    for chunk_ms in [20usize, 30, 100] {
        let got = run_turns(chunk_ms);
        assert_eq!(got.len(), ref_10ms.len(), "turn count mismatch at {chunk_ms}ms");
        for (idx, (g, r)) in got.iter().zip(ref_10ms.iter()).enumerate() {
            assert!(
                (g.0 - r.0).abs() < 1e-6
                    && (g.1 - r.1).abs() < 1e-6
                    && (g.2 - r.2).abs() < 1e-6
                    && g.3 == r.3
                    && g.4 == r.4,
                "turn #{idx} mismatch at chunk_ms={chunk_ms}: got={g:?}, ref_10ms={r:?}"
            );
        }
    }
    assert_eq!(WINDOW_BYTES, 5120);
}

#[test]
fn streaming_pcm16_decoder_preserves_samples_across_small_and_odd_chunks() {
    let raw: Vec<u8> = (0..1000i16)
        .flat_map(|i| (i.wrapping_mul(17)).to_le_bytes())
        .collect();

    let mut reference = Vec::new();
    let mut rem_ref = None;
    decode_pcm16_streaming(&raw, &mut rem_ref, &mut reference);
    assert!(rem_ref.is_none());
    assert_eq!(reference.len(), 1000);

    // Split across 10 ms (320 B), 20 ms (640 B), and awkward odd-byte boundaries (13 B, 321 B).
    for step in [13usize, 320, 321, 640] {
        let mut out = Vec::new();
        let mut rem = None;
        for chunk in raw.chunks(step) {
            decode_pcm16_streaming(chunk, &mut rem, &mut out);
        }
        assert!(rem.is_none(), "no dangling byte after full stream for step={step}");
        assert_eq!(out, reference, "decoded samples diverged for chunk size {step}");
    }

    // Verify mode switching helper on Turns.
    let mut turns = Turns::new(|| Endpointer::new(EnergyJudge::new(1.0), PAUSE, THETA, HOLD));
    turns.set_mode(EndpointMode::PushToTalk);
    assert_eq!(turns.endpointer().mode(), EndpointMode::PushToTalk);
}
