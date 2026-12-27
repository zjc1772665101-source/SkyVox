//! Pure-Rust Chinese / mixed Chinese-English dictation post-processing engine.
//!
//! Zero GPU / ML dependencies. Provides:
//! - Conservative filler smoothing and spoken self-correction ("约在5点，不对，改成6点" -> "约在6点",
//!   "发给张三，不是，发给李四" -> "发给李四") without corrupting normal prose;
//! - Personal proper-noun lexicon with per-application overrides (`Code.exe`, `WeChat.exe`, etc.)
//!   and contextual Zipformer2 hotword list synthesis from active window title and selection;
//! - Mode-gated Snippets expansion (active only in explicit dictation mode, disabled in command mode);
//! - Full JSON persistence that gracefully falls back to defaults when the file does not yet exist.

use crate::phonetic::{PhoneticCorrector, ScreenContext};
use crate::words::{context as build_words_context, HOT_LIMIT};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;

/// Operating mode controlling whether dictation-only transforms (such as Snippets) run.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DictationMode {
    /// Free-form text dictation: smoothing, lexicon, and optional Snippets expansion.
    Dictation,
    /// Desktop command mode: smoothing and lexicon run, Snippets are strictly suppressed.
    Command,
}

/// Runtime context supplied alongside a transcript for app-specific lexicon & hotword generation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DictationContext {
    pub app_name: Option<String>,
    pub window_title: Option<String>,
    pub selection: Option<String>,
}

/// Personal proper-noun lexicon with global terms and per-application overrides.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Lexicon {
    /// Global replacements: spoken/misrecognized form -> canonical proper noun.
    pub global: BTreeMap<String, String>,
    /// Per-app replacements keyed by executable/app name (e.g. `"Code.exe"`, `"WeChat.exe"`).
    pub per_app: BTreeMap<String, BTreeMap<String, String>>,
    /// Extra preferred hotwords boosted in every app.
    pub hotwords: Vec<String>,
    /// Extra preferred hotwords boosted only for specific apps.
    pub app_hotwords: BTreeMap<String, Vec<String>>,
}

impl Lexicon {
    pub fn add_global(&mut self, spoken: impl Into<String>, canonical: impl Into<String>) {
        let s = spoken.into().trim().to_string();
        let c = canonical.into().trim().to_string();
        if !s.is_empty() && !c.is_empty() {
            self.global.insert(s, c);
        }
    }

    pub fn add_for_app(
        &mut self,
        app: impl Into<String>,
        spoken: impl Into<String>,
        canonical: impl Into<String>,
    ) {
        let a = app.into().trim().to_string();
        let s = spoken.into().trim().to_string();
        let c = canonical.into().trim().to_string();
        if !a.is_empty() && !s.is_empty() && !c.is_empty() {
            self.per_app.entry(a).or_default().insert(s, c);
        }
    }

    /// Collect merged replacement rules for `app_name` (per-app overrides win over global),
    /// ordered longest-source-first to avoid short prefixes stealing longer matches.
    pub fn effective_entries(&self, app_name: Option<&str>) -> Vec<(String, String)> {
        let mut merged: BTreeMap<String, (String, String)> = BTreeMap::new();
        for (k, v) in &self.global {
            merged.insert(k.to_lowercase(), (k.clone(), v.clone()));
        }
        if let Some(app) = app_name {
            for (stored_app, entries) in &self.per_app {
                if app_matches(stored_app, app) {
                    for (k, v) in entries {
                        merged.insert(k.to_lowercase(), (k.clone(), v.clone()));
                    }
                }
            }
        }
        let mut list: Vec<(String, String)> = merged.into_values().collect();
        list.sort_by(|a, b| {
            b.0.chars()
                .count()
                .cmp(&a.0.chars().count())
                .then_with(|| a.0.cmp(&b.0))
        });
        list
    }

    /// Apply lexicon replacements for the given application.
    pub fn apply(&self, text: &str, app_name: Option<&str>) -> String {
        let entries = self.effective_entries(app_name);
        if entries.is_empty() || text.is_empty() {
            return text.to_string();
        }
        let mut current = text.to_string();
        for (spoken, canonical) in &entries {
            current = replace_term(&current, spoken, canonical);
        }
        current
    }

