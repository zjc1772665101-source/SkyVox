//! Zero-VRAM interruptible brief speech announcer & pure-Rust synthesized soft earcons.
//!
//! - **Earcons**: 4 subtle 30-60ms soft-enveloped PCM sine chimes synthesized purely in Rust
//!   (zero external audio files, 0 VRAM) and played via shared-mode WASAPI `IAudioRenderClient`.
//! - **TTS**: Windows native COM SAPI5 (`ISpVoice`) running on a dedicated MTA thread with
//!   `SPF_ASYNC | SPF_PURGEBEFORESPEAK` for millisecond-level interruption (`interrupt(utterance_id)`),
//!   designed for `BargeInController` and Control Center toggles.

use crate::wire::{unable, Error};
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, sync_channel, Sender};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Speech::{ISpVoice, SpVoice, SPF_ASYNC, SPF_IS_NOT_XML, SPF_PURGEBEFORESPEAK, SPVOICESTATUS, SPRS_DONE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};

const EARCON_RATE: u32 = 48_000;
const EARCON_GAIN: f64 = 0.18;
const MAX_BRIEF_CHARS: usize = 160;
const INIT_TIMEOUT: Duration = Duration::from_secs(2);

/// The 4 restrained acoustic feedback states.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EarconKind {
    /// Listening / microphone capture started (gentle rising two-tone).
    ListenStart,
    /// Local instant command completed (crisp soft chime).
    LocalDone,
    /// Waiting or confirmation required (warm mid-register cue).
    WaitOrConfirm,
    /// Cancelled / barge-in / aborted (soft descending cue).
    Cancelled,
}

impl EarconKind {
    /// Duration in milliseconds (strictly within 30..=60ms).
    pub const fn duration_ms(self) -> u32 {
        match self {
            Self::ListenStart => 46,
            Self::LocalDone => 38,
            Self::WaitOrConfirm => 56,
            Self::Cancelled => 44,
        }
    }

    /// Starting and ending fundamental frequencies (Hz).
    const fn freq_sweep(self) -> (f64, f64) {
        match self {
            Self::ListenStart => (587.33, 880.0),    // D5 -> A5
            Self::LocalDone => (783.99, 1046.50),    // G5 -> C6
            Self::WaitOrConfirm => (523.25, 659.25), // C5 -> E5
            Self::Cancelled => (587.33, 440.0),      // D5 -> A4
        }
    }
}

/// Pure-Rust synthesizer producing soft Hann-enveloped 16-bit mono PCM samples (30-60ms).
/// Zero click/pop at boundaries, strictly bounded amplitude, zero external assets.
pub fn synthesize_earcon_pcm(kind: EarconKind, sample_rate: u32) -> Vec<i16> {
    let rate = sample_rate.max(8_000);
    let dur_ms = kind.duration_ms();
    let count = ((rate as u64 * dur_ms as u64) / 1000).max(1) as usize;
    let (f0, f1) = kind.freq_sweep();
    let mut out = Vec::with_capacity(count);
    let mut phase = 0.0f64;

    for i in 0..count {
        let u = if count > 1 {
            i as f64 / (count - 1) as f64
        } else {
            0.0
        };
        // Raised-cosine (Hann) soft envelope: exact 0.0 at start & end, smooth attack/decay.
        let env = (PI * u).sin().powi(2);
        let freq = f0 + (f1 - f0) * u;
        phase += 2.0 * PI * freq / rate as f64;
        // Subtle 2nd harmonic (12%) softens the pure sine tone.
        let wave = phase.sin() + 0.12 * (2.0 * phase).sin();
        let sample = (wave * env * EARCON_GAIN * i16::MAX as f64)
            .round()
            .clamp(i16::MIN as f64, i16::MAX as f64) as i16;
        out.push(sample);
    }
    out
}

/// Clean & bound a brief spoken phrase so announcements stay restrained and concise.
pub fn normalize_brief_text(text: &str) -> String {
    let collapsed: String = text
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_BRIEF_CHARS)
        .collect();
    collapsed.trim().to_string()
}

