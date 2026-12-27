//! Deterministic five-profile context router based solely on instantaneous foreground signals.
//!
//! Privacy & safety guarantees:
//! - Uses ONLY instantaneous foreground process name, window title, fullscreen state, and live
//!   audio/comms flags — zero background 24/7 recording, zero persistent user trajectory tracking;
//! - Pure deterministic rule table with strict precedence (`Meeting > Gaming > Coding > Media > Default`);
//! - `ProfileDirectives::never_relaxes_safety` is unconditionally `true`: context profiles may
//!   tighten interruption controls (such as muting TTS/earcons and suppressing open-mic auto-trigger
//!   during meetings) and tune ergonomics, but can NEVER weaken approval gates or privacy redaction.

use serde_json::{json, Value};

/// Five lightweight instantaneous context profiles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContextProfile {
    /// Balanced general desktop usage.
    #[default]
    Default,
    /// IDEs, code editors, and terminals: boost technical vocabulary, relax pause HOLD, reduce chatter.
    Coding,
    /// Fullscreen 3D / game sessions: prefer 0-VRAM Eco tier, suppress popups, never steal focus.
    Gaming,
    /// Active voice/video meetings: strictly tighten interruptions (mute TTS/earcons, suppress open-mic).
    Meeting,
    /// Audio/video playback: enable 120ms fast media command early-commit preference.
    Media,
}

impl ContextProfile {
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Coding => "coding",
            Self::Gaming => "gaming",
            Self::Meeting => "meeting",
            Self::Media => "media",
        }
    }
}

/// Instantaneous foreground signal snapshot (ephemeral; never persisted).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InstantContextSnapshot {
    pub foreground_process: String,
    pub window_title: String,
    pub is_fullscreen: bool,
    pub is_exclusive_3d_fullscreen: bool,
    pub mic_in_use_by_comms: bool,
    pub media_playing: bool,
}

impl InstantContextSnapshot {
    pub fn new(foreground_process: impl Into<String>, window_title: impl Into<String>) -> Self {
        Self {
            foreground_process: foreground_process.into(),
            window_title: window_title.into(),
            is_fullscreen: false,
            is_exclusive_3d_fullscreen: false,
            mic_in_use_by_comms: false,
            media_playing: false,
        }
    }
}

/// Immutable policy directives produced for a [`ContextProfile`].
///
/// Safety invariant: `never_relaxes_safety` is always `true`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfileDirectives {
    pub profile: ContextProfile,
    /// Multiplier for technical/developer vocabulary boosting (`1.0` neutral, `> 1.0` boosted).
    pub technical_lexicon_boost: f32,
    /// Additive delta (ms) applied to turn-endpoint pause HOLD so developers can pause to think.
    pub endpoint_hold_ms_delta: i32,
    /// Whether verbose spoken confirmations are allowed.
    pub verbose_spoken_feedback: bool,
    /// Hint to switch local models to 0-VRAM Eco tier so GPU memory stays free for games.
    pub prefer_zero_vram_eco: bool,
    /// Whether non-urgent visual popups / toasts are permitted.
    pub allow_non_urgent_popups: bool,
    /// Hard hint to avoid stealing foreground window focus.
    pub prevent_focus_steal: bool,
    /// Force-mute outgoing TTS speech (always `true` in `Meeting`).
    pub mute_tts: bool,
    /// Force-mute UI earcons / chimes (always `true` in `Meeting`).
    pub mute_earcons: bool,
    /// Suppress open-mic automatic wake/trigger and require explicit hotkey (always `true` in `Meeting`).
    pub suppress_open_mic_auto_trigger: bool,
    /// Preferred early-commit window (ms) for fast media commands (`Some(120)` in `Media`).
    pub fast_media_commit_ms: Option<u32>,
    /// Explicit invariant declaration: context routing NEVER relaxes safety gates or privacy rules.
    pub never_relaxes_safety: bool,
}

impl ProfileDirectives {
    /// Verify that all safety invariants hold for this directive set.
    pub const fn safety_invariants_hold(&self) -> bool {
        if !self.never_relaxes_safety {
            return false;
        }
        if matches!(self.profile, ContextProfile::Meeting) {
            return self.mute_tts
                && self.mute_earcons
                && self.suppress_open_mic_auto_trigger
                && !self.allow_non_urgent_popups
                && !self.verbose_spoken_feedback
                && self.prevent_focus_steal;
        }
        true
    }