    /// Synthesize a deduplicated, bounded hotword list for Zipformer2 contextual biasing,
    /// combining active selection, per-app lexicon/hotwords, window title keywords, and global lexicon.
    pub fn build_zipformer_hotwords(
        &self,
        app_name: Option<&str>,
        window_title: Option<&str>,
        selection: Option<&str>,
        max_words: usize,
    ) -> Vec<String> {
        let limit = max_words.min(HOT_LIMIT);
        if limit == 0 {
            return Vec::new();
        }
        let mut out: Vec<String> = Vec::with_capacity(limit);
        let push_unique = |out: &mut Vec<String>, candidate: &str| {
            let trimmed = candidate.trim();
            if trimmed.chars().count() < 2 || trimmed.chars().count() > 32 {
                return;
            }
            if out.len() >= limit {
                return;
            }
            if !out.iter().any(|existing| existing.eq_ignore_ascii_case(trimmed)) {
                out.push(trimmed.to_string());
            }
        };

        // 1. Active selection keywords (highest contextual relevance).
        if let Some(sel) = selection {
            for kw in extract_context_keywords(sel) {
                push_unique(&mut out, &kw);
            }
        }

        // 2. Per-app lexicon canonical targets and explicit app hotwords.
        if let Some(app) = app_name {
            for (stored_app, entries) in &self.per_app {
                if app_matches(stored_app, app) {
                    for canonical in entries.values() {
                        push_unique(&mut out, canonical);
                    }
                }
            }
            for (stored_app, words) in &self.app_hotwords {
                if app_matches(stored_app, app) {
                    for w in words {
                        push_unique(&mut out, w);
                    }
                }
            }
        }

        // 3. Active window title keywords.
        if let Some(title) = window_title {
            for kw in extract_context_keywords(title) {
                push_unique(&mut out, &kw);
            }
        }

        // 4. Global lexicon canonical targets and global hotwords.
        for canonical in self.global.values() {
            push_unique(&mut out, canonical);
        }
        for w in &self.hotwords {
            push_unique(&mut out, w);
        }

        out
    }

    /// Format hotwords directly into the `words::context(...)` prompt string consumed by Zipformer2.
    pub fn build_zipformer_context(
        &self,
        app_name: Option<&str>,
        window_title: Option<&str>,
        selection: Option<&str>,
    ) -> String {
        let words = self.build_zipformer_hotwords(app_name, window_title, selection, HOT_LIMIT);
        build_words_context(words.iter().map(String::as_str))
    }

    pub fn to_json(&self) -> Value {
        let mut per_app_map = Map::new();
        for (app, entries) in &self.per_app {
            let mut inner = Map::new();
            for (k, v) in entries {
                inner.insert(k.clone(), Value::String(v.clone()));
            }
            per_app_map.insert(app.clone(), Value::Object(inner));
        }

        let mut app_hw_map = Map::new();
        for (app, words) in &self.app_hotwords {
            app_hw_map.insert(app.clone(), json!(words));
        }

        let mut global_map = Map::new();
        for (k, v) in &self.global {
            global_map.insert(k.clone(), Value::String(v.clone()));
        }

        json!({
            "global": Value::Object(global_map),
            "per_app": Value::Object(per_app_map),
            "hotwords": self.hotwords,
            "app_hotwords": Value::Object(app_hw_map),
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let mut lex = Self::default();
        let Some(obj) = v.as_object() else {
            return lex;
        };
        if let Some(global) = obj.get("global").and_then(Value::as_object) {
            for (k, val) in global {
                if let Some(s) = val.as_str() {
                    lex.add_global(k, s);
                }
            }
        }
        if let Some(per_app) = obj.get("per_app").and_then(Value::as_object) {
            for (app, entries) in per_app {
                if let Some(map) = entries.as_object() {
                    for (k, val) in map {
                        if let Some(s) = val.as_str() {
                            lex.add_for_app(app, k, s);
                        }
                    }
                }
            }
        }
        if let Some(hw) = obj.get("hotwords").and_then(Value::as_array) {
            lex.hotwords = hw
                .iter()
                .filter_map(Value::as_str)
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .collect();
        }
        if let Some(app_hw) = obj.get("app_hotwords").and_then(Value::as_object) {
            for (app, arr) in app_hw {
                if let Some(items) = arr.as_array() {
                    let words: Vec<String> = items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    if !words.is_empty() {
                        lex.app_hotwords.insert(app.clone(), words);
                    }
                }
            }
        }
        lex
    }
}

/// Persistent configuration for [`DictationProcessor`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DictationConfig {
    pub enable_smoothing: bool,
    pub enable_self_correction: bool,
    pub enable_phonetic_correction: bool,
    pub snippets_enabled: bool,
    pub lexicon: Lexicon,
    pub snippets: BTreeMap<String, String>,
}

impl Default for DictationConfig {
    fn default() -> Self {
        Self {
            enable_smoothing: true,
            enable_self_correction: true,
            enable_phonetic_correction: true,
            snippets_enabled: true,
            lexicon: Lexicon::default(),
            snippets: BTreeMap::new(),
        }
    }
}

impl DictationConfig {
    pub fn add_snippet(&mut self, trigger: impl Into<String>, expansion: impl Into<String>) {
        let t = trigger.into().trim().to_string();
        let e = expansion.into();
        if !t.is_empty() {
            self.snippets.insert(t, e);
        }
    }