/// Play a short 16-bit mono PCM buffer through default shared-mode WASAPI render endpoint.
fn play_pcm_wasapi(samples: &[i16], sample_rate: u32) -> Result<(), Error> {
    if samples.is_empty() {
        return Ok(());
    }
    unsafe {
        let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
        let res = (|| -> windows::core::Result<()> {
            let devices: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;

            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: sample_rate,
                nAvgBytesPerSec: sample_rate * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };

            let buffer_100ns = ((samples.len() as i64 * 10_000_000) / sample_rate as i64).max(1_000_000);
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                buffer_100ns,
                0,
                &format,
                None,
            )?;

            let render: IAudioRenderClient = client.GetService()?;
            let buf_frames = client.GetBufferSize()? as usize;
            let write_frames = samples.len().min(buf_frames);
            let dst = render.GetBuffer(write_frames as u32)?;
            if !dst.is_null() {
                std::ptr::copy_nonoverlapping(
                    samples.as_ptr() as *const u8,
                    dst,
                    write_frames * 2,
                );
            }
            render.ReleaseBuffer(write_frames as u32, 0)?;
            client.Start()?;
            let play_ms = ((write_frames as u64 * 1000) / sample_rate as u64).saturating_add(25);
            std::thread::sleep(Duration::from_millis(play_ms));
            let _ = client.Stop();
            Ok(())
        })();
        if com {
            CoUninitialize();
        }
        res.map_err(|e| Error::Unable(format!("earcon playback failed: {e}")))
    }
}

enum SpeakCmd {
    Speak { id: u64, text: String },
    Stop,
}

/// Zero-VRAM Windows audio feedback engine combining SAPI5 speech and WASAPI earcons.
pub struct TtsEngine {
    speak_tx: Mutex<Option<Sender<SpeakCmd>>>,
    earcon_tx: Mutex<Option<Sender<EarconKind>>>,
    next_id: AtomicU64,
    active_id: Arc<AtomicU64>,
    ready: Arc<AtomicBool>,
    tts_enabled: AtomicBool,
    earcons_enabled: AtomicBool,
}

impl TtsEngine {
    /// Start background SAPI5 speech & WASAPI earcon workers. Never panics if audio hardware
    /// or SAPI voices are absent (degrades gracefully with `is_ready() == false`).
    pub fn new() -> Self {
        let active_id = Arc::new(AtomicU64::new(0));
        let ready = Arc::new(AtomicBool::new(false));

        let (speak_tx, speak_rx) = channel::<SpeakCmd>();
        let (init_tx, init_rx) = sync_channel::<bool>(1);
        let worker_active = active_id.clone();
        let worker_ready = ready.clone();

        let spawned_tts = std::thread::Builder::new()
            .name("skyvox-tts-sapi".into())
            .spawn(move || unsafe {
                let com = CoInitializeEx(None, COINIT_MULTITHREADED).is_ok();
                let voice: Result<ISpVoice, _> = CoCreateInstance(&SpVoice, None, CLSCTX_ALL);
                match voice {
                    Ok(v) => {
                        worker_ready.store(true, Ordering::Release);
                        let _ = init_tx.send(true);
                        let flags = (SPF_ASYNC.0 | SPF_PURGEBEFORESPEAK.0 | SPF_IS_NOT_XML.0) as u32;
                        let mut playing = None;
                        loop {
                            let cmd = if let Some(id) = playing {
                                match speak_rx.recv_timeout(Duration::from_millis(50)) {
                                    Ok(cmd) => cmd,
                                    Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
                                    Err(_) => {
                                        let mut status = SPVOICESTATUS::default();
                                        let ok = v.GetStatus(&mut status, std::ptr::null_mut()).is_ok() && status.hrLastResult.is_ok();
                                        if !ok || status.dwRunningState == SPRS_DONE.0 as u32 {
                                            playing = None;
                                            let _ = worker_active.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire);
                                            if !ok { worker_ready.store(false, Ordering::Release); }
                                        }
                                        continue;
                                    }
                                }
                            } else if let Ok(cmd) = speak_rx.recv() { cmd } else { break };
                            match cmd {
                                SpeakCmd::Speak { id, text } => {
                                    // Skip immediately if a newer utterance or interrupt already superseded it.
                                    if worker_active.load(Ordering::Acquire) != id {
                                        continue;
                                    }
                                    let wide = HSTRING::from(text);
                                    if v.Speak(PCWSTR(wide.as_ptr()), flags, None).is_ok() {
                                        playing = Some(id);
                                    } else {
                                        let _ = worker_active.compare_exchange(id, 0, Ordering::AcqRel, Ordering::Acquire);
                                        worker_ready.store(false, Ordering::Release);
                                    }
                                }
                                SpeakCmd::Stop => {
                                    playing = None;
                                    // Millisecond purge of the current SAPI playback buffer.
                                    let _ = v.Speak(PCWSTR::null(), flags, None);
                                }
                            }
                        }
                    }
                    Err(_) => {
                        let _ = init_tx.send(false);
                    }
                }
                if com {
                    CoUninitialize();
                }
            })
            .is_ok();

        let tts_ok = spawned_tts && init_rx.recv_timeout(INIT_TIMEOUT).unwrap_or(false);