    pub fn to_json(&self) -> Value {
        json!({
            "profile": self.profile.as_str(),
            "technical_lexicon_boost": self.technical_lexicon_boost,
            "endpoint_hold_ms_delta": self.endpoint_hold_ms_delta,
            "verbose_spoken_feedback": self.verbose_spoken_feedback,
            "prefer_zero_vram_eco": self.prefer_zero_vram_eco,
            "allow_non_urgent_popups": self.allow_non_urgent_popups,
            "prevent_focus_steal": self.prevent_focus_steal,
            "mute_tts": self.mute_tts,
            "mute_earcons": self.mute_earcons,
            "suppress_open_mic_auto_trigger": self.suppress_open_mic_auto_trigger,
            "fast_media_commit_ms": self.fast_media_commit_ms,
            "never_relaxes_safety": self.never_relaxes_safety,
        })
    }
}

/// Result of routing an [`InstantContextSnapshot`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ProfileDecision {
    pub profile: ContextProfile,
    pub directives: ProfileDirectives,
    pub reason: &'static str,
}

/// Return the canonical immutable [`ProfileDirectives`] for a given [`ContextProfile`].
pub const fn directives_for(profile: ContextProfile) -> ProfileDirectives {
    match profile {
        ContextProfile::Default => ProfileDirectives {
            profile: ContextProfile::Default,
            technical_lexicon_boost: 1.0,
            endpoint_hold_ms_delta: 0,
            verbose_spoken_feedback: true,
            prefer_zero_vram_eco: false,
            allow_non_urgent_popups: true,
            prevent_focus_steal: false,
            mute_tts: false,
            mute_earcons: false,
            suppress_open_mic_auto_trigger: false,
            fast_media_commit_ms: None,
            never_relaxes_safety: true,
        },
        ContextProfile::Coding => ProfileDirectives {
            profile: ContextProfile::Coding,
            technical_lexicon_boost: 1.5,
            endpoint_hold_ms_delta: 280,
            verbose_spoken_feedback: false,
            prefer_zero_vram_eco: false,
            allow_non_urgent_popups: true,
            prevent_focus_steal: false,
            mute_tts: false,
            mute_earcons: false,
            suppress_open_mic_auto_trigger: false,
            fast_media_commit_ms: None,
            never_relaxes_safety: true,
        },
        ContextProfile::Gaming => ProfileDirectives {
            profile: ContextProfile::Gaming,
            technical_lexicon_boost: 1.0,
            endpoint_hold_ms_delta: 0,
            verbose_spoken_feedback: false,
            prefer_zero_vram_eco: true,
            allow_non_urgent_popups: false,
            prevent_focus_steal: true,
            mute_tts: false,
            mute_earcons: false,
            suppress_open_mic_auto_trigger: false,
            fast_media_commit_ms: None,
            never_relaxes_safety: true,
        },
        ContextProfile::Meeting => ProfileDirectives {
            profile: ContextProfile::Meeting,
            technical_lexicon_boost: 1.0,
            endpoint_hold_ms_delta: 0,
            verbose_spoken_feedback: false,
            prefer_zero_vram_eco: false,
            allow_non_urgent_popups: false,
            prevent_focus_steal: true,
            mute_tts: true,
            mute_earcons: true,
            suppress_open_mic_auto_trigger: true,
            fast_media_commit_ms: None,
            never_relaxes_safety: true,
        },
        ContextProfile::Media => ProfileDirectives {
            profile: ContextProfile::Media,
            technical_lexicon_boost: 1.0,
            endpoint_hold_ms_delta: 0,
            verbose_spoken_feedback: false,
            prefer_zero_vram_eco: false,
            allow_non_urgent_popups: true,
            prevent_focus_steal: false,
            mute_tts: false,
            mute_earcons: false,
            suppress_open_mic_auto_trigger: false,
            fast_media_commit_ms: Some(120),
            never_relaxes_safety: true,
        },
    }
}

/// Deterministically classify the instantaneous snapshot into one of the five profiles.
pub fn classify_profile(snapshot: &InstantContextSnapshot) -> ContextProfile {
    route_profile(snapshot).profile
}