    pub fn to_json(&self) -> Value {
        let mut snippets_map = Map::new();
        for (k, v) in &self.snippets {
            snippets_map.insert(k.clone(), Value::String(v.clone()));
        }
        json!({
            "enable_smoothing": self.enable_smoothing,
            "enable_self_correction": self.enable_self_correction,
            "enable_phonetic_correction": self.enable_phonetic_correction,
            "snippets_enabled": self.snippets_enabled,
            "lexicon": self.lexicon.to_json(),
            "snippets": Value::Object(snippets_map),
        })
    }

    pub fn from_json(v: &Value) -> Self {
        let mut cfg = Self::default();
        let Some(obj) = v.as_object() else {
            return cfg;
        };
        if let Some(b) = obj.get("enable_smoothing").and_then(Value::as_bool) {
            cfg.enable_smoothing = b;
        }
        if let Some(b) = obj.get("enable_self_correction").and_then(Value::as_bool) {
            cfg.enable_self_correction = b;
        }
        if let Some(b) = obj.get("enable_phonetic_correction").and_then(Value::as_bool) {
            cfg.enable_phonetic_correction = b;
        }
        if let Some(b) = obj.get("snippets_enabled").and_then(Value::as_bool) {
            cfg.snippets_enabled = b;
        }
        if let Some(lex) = obj.get("lexicon") {
            cfg.lexicon = Lexicon::from_json(lex);
        }
        if let Some(snips) = obj.get("snippets").and_then(Value::as_object) {
            for (k, val) in snips {
                if let Some(s) = val.as_str() {
                    cfg.add_snippet(k, s);
                }
            }
        }
        cfg
    }

    /// Load JSON config from disk, returning `Ok(Default)` when the file does not exist yet.
    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        match fs::read_to_string(path) {
            Ok(raw) => {
                let v: Value = serde_json::from_str(&raw)
                    .map_err(|e| format!("failed to parse dictation config {}: {e}", path.display()))?;
                if !v.is_object() {
                    return Err(format!("dictation config {} must be a JSON object", path.display()));
                }
                Ok(Self::from_json(&v))
            }
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("failed to read dictation config {}: {e}", path.display())),
        }
    }

    /// Save JSON config to disk, creating parent directories if needed.
    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                fs::create_dir_all(parent)
                    .map_err(|e| format!("failed to create dir {}: {e}", parent.display()))?;
            }
        }
        let body = serde_json::to_string_pretty(&self.to_json())
            .map_err(|e| format!("failed to serialize dictation config: {e}"))?;
        fs::write(path, body).map_err(|e| format!("failed to write {}: {e}", path.display()))
    }
}

/// Pure-Rust dictation post-processor combining filler smoothing, spoken self-correction,
/// app-aware proper-noun lexicon, and mode-gated snippet expansion.
#[derive(Clone, Debug, Default)]
pub struct DictationProcessor {
    pub config: DictationConfig,
}

impl DictationProcessor {
    pub fn new(config: DictationConfig) -> Self {
        Self { config }
    }

    pub fn load_from_path(path: &Path) -> Result<Self, String> {
        DictationConfig::load_from_path(path).map(Self::new)
    }

    pub fn save_to_path(&self, path: &Path) -> Result<(), String> {
        self.config.save_to_path(path)
    }

    /// Run the full post-processing pipeline on a transcript.
    pub fn process(&self, text: &str, mode: DictationMode, ctx: &DictationContext) -> String {
        self.process_with_screen_hotwords(text, mode, ctx, &[])
    }

    /// Run the full post-processing pipeline with extra visible UIA hotwords for screen-grounded
    /// phonetic correction.
    pub fn process_with_screen_hotwords(
        &self,
        text: &str,
        mode: DictationMode,
        ctx: &DictationContext,
        screen_hotwords: &[String],
    ) -> String {
        let mut out = text.trim().to_string();
        if out.is_empty() {
            return out;
        }
        if self.config.enable_self_correction {
            out = apply_self_correction(&out);
        }
        if self.config.enable_smoothing {
            out = smooth_fillers(&out);
        }
        out = self.config.lexicon.apply(&out, ctx.app_name.as_deref());
        if self.config.enable_phonetic_correction {
            let screen_ctx = ScreenContext::from_dictation(ctx, &self.config.lexicon, screen_hotwords);
            if !screen_ctx.is_empty() {
                out = PhoneticCorrector::default().correct_text(&out, &screen_ctx);
            }
        }
        if mode == DictationMode::Dictation && self.config.snippets_enabled {
            out = expand_snippets(&out, &self.config.snippets);
        }
        normalize_spacing(&out)
    }

    /// Build a bounded Zipformer2 hotword list from active window/selection and lexicon.
    pub fn zipformer_hotwords(&self, ctx: &DictationContext, max_words: usize) -> Vec<String> {
        self.config.lexicon.build_zipformer_hotwords(
            ctx.app_name.as_deref(),
            ctx.window_title.as_deref(),
            ctx.selection.as_deref(),
            max_words,
        )
    }