        let (earcon_tx, earcon_rx) = channel::<EarconKind>();
        let spawned_earcon = std::thread::Builder::new()
            .name("skyvox-earcon".into())
            .spawn(move || {
                for kind in earcon_rx {
                    let pcm = synthesize_earcon_pcm(kind, EARCON_RATE);
                    let _ = play_pcm_wasapi(&pcm, EARCON_RATE);
                }
            })
            .is_ok();

        Self {
            speak_tx: Mutex::new(tts_ok.then_some(speak_tx)),
            earcon_tx: Mutex::new(spawned_earcon.then_some(earcon_tx)),
            next_id: AtomicU64::new(0),
            active_id,
            ready,
            tts_enabled: AtomicBool::new(true),
            earcons_enabled: AtomicBool::new(true),
        }
    }

    /// Construct a lightweight silent/test engine (no OS SAPI/WASAPI audio emission),
    /// while preserving utterance-ID tracking and millisecond interruption semantics.
    pub fn headless_for_test() -> Self {
        Self {
            speak_tx: Mutex::new(None),
            earcon_tx: Mutex::new(None),
            next_id: AtomicU64::new(0),
            active_id: Arc::new(AtomicU64::new(0)),
            ready: Arc::new(AtomicBool::new(true)),
            tts_enabled: AtomicBool::new(true),
            earcons_enabled: AtomicBool::new(true),
        }
    }

    pub fn is_ready(&self) -> bool {
        self.ready.load(Ordering::Acquire)
    }

    pub fn set_tts_enabled(&self, enabled: bool) {
        self.tts_enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.interrupt(None);
        }
    }

    pub fn tts_enabled(&self) -> bool {
        self.tts_enabled.load(Ordering::Acquire)
    }

    pub fn set_earcons_enabled(&self, enabled: bool) {
        self.earcons_enabled.store(enabled, Ordering::Release);
    }

    pub fn earcons_enabled(&self) -> bool {
        self.earcons_enabled.load(Ordering::Acquire)
    }

    /// Returns the currently active `utterance_id`, or `None` when idle/interrupted.
    pub fn active_utterance(&self) -> Option<u64> {
        let id = self.active_id.load(Ordering::Acquire);
        (id != 0).then_some(id)
    }

    /// Speak a concise brief phrase asynchronously, replacing any prior utterance.
    /// Returns the assigned monotonic `utterance_id` for targeted interruption.
    pub fn speak_brief(&self, text: &str) -> Result<u64, Error> {
        let sender = self.speak_tx.lock().unwrap();
        if !self.tts_enabled.load(Ordering::Acquire) {
            return unable("TTS voice output is disabled");
        }
        if !self.is_ready() {
            return unable("Windows native TTS is unavailable");
        }
        let clean = normalize_brief_text(text);
        if clean.is_empty() {
            return unable("cannot speak empty text");
        }
        let id = self.next_id.fetch_add(1, Ordering::AcqRel) + 1;
        self.active_id.store(id, Ordering::Release);
        if let Some(tx) = sender.as_ref() {
            if tx.send(SpeakCmd::Speak { id, text: clean }).is_err() {
                self.active_id.store(0, Ordering::Release);
                self.ready.store(false, Ordering::Release);
                return unable("Windows speech worker ended");
            }
        }
        Ok(id)
    }

    /// Immediately interrupt speech playback.
    /// - `utterance_id = None`: stops any active utterance unconditionally.
    /// - `utterance_id = Some(id)`: stops only if `id` matches the active utterance (CAS-safe).
    /// Returns `true` if an active utterance was cancelled.
    pub fn interrupt(&self, utterance_id: Option<u64>) -> bool {
        let sender = self.speak_tx.lock().unwrap();
        let cancelled = match utterance_id {
            None => self.active_id.swap(0, Ordering::AcqRel) != 0,
            Some(target) if target != 0 => self
                .active_id
                .compare_exchange(target, 0, Ordering::AcqRel, Ordering::Acquire)
                .is_ok(),
            Some(_) => false,
        };
        if cancelled {
            if let Some(tx) = sender.as_ref() {
                let _ = tx.send(SpeakCmd::Stop);
            }
        }
        cancelled
    }

    /// Queue a non-blocking soft earcon chime if earcons are enabled.
    pub fn play_earcon(&self, kind: EarconKind) {
        if !self.earcons_enabled.load(Ordering::Acquire) {
            return;
        }
        if let Some(tx) = self.earcon_tx.lock().unwrap().as_ref() {
            let _ = tx.send(kind);
        }
    }
}

impl Default for TtsEngine {
    fn default() -> Self {
        Self::new()
    }
}