/// Deterministically route an instantaneous snapshot to its profile, directives, and reason.
///
/// Strict precedence: `Meeting > Gaming > Coding > Media > Default`.
pub fn route_profile(snapshot: &InstantContextSnapshot) -> ProfileDecision {
    let proc_norm = normalize_process(&snapshot.foreground_process);
    let title_lower = snapshot.window_title.trim().to_lowercase();

    // 1. Meeting (highest priority: always tighten interruptions first to prevent audio leaks).
    if let Some(reason) = detect_meeting(&proc_norm, &title_lower, snapshot.mic_in_use_by_comms) {
        return ProfileDecision {
            profile: ContextProfile::Meeting,
            directives: directives_for(ContextProfile::Meeting),
            reason,
        };
    }

    // 2. Gaming (exclusive 3D fullscreen or recognized game process in fullscreen).
    if let Some(reason) = detect_gaming(
        &proc_norm,
        &title_lower,
        snapshot.is_fullscreen,
        snapshot.is_exclusive_3d_fullscreen,
    ) {
        return ProfileDecision {
            profile: ContextProfile::Gaming,
            directives: directives_for(ContextProfile::Gaming),
            reason,
        };
    }

    // 3. Coding (IDEs, code editors, terminals).
    if let Some(reason) = detect_coding(&proc_norm, &title_lower) {
        return ProfileDecision {
            profile: ContextProfile::Coding,
            directives: directives_for(ContextProfile::Coding),
            reason,
        };
    }

    // 4. Media (dedicated players or active playback in media sites).
    if let Some(reason) = detect_media(&proc_norm, &title_lower, snapshot.media_playing) {
        return ProfileDecision {
            profile: ContextProfile::Media,
            directives: directives_for(ContextProfile::Media),
            reason,
        };
    }

    ProfileDecision {
        profile: ContextProfile::Default,
        directives: directives_for(ContextProfile::Default),
        reason: "default_balanced",
    }
}

fn normalize_process(raw: &str) -> String {
    let trimmed = raw.trim();
    let basename = trimmed
        .rsplit(|c| c == '\\' || c == '/')
        .next()
        .unwrap_or(trimmed);
    let lower = basename.to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

fn detect_meeting(proc: &str, title: &str, mic_in_use_by_comms: bool) -> Option<&'static str> {
    const DEDICATED_MEETING_PROCS: &[&str] = &[
        "wemeetapp",
        "wemeet",
        "tencentmeeting",
        "zoom",
        "cpthost",
        "ms-teams",
        "teams",
        "msteams",
        "webex",
        "ciscowebex",
        "gotomeeting",
        "voovmeeting",
    ];
    if DEDICATED_MEETING_PROCS.contains(&proc) {
        return Some("meeting_process_foreground");
    }

    // Comms / workspace suites (Feishu, Lark, DingTalk, Discord, Slack, WeChat) when mic is active
    // or the window title explicitly indicates an ongoing meeting/call.
    const COMMS_PROCS: &[&str] = &[
        "feishu",
        "lark",
        "dingtalk",
        "discord",
        "slack",
        "wechat",
        "weixin",
        "qq",
        "skype",
    ];
    const MEETING_TITLE_CUES: &[&str] = &[
        "腾讯会议",
        "飞书会议",
        "钉钉会议",
        "视频会议",
        "语音通话",
        "视频通话",
        "zoom meeting",
        "google meet",
        "meet - ",
        "microsoft teams",
        "teams meeting",
        "huddle",
        "voice connected",
    ];

    if mic_in_use_by_comms {
        if COMMS_PROCS.contains(&proc) || is_browser(proc) || MEETING_TITLE_CUES.iter().any(|c| title.contains(c)) {
            return Some("comms_mic_active");
        }
        // Even if the user switched to another app (e.g. VS Code or browser) while a system
        // communications mic session is live, keep Meeting tightening active to prevent TTS leaks!
        return Some("system_comms_mic_active");
    }

    if (COMMS_PROCS.contains(&proc) || is_browser(proc))
        && MEETING_TITLE_CUES.iter().any(|c| title.contains(c))
    {
        return Some("meeting_title_detected");
    }

    None
}