    /// Build the `Hotwords: ...` context string ready to pass into Zipformer2.
    pub fn zipformer_context(&self, ctx: &DictationContext) -> String {
        self.config.lexicon.build_zipformer_context(
            ctx.app_name.as_deref(),
            ctx.window_title.as_deref(),
            ctx.selection.as_deref(),
        )
    }
}

fn app_matches(configured: &str, live: &str) -> bool {
    let norm = |s: &str| {
        let lower = s.trim().to_lowercase();
        lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
    };
    let a = norm(configured);
    let b = norm(live);
    !a.is_empty() && a == b
}

fn is_pause_punct(c: char) -> bool {
    matches!(
        c,
        ',' | '，' | '、' | '.' | '。' | ';' | '；' | ':' | '：' | '!' | '！' | '?' | '？' | '…' | '—' | '-'
    )
}

fn is_separator(c: char) -> bool {
    c.is_whitespace() || is_pause_punct(c)
}

fn is_cjk(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c)
}

/// Remove standalone Chinese/English hesitation fillers conservatively.
///
/// Only removes fillers that are separated by pause punctuation/whitespace or sit at utterance
/// boundaries, so normal words like "那个文件" or "金额" are never altered.
pub fn smooth_fillers(input: &str) -> String {
    const CN_FILLERS: &[&str] = &["就是说", "那个", "嗯", "呃", "额", "唔", "噢", "哦", "呐"];
    const EN_FILLERS: &[&str] = &["uhm", "umm", "hmm", "erm", "uh", "um", "hm"];

    let mut out = String::with_capacity(input.len());
    let mut rest = input.trim();
    let mut at_boundary = true;

    while !rest.is_empty() {
        if at_boundary {
            let mut matched_len: Option<usize> = None;

            for &f in CN_FILLERS {
                if let Some(after) = rest.strip_prefix(f) {
                    // Must be followed by end-of-string, pause punctuation, whitespace, or another CN filler.
                    let followed_by_sep = after.is_empty()
                        || after.chars().next().is_some_and(is_separator)
                        || CN_FILLERS.iter().any(|next_f| after.starts_with(next_f));
                    // Extra guard for "那个": never strip if immediately followed by a non-separator,
                    // non-filler content char (e.g., "那个文件").
                    if followed_by_sep {
                        matched_len = Some(f.len());
                        break;
                    }
                }
            }

            if matched_len.is_none() {
                let ascii_word_len = rest
                    .find(|c: char| !c.is_ascii_alphabetic())
                    .unwrap_or(rest.len());
                if ascii_word_len > 0 {
                    let word = &rest[..ascii_word_len];
                    let after = &rest[ascii_word_len..];
                    let followed_by_sep = after.is_empty() || after.chars().next().is_some_and(is_separator);
                    if followed_by_sep && EN_FILLERS.iter().any(|&f| word.eq_ignore_ascii_case(f)) {
                        matched_len = Some(ascii_word_len);
                    }
                }
            }

            if let Some(mlen) = matched_len {
                rest = &rest[mlen..];
                // Consume trailing commas/spaces immediately attached to the removed filler.
                while let Some(c) = rest.chars().next() {
                    if c.is_whitespace() || matches!(c, ',' | '，' | '、' | '…') {
                        rest = &rest[c.len_utf8()..];
                    } else {
                        break;
                    }
                }
                at_boundary = true;
                continue;
            }
        }

        let ch = rest.chars().next().unwrap();
        out.push(ch);
        rest = &rest[ch.len_utf8()..];
        at_boundary = is_separator(ch);
    }

    normalize_spacing(&out)
}

/// Apply conservative spoken self-correction for high-frequency Chinese repair patterns.
///
/// Examples:
/// - "约在5点，不对，改成6点" -> "约在6点"
/// - "发给张三，不是，发给李四" -> "发给李四"
/// - "明天去北京，不是，去上海" -> "明天去上海"
/// - "这个方案不对，需要再讨论" -> unchanged (commentary, not a repair)
pub fn apply_self_correction(input: &str) -> String {
    let mut current = input.trim().to_string();
    for _ in 0..4 {
        let Some(next) = apply_one_self_correction(&current) else {
            break;
        };
        if next == current {
            break;
        }
        current = next;
    }
    current
}

fn apply_one_self_correction(text: &str) -> Option<String> {
    const MARKERS: &[&str] = &[
        "说错了",
        "讲错了",
        "不对",
        "不是",
        "算了",
    ];
    const NON_REPAIR_FOLLOWERS: &[&str] = &[
        "需要", "因为", "所以", "但是", "不过", "而且", "可能", "如果", "只要", "的话", "吗", "吧",
    ];

    // Find a standalone repair marker preceded by pause/comma and followed by pause/comma.
    for &marker in MARKERS {
        let mut search_from = 0usize;
        while let Some(rel) = text[search_from..].find(marker) {
            let start = search_from + rel;
            let end = start + marker.len();
            search_from = end;

            let before_raw = &text[..start];
            let after_raw = &text[end..];

            let prev_char = before_raw.chars().next_back();
            let next_char = after_raw.chars().next();
            let prev_ok = prev_char.is_some_and(is_separator);
            let next_ok = next_char.is_some_and(is_separator)
                || after_raw.starts_with("改成")
                || after_raw.starts_with("换成")
                || after_raw.starts_with("改为")
                || after_raw.starts_with("应该是");
            if !prev_ok || !next_ok {
                continue;
            }

            let before = before_raw.trim_end_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '、' | ';' | '；'));
            let after_trimmed = after_raw.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, ',' | '，' | '、' | ';' | '；'));
            if before.is_empty() || after_trimmed.is_empty() {
                continue;
            }

            // Do not misinterpret commentary sentences like "这个方案不对，需要再讨论".
            if NON_REPAIR_FOLLOWERS.iter().any(|p| after_trimmed.starts_with(p)) {
                continue;
            }

            // Extract optional trailing clause after the repair segment (e.g. "约在5点，不对，改成6点，别忘了").
            let (repair_clause, tail) = split_first_clause(after_trimmed);

            let explicit_lead = ["改成", "换成", "改为", "换为", "应该是", "我是说", "其实是", "是"]
                .iter()
                .find(|&&lead| repair_clause.starts_with(lead))
                .copied();
            let replacement = match explicit_lead {
                Some(lead) => repair_clause[lead.len()..].trim_start_matches(|c: char| c.is_whitespace() || c == '，' || c == ','),
                None => repair_clause,
            };
            if replacement.is_empty() {
                continue;
            }

            // Strategy 1: Shared action/verb prefix in `before` and `repair_clause` (e.g. "发给张三" + "发给李四").
            if let Some(merged) = merge_by_shared_prefix(before, repair_clause) {
                return Some(format!("{merged}{tail}"));
            }
            if explicit_lead.is_some() {
                if let Some(merged) = merge_by_shared_prefix(before, replacement) {
                    return Some(format!("{merged}{tail}"));
                }
            }

            // Strategy 2: Matching trailing quantity/time unit or numeric value (e.g. "约在5点" + "6点").
            if let Some(merged) = merge_by_trailing_value(before, replacement) {
                return Some(format!("{merged}{tail}"));
            }

            // Strategy 3: Shared suffix alignment (e.g. "我们明天开会" + "后天开会" -> "我们后天开会").
            if let Some(merged) = merge_by_shared_suffix(before, replacement) {
                return Some(format!("{merged}{tail}"));
            }

            // Strategy 4: Explicit "改成/换成" followed by a short noun phrase replacing the tail of `before`.
            if matches!(explicit_lead, Some("改成" | "换成" | "改为" | "换为")) {
                if let Some(merged) = merge_by_explicit_replace(before, replacement) {
                    return Some(format!("{merged}{tail}"));
                }
            }
        }
    }

    None
}

fn split_first_clause(s: &str) -> (&str, &str) {
    for (idx, ch) in s.char_indices() {
        if matches!(ch, '，' | ',' | '。' | '!' | '！' | '?' | '？' | ';' | '；') {
            return (&s[..idx], &s[idx..]);
        }
    }
    (s, "")
}

fn merge_by_shared_prefix(before: &str, after: &str) -> Option<String> {
    let after_chars: Vec<(usize, char)> = after.char_indices().collect();
    let max_pref = after_chars.len().min(6);
    // Try longest matching prefix down to 1 CJK char (e.g., "去") or >= 2 chars (e.g., "发给", "打开").
    for pref_chars in (1..=max_pref).rev() {
        let byte_end = after_chars
            .get(pref_chars)
            .map(|&(i, _)| i)
            .unwrap_or(after.len());
        let prefix = &after[..byte_end];
        if pref_chars == 1 {
            let c = after_chars[0].1;
            if !matches!(c, '去' | '到' | '在' | '给' | '看' | '找' | '开' | '写' | '发' | '买' | '叫') {
                continue;
            }
        }
        // Must have distinct replacement content after the shared prefix.
        if byte_end >= after.len() {
            continue;
        }
        if let Some(pos) = before.rfind(prefix) {
            let old_rest = &before[pos + prefix.len()..];
            if !old_rest.is_empty() && old_rest != &after[byte_end..] {
                return Some(format!("{}{}", &before[..pos], after));
            }
        }
    }
    None
}