fn detect_gaming(
    proc: &str,
    title: &str,
    is_fullscreen: bool,
    is_exclusive_3d_fullscreen: bool,
) -> Option<&'static str> {
    if is_exclusive_3d_fullscreen {
        return Some("exclusive_3d_fullscreen");
    }

    const KNOWN_GAME_PROCS: &[&str] = &[
        "genshinimpact",
        "yuanshen",
        "starrail",
        "zenlesszonezero",
        "valorant-win64-shipping",
        "valorant",
        "cs2",
        "csgo",
        "dota2",
        "leagueoflegends",
        "league of legends",
        "overwatch",
        "cyberpunk2077",
        "eldenring",
        "b1-win64-shipping",
        "blackmythwukong",
        "r5apex",
        "tslgame",
        "fortniteclient-win64-shipping",
        "wow",
        "ffxiv_dx11",
        "witcher3",
        "gta5",
        "rdr2",
        "baldur's gate 3",
        "bg3",
        "bg3_dx11",
        "palworld-win64-shipping",
        "helldivers2",
        "monsterhunterwilds",
        "destiny2",
        "warframe.x64",
        "naraka",
        "minecraft",
    ];
    if KNOWN_GAME_PROCS.contains(&proc) {
        return Some("known_game_process");
    }

    if is_fullscreen
        && (proc.ends_with("-win64-shipping")
            || proc.ends_with("game")
            || (proc == "javaw" && title.contains("minecraft")))
    {
        return Some("fullscreen_game_engine");
    }

    None
}

fn detect_coding(proc: &str, title: &str) -> Option<&'static str> {
    const CODING_PROCS: &[&str] = &[
        "code",
        "code - insiders",
        "cursor",
        "windsurf",
        "antigravity",
        "idea64",
        "idea",
        "pycharm64",
        "pycharm",
        "clion64",
        "clion",
        "rustrover64",
        "rustrover",
        "webstorm64",
        "webstorm",
        "goland64",
        "goland",
        "rider64",
        "rider",
        "phpstorm64",
        "datagrip64",
        "devenv",
        "windowsterminal",
        "wt",
        "nvim",
        "neovim",
        "vim",
        "gvim",
        "zed",
        "sublime_text",
        "alacritty",
        "wezterm-gui",
        "kitty",
        "pwsh",
        "powershell",
        "cmd",
        "mintty",
    ];
    if CODING_PROCS.contains(&proc) {
        return Some("coding_ide_or_terminal");
    }
    if is_browser(proc)
        && (title.contains("github codespaces")
            || title.contains("vscode.dev")
            || title.contains("visual studio code"))
    {
        return Some("web_ide_detected");
    }
    None
}

fn detect_media(proc: &str, title: &str, media_playing: bool) -> Option<&'static str> {
    const MEDIA_PROCS: &[&str] = &[
        "potplayermini64",
        "potplayermini",
        "potplayer",
        "cloudmusic",
        "qqmusic",
        "vlc",
        "spotify",
        "mpv",
        "foobar2000",
        "applemusic",
        "kugou",
        "kuwomusic",
        "qqlive",
        "iqiyi",
        "qyclient",
        "youku",
        "bilibili",
        "wmplayer",
        "music.ui",
    ];
    if MEDIA_PROCS.contains(&proc) {
        return Some("media_player_foreground");
    }

    const MEDIA_TITLE_CUES: &[&str] = &[
        "bilibili",
        "哔哩哔哩",
        "youtube",
        "网易云音乐",
        "qq音乐",
        "spotify",
        "netflix",
        "twitch",
        "爱奇艺",
        "腾讯视频",
        "优酷",
    ];
    if is_browser(proc) && MEDIA_TITLE_CUES.iter().any(|c| title.contains(c)) {
        return Some("media_site_foreground");
    }
    if media_playing && is_browser(proc) {
        return Some("browser_media_playing");
    }

    None
}