fn is_value_char(c: char) -> bool {
    c.is_ascii_digit()
        || matches!(
            c,
            '零' | '〇' | '一' | '二' | '两' | '三' | '四' | '五' | '六' | '七' | '八' | '九'
                | '十' | '百' | '千' | '万' | '半' | '.' | ':' | '：'
        )
}

fn merge_by_trailing_value(before: &str, replacement: &str) -> Option<String> {
    const UNITS: &[&str] = &[
        "点钟", "点半", "分钟", "小时", "星期", "点", "分", "秒", "号", "日", "月", "年", "周",
        "天", "元", "块", "万", "千", "个", "件", "份", "次", "页", "行", "%",
    ];

    for &unit in UNITS {
        if let Some(rep_num) = replacement.strip_suffix(unit) {
            if rep_num.is_empty() || !rep_num.chars().all(is_value_char) {
                continue;
            }
            // Match either exact unit or compatible clock unit ("点半"/"点钟"/"点") at end of `before`.
            let compat_units: &[&str] = if matches!(unit, "点" | "点半" | "点钟") {
                &["点钟", "点半", "点"]
            } else {
                std::slice::from_ref(&unit)
            };
            for &bu in compat_units {
                if let Some(before_without_unit) = before.strip_suffix(bu) {
                    let trimmed_head = before_without_unit.trim_end_matches(is_value_char);
                    if trimmed_head.len() < before_without_unit.len() {
                        return Some(format!("{trimmed_head}{replacement}"));
                    }
                }
            }
        }
    }

    // Pure numeric replacement (e.g. "改成200" after "设为100").
    if !replacement.is_empty() && replacement.chars().all(is_value_char) {
        let trimmed_head = before.trim_end_matches(is_value_char);
        if trimmed_head.len() < before.len() {
            return Some(format!("{trimmed_head}{replacement}"));
        }
    }

    None
}

fn merge_by_shared_suffix(before: &str, replacement: &str) -> Option<String> {
    let b_chars: Vec<char> = before.chars().collect();
    let r_chars: Vec<char> = replacement.chars().collect();
    let mut suf = 0usize;
    while suf < b_chars.len()
        && suf < r_chars.len()
        && b_chars[b_chars.len() - 1 - suf] == r_chars[r_chars.len() - 1 - suf]
    {
        suf += 1;
    }
    if suf == 0 || suf == r_chars.len() || suf == b_chars.len() {
        return None;
    }
    let suf_str: String = r_chars[r_chars.len() - suf..].iter().collect();
    let suf_has_cjk = suf_str.chars().any(is_cjk);
    if !suf_has_cjk && suf < 3 {
        return None;
    }

    let rep_head_len = r_chars.len() - suf;
    let before_head_len = b_chars.len() - suf;
    if rep_head_len > before_head_len {
        return None;
    }
    let keep_len = before_head_len - rep_head_len;
    let kept: String = b_chars[..keep_len].iter().collect();
    Some(format!("{kept}{replacement}"))
}

fn merge_by_explicit_replace(before: &str, replacement: &str) -> Option<String> {
    let rep_len = replacement.chars().count();
    let before_chars: Vec<char> = before.chars().collect();
    if rep_len == 0 || rep_len > 8 || before_chars.len() < rep_len {
        return None;
    }
    // Look for common anchor verbs right before the replaced tail.
    for anchor in ["发给", "改成", "换成", "约在", "打开", "名为", "叫", "选", "用", "去", "到", "为", "是"] {
        if let Some(pos) = before.rfind(anchor) {
            let after_anchor = &before[pos + anchor.len()..];
            let old_len = after_anchor.chars().count();
            if old_len >= 1 && old_len <= 8 {
                return Some(format!("{}{}", &before[..pos + anchor.len()], replacement));
            }
        }
    }
    None
}

fn replace_term(text: &str, spoken: &str, canonical: &str) -> String {
    if spoken.is_empty() || spoken == canonical {
        return text.to_string();
    }
    let ascii_word = spoken.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    if !ascii_word {
        return text.replace(spoken, canonical);
    }

    // Case-insensitive word-boundary match for ASCII terms (e.g. "skyvox" -> "SkyVox",
    // without corrupting "digital" when replacing "git").
    let text_bytes = text.as_bytes();
    let needle = spoken.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0usize;
    while i < text.len() {
        if i + needle.len() <= text.len()
            && text.is_char_boundary(i)
            && text.is_char_boundary(i + needle.len())
            && text_bytes[i..i + needle.len()].eq_ignore_ascii_case(needle)
        {
            let left_ok = i == 0 || !text_bytes[i - 1].is_ascii_alphanumeric();
            let right_ok =
                i + needle.len() == text.len() || !text_bytes[i + needle.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                out.push_str(canonical);
                i += needle.len();
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn expand_snippets(text: &str, snippets: &BTreeMap<String, String>) -> String {
    if snippets.is_empty() || text.is_empty() {
        return text.to_string();
    }
    // Exact full-utterance match first (allowing trailing sentence punctuation).
    let trimmed = text.trim();
    let stripped = trimmed.trim_end_matches(|c: char| matches!(c, '。' | '.' | '!' | '！'));
    if let Some(exp) = snippets.get(trimmed).or_else(|| snippets.get(stripped)) {
        return exp.clone();
    }

    // Boundary-safe inline expansion ordered longest trigger first.
    let mut ordered: Vec<(&String, &String)> = snippets.iter().collect();
    ordered.sort_by(|a, b| b.0.chars().count().cmp(&a.0.chars().count()));

    let mut current = text.to_string();
    for (trigger, expansion) in ordered {
        if trigger.is_empty() {
            continue;
        }
        let mut out = String::with_capacity(current.len());
        let mut pos = 0usize;
        while let Some(rel) = current[pos..].find(trigger.as_str()) {
            let start = pos + rel;
            let end = start + trigger.len();
            let left_ok = start == 0 || current[..start].chars().next_back().is_some_and(is_separator);
            let right_ok = end == current.len() || current[end..].chars().next().is_some_and(is_separator);
            if left_ok && right_ok {
                out.push_str(&current[pos..start]);
                out.push_str(expansion);
                pos = end;
            } else {
                let ch = current[start..].chars().next().unwrap();
                out.push_str(&current[pos..start + ch.len_utf8()]);
                pos = start + ch.len_utf8();
            }
        }
        out.push_str(&current[pos..]);
        current = out;
    }
    current
}

fn extract_context_keywords(raw: &str) -> Vec<String> {
    const STOP_WORDS: &[&str] = &[
        "visual studio code",
        "microsoft edge",
        "google chrome",
        "file explorer",
        "notepad",
        "the",
        "and",
        "for",
        "with",
        "from",
        "this",
        "that",
    ];
    let mut out = Vec::new();
    for part in raw.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '/' | '\\' | '|' | '—' | '–' | ',' | '，' | '。' | ';' | '；' | ':' | '：'
                    | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '<' | '>' | '·'
            )
    }) {
        let token = part.trim_matches(|c: char| matches!(c, '-' | '_' | '.'));
        if token.chars().count() < 2 || token.chars().count() > 32 {
            continue;
        }
        if token.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if STOP_WORDS.iter().any(|&w| token.eq_ignore_ascii_case(w)) {
            continue;
        }
        if !out.iter().any(|existing: &String| existing.eq_ignore_ascii_case(token)) {
            out.push(token.to_string());
        }
    }
    out
}

fn normalize_spacing(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut prev_space = false;
    for ch in s.trim().chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    out.trim_start_matches(|c: char| matches!(c, ',' | '，' | '、' | ' '))
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn filler_smoothing_cleans_hesitations_without_hurting_normal_sentences() {
        assert_eq!(smooth_fillers("嗯，我们明天开会"), "我们明天开会");
        assert_eq!(smooth_fillers("呃，那个，帮我查一下日志"), "帮我查一下日志");
        assert_eq!(smooth_fillers("um, please check SkyVox"), "please check SkyVox");

        // Must preserve demonstrative "那个" and normal words containing filler characters.
        assert_eq!(smooth_fillers("请打开那个文件夹"), "请打开那个文件夹");
        assert_eq!(smooth_fillers("这个金额没问题"), "这个金额没问题");
    }

    #[test]
    fn self_correction_handles_common_repairs_and_preserves_normal_prose() {
        assert_eq!(apply_self_correction("约在5点，不对，改成6点"), "约在6点");
        assert_eq!(apply_self_correction("约在五点，不对，改成六点"), "约在六点");
        assert_eq!(apply_self_correction("发给张三，不是，发给李四"), "发给李四");
        assert_eq!(apply_self_correction("请帮我发给张三，不是，发给李四"), "请帮我发给李四");
        assert_eq!(apply_self_correction("明天去北京，不是，去上海"), "明天去上海");
        assert_eq!(apply_self_correction("预算300元，说错了，改成500元"), "预算500元");
        assert_eq!(apply_self_correction("我们明天开会，不是，后天开会"), "我们后天开会");
        assert_eq!(apply_self_correction("约在4点，不对，改成5点，不对，改成6点"), "约在6点");

        // Commentary must not be truncated.
        assert_eq!(
            apply_self_correction("这个方案不对，需要再讨论"),
            "这个方案不对，需要再讨论"
        );
    }

    #[test]
    fn lexicon_applies_global_and_per_app_overrides_and_builds_zipformer_hotwords() {
        let mut lex = Lexicon::default();
        lex.add_global("skyvox", "SkyVox");
        lex.add_global("git", "Git");
        lex.add_global("克劳德", "Claude");
        lex.add_for_app("Code.exe", "克劳德", "Claude Code");
        lex.add_for_app("WeChat.exe", "克劳德", "老克");
        lex.app_hotwords
            .insert("Code.exe".into(), vec!["Zipformer2".into(), "Direct2D".into()]);

        // Per-app override beats global, and ASCII boundary prevents mutating "digital".
        assert_eq!(
            lex.apply("打开 skyvox 和 克劳德 处理 digital 文件", Some("Code.exe")),
            "打开 SkyVox 和 Claude Code 处理 digital 文件"
        );
        assert_eq!(
            lex.apply("发给 克劳德", Some("wechat.exe")),
            "发给 老克"
        );
        assert_eq!(lex.apply("使用 克劳德", Some("msedge.exe")), "使用 Claude");

        let hw = lex.build_zipformer_hotwords(
            Some("Code.exe"),
            Some("barge_in.rs - kalino - Visual Studio Code"),
            Some("CloseupCrop VirtualDesktop"),
            16,
        );
        assert!(hw.contains(&"CloseupCrop".to_string()));
        assert!(hw.contains(&"VirtualDesktop".to_string()));
        assert!(hw.contains(&"Claude Code".to_string()));
        assert!(hw.contains(&"Zipformer2".to_string()));
        assert!(hw.contains(&"barge_in.rs".to_string()));
        assert!(hw.contains(&"SkyVox".to_string()));

        let ctx_str = lex.build_zipformer_context(
            Some("Code.exe"),
            Some("dictation.rs"),
            Some("PrivacyPolicy"),
        );
        assert!(ctx_str.contains("PrivacyPolicy"));
        assert!(ctx_str.contains("Zipformer2"));
    }

    #[test]
    fn snippets_expand_only_in_dictation_mode() {
        let mut cfg = DictationConfig::default();
        cfg.add_snippet("我的邮箱", "alice@skyvox.dev");
        cfg.add_snippet("常用地址", "北京市海淀区中关村");
        let proc = DictationProcessor::new(cfg);
        let ctx = DictationContext::default();

        assert_eq!(
            proc.process("我的邮箱", DictationMode::Dictation, &ctx),
            "alice@skyvox.dev"
        );
        assert_eq!(
            proc.process("发到 我的邮箱 谢谢", DictationMode::Dictation, &ctx),
            "发到 alice@skyvox.dev 谢谢"
        );
        // Command mode must NEVER expand snippets.
        assert_eq!(
            proc.process("我的邮箱", DictationMode::Command, &ctx),
            "我的邮箱"
        );
    }

    #[test]
    fn config_json_persistence_handles_missing_file_and_roundtrip() {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir()
            .join(format!("skyvox_dictation_test_{nonce}"))
            .join("dictation.json");

        // Missing file loads cleanly as default.
        let missing = DictationConfig::load_from_path(&path).unwrap();
        assert_eq!(missing, DictationConfig::default());

        let mut cfg = DictationConfig::default();
        cfg.lexicon.add_global("kalino", "Kalino");
        cfg.lexicon.add_for_app("Code.exe", "rust", "Rust");
        cfg.add_snippet("我的邮箱", "dev@kalino.ai");

        cfg.save_to_path(&path).unwrap();
        let loaded = DictationConfig::load_from_path(&path).unwrap();
        assert_eq!(loaded, cfg);

        let _ = fs::remove_file(&path);
        if let Some(dir) = path.parent() {
            let _ = fs::remove_dir(dir);
        }
    }

    #[test]
    fn dictation_processor_runs_optional_screen_grounded_phonetic_stage() {
        let mut cfg = DictationConfig::default();
        let proc = DictationProcessor::new(cfg.clone());
        let ctx = DictationContext {
            app_name: Some("Code.exe".into()),
            window_title: Some("Claude - Python Parquet Viewer".into()),
            selection: Some("JSON".into()),
        };

        assert_eq!(
            proc.process("嗯，帮我用派森把杰森转成怕亏特，再打开克劳德", DictationMode::Command, &ctx),
            "帮我用Python把JSON转成Parquet，再打开Claude"
        );

        // Extra UIA hotwords ground terms not present in title/selection.
        let ui_hotwords = vec!["GitHub".to_string(), "SkyVox".to_string()];
        assert_eq!(
            proc.process_with_screen_hotwords(
                "打开吉特哈布上的斯凯沃克斯",
                DictationMode::Dictation,
                &DictationContext::default(),
                &ui_hotwords
            ),
            "打开GitHub上的SkyVox"
        );

        // Toggle off: phonetic stage is completely bypassed.
        cfg.enable_phonetic_correction = false;
        let disabled_proc = DictationProcessor::new(cfg);
        assert_eq!(
            disabled_proc.process("帮我打开克劳德和派森", DictationMode::Command, &ctx),
            "帮我打开克劳德和派森"
        );
    }
}