fn is_browser(proc: &str) -> bool {
    matches!(
        proc,
        "chrome" | "msedge" | "firefox" | "brave" | "opera" | "vivaldi" | "arc" | "chromium"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routes_all_five_profiles_accurately() {
        // Default
        let def = route_profile(&InstantContextSnapshot::new("explorer.exe", "Downloads"));
        assert_eq!(def.profile, ContextProfile::Default);
        assert!(def.directives.never_relaxes_safety);
        assert!(def.directives.safety_invariants_hold());

        // Coding
        for (proc, title) in [
            ("Code.exe", "hover_anchor.rs - kalino - Visual Studio Code"),
            ("Cursor.exe", "main.rs - Cursor"),
            ("rustrover64.exe", "kalino"),
            ("WindowsTerminal.exe", "pwsh"),
            ("nvim.exe", "init.lua"),
        ] {
            let dec = route_profile(&InstantContextSnapshot::new(proc, title));
            assert_eq!(dec.profile, ContextProfile::Coding, "expected Coding for {proc}");
            assert!(dec.directives.technical_lexicon_boost > 1.0);
            assert!(dec.directives.endpoint_hold_ms_delta > 0);
            assert!(!dec.directives.verbose_spoken_feedback);
            assert!(dec.directives.never_relaxes_safety);
        }

        // Gaming
        let mut game_snap = InstantContextSnapshot::new("Cyberpunk2077.exe", "Cyberpunk 2077");
        game_snap.is_fullscreen = true;
        let game = route_profile(&game_snap);
        assert_eq!(game.profile, ContextProfile::Gaming);
        assert!(game.directives.prefer_zero_vram_eco);
        assert!(!game.directives.allow_non_urgent_popups);
        assert!(game.directives.prevent_focus_steal);
        assert!(game.directives.never_relaxes_safety);

        // Fullscreen 3D unknown process -> Gaming, while fullscreen browser -> NOT Gaming.
        let mut d3d = InstantContextSnapshot::new("MyIndieGame.exe", "Game");
        d3d.is_exclusive_3d_fullscreen = true;
        assert_eq!(classify_profile(&d3d), ContextProfile::Gaming);

        let mut fs_browser = InstantContextSnapshot::new("chrome.exe", "Rust Docs");
        fs_browser.is_fullscreen = true;
        assert_eq!(classify_profile(&fs_browser), ContextProfile::Default);

        // Meeting
        for (proc, title, mic) in [
            ("wemeetapp.exe", "腾讯会议", false),
            ("Zoom.exe", "Zoom Meeting", true),
            ("ms-teams.exe", "Daily Standup", true),
            ("Feishu.exe", "飞书会议 - 架构评审", true),
            ("Discord.exe", "General", true),
        ] {
            let mut snap = InstantContextSnapshot::new(proc, title);
            snap.mic_in_use_by_comms = mic;
            let dec = route_profile(&snap);
            assert_eq!(dec.profile, ContextProfile::Meeting, "expected Meeting for {proc}");
            assert!(dec.directives.mute_tts);
            assert!(dec.directives.mute_earcons);
            assert!(dec.directives.suppress_open_mic_auto_trigger);
            assert!(!dec.directives.allow_non_urgent_popups);
            assert!(dec.directives.prevent_focus_steal);
            assert!(dec.directives.safety_invariants_hold());
        }

        // Media
        for (proc, title, playing) in [
            ("PotPlayerMini64.exe", "movie.mkv", true),
            ("cloudmusic.exe", "网易云音乐", true),
            ("QQMusic.exe", "QQ音乐", true),
            ("msedge.exe", "Rust Conf - Bilibili", true),
            ("chrome.exe", "Lofi Radio - YouTube", true),
        ] {
            let mut snap = InstantContextSnapshot::new(proc, title);
            snap.media_playing = playing;
            let dec = route_profile(&snap);
            assert_eq!(dec.profile, ContextProfile::Media, "expected Media for {proc}");
            assert_eq!(dec.directives.fast_media_commit_ms, Some(120));
            assert!(dec.directives.never_relaxes_safety);
        }
    }

    #[test]
    fn meeting_comms_mic_overrides_coding_and_gaming_to_prevent_leaks() {
        let mut coding_in_meeting = InstantContextSnapshot::new("Code.exe", "dictation.rs");
        coding_in_meeting.mic_in_use_by_comms = true;
        let dec = route_profile(&coding_in_meeting);
        assert_eq!(dec.profile, ContextProfile::Meeting);
        assert!(dec.directives.mute_tts);
        assert!(dec.directives.mute_earcons);
        assert!(dec.directives.suppress_open_mic_auto_trigger);

        let mut gaming_in_call = InstantContextSnapshot::new("cs2.exe", "Counter-Strike 2");
        gaming_in_call.is_fullscreen = true;
        gaming_in_call.mic_in_use_by_comms = true;
        assert_eq!(classify_profile(&gaming_in_call), ContextProfile::Meeting);
    }

    #[test]
    fn every_profile_preserves_safety_invariants_and_serializes_cleanly() {
        for profile in [
            ContextProfile::Default,
            ContextProfile::Coding,
            ContextProfile::Gaming,
            ContextProfile::Meeting,
            ContextProfile::Media,
        ] {
            let d = directives_for(profile);
            assert!(d.never_relaxes_safety);
            assert!(d.safety_invariants_hold());
            let j = d.to_json();
            assert_eq!(j["profile"], profile.as_str());
            assert_eq!(j["never_relaxes_safety"], true);
        }
    }
}
