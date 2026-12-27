//! Pure-Rust screen-grounded phonetic & fuzzy-pinyin correction engine for mixed Chinese/English ASR.
//!
//! Designed for sub-2ms CPU execution with zero ML/GPU dependencies:
//! - Built-in high-frequency Chinese-to-English technical transliteration & homophone table
//!   (`克劳德` -> `Claude`, `派森` -> `Python`, `杰森` -> `JSON`, `怕亏特` -> `Parquet`, etc.);
//! - Lightweight Hanzi-to-pinyin lookup + fuzzy pinyin normalization (`zh/z`, `ch/c`, `sh/s`,
//!   `ang/an`, `eng/en`, `ing/in`, `l/n/r`, `f/h`) and syllable similarity scoring;
//! - **Screen-Grounded constraint**: only replaces when the target canonical term is grounded in
//!   the active screen context (UIA labels, window title, active selection) or explicit user lexicon,
//!   preventing hallucinated rewrites;
//! - **Strict Safety Shield**: never alters negation words, emergency-stop commands, numbers/currency
//!   expressions, or recipient names immediately following send/forward cues.

use crate::dictation::{DictationContext, Lexicon};
use std::collections::BTreeSet;

/// Minimum default phonetic similarity threshold (`0.0..=1.0`) for fuzzy pinyin replacement.
pub const DEFAULT_MIN_SIMILARITY: f32 = 0.72;

/// Screen & user dictionary grounding context.
///
/// Only terms present in `hotwords` or `user_terms` are eligible targets for phonetic correction.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ScreenContext {
    /// Visible context terms from the active window (UIA button labels, window title, selection).
    pub hotwords: Vec<String>,
    /// Explicit canonical terms from the user's personal lexicon.
    pub user_terms: Vec<String>,
}

impl ScreenContext {
    pub fn new(hotwords: Vec<String>, user_terms: Vec<String>) -> Self {
        Self {
            hotwords,
            user_terms,
        }
    }

    /// Build a grounded context from [`DictationContext`] and [`Lexicon`] plus optional UIA hotwords.
    pub fn from_dictation(
        ctx: &DictationContext,
        lexicon: &Lexicon,
        extra_ui_hotwords: &[String],
    ) -> Self {
        let mut hotwords = Vec::new();
        let push_unique = |dst: &mut Vec<String>, item: &str| {
            let trimmed = item.trim();
            if trimmed.chars().count() < 2 {
                return;
            }
            if !dst.iter().any(|x| x.eq_ignore_ascii_case(trimmed)) {
                dst.push(trimmed.to_string());
            }
        };

        for hw in extra_ui_hotwords {
            push_unique(&mut hotwords, hw);
            for tok in extract_screen_tokens(hw) {
                push_unique(&mut hotwords, &tok);
            }
        }
        if let Some(sel) = ctx.selection.as_deref() {
            for tok in extract_screen_tokens(sel) {
                push_unique(&mut hotwords, &tok);
            }
        }
        if let Some(title) = ctx.window_title.as_deref() {
            for tok in extract_screen_tokens(title) {
                push_unique(&mut hotwords, &tok);
            }
        }

        let mut user_terms = Vec::new();
        for canonical in lexicon.global.values() {
            push_unique(&mut user_terms, canonical);
        }
        for w in &lexicon.hotwords {
            push_unique(&mut user_terms, w);
        }
        if let Some(app) = ctx.app_name.as_deref() {
            let app_norm = normalize_app_key(app);
            for (stored_app, entries) in &lexicon.per_app {
                if normalize_app_key(stored_app) == app_norm {
                    for canonical in entries.values() {
                        push_unique(&mut user_terms, canonical);
                    }
                }
            }
            for (stored_app, words) in &lexicon.app_hotwords {
                if normalize_app_key(stored_app) == app_norm {
                    for w in words {
                        push_unique(&mut user_terms, w);
                    }
                }
            }
        }

        Self {
            hotwords,
            user_terms,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.hotwords.is_empty() && self.user_terms.is_empty()
    }

    /// Collect all unique grounded terms (screen hotwords first, then explicit user lexicon terms).
    pub fn grounded_terms(&self) -> Vec<String> {
        let mut out = Vec::with_capacity(self.hotwords.len() + self.user_terms.len());
        let mut seen_lower = BTreeSet::new();
        for raw in self.hotwords.iter().chain(self.user_terms.iter()) {
            let trimmed = raw.trim();
            if trimmed.chars().count() < 2 {
                continue;
            }
            let key = trimmed.to_lowercase();
            if seen_lower.insert(key) {
                out.push(trimmed.to_string());
            }
        }
        out
    }

    /// Check whether a canonical target is anchored in visible screen hotwords or user terms.
    pub fn contains_grounded(&self, canonical: &str) -> bool {
        let needle = canonical.trim();
        if needle.is_empty() {
            return false;
        }
        self.hotwords
            .iter()
            .chain(self.user_terms.iter())
            .any(|term| term.trim().eq_ignore_ascii_case(needle))
    }
}

/// Reason why the safety shield blocked a candidate phonetic replacement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShieldReason {
    /// Overlaps or sits on a negation or emergency-stop term.
    NegationOrStop,
    /// Overlaps or sits inside a numeric / currency / payment expression.
    NumericOrAmount,
    /// Sits immediately after a recipient cue (`发给`, `抄送`, `to:`, etc.).
    RecipientContext,
}

/// Record of a single applied phonetic replacement.
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneticReplacement {
    pub original: String,
    pub replacement: String,
    pub start_byte: usize,
    pub end_byte: usize,
    pub score: f32,
}

/// Record of a candidate replacement suppressed by the safety shield.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShieldHit {
    pub span_text: String,
    pub candidate: String,
    pub reason: ShieldReason,
}

/// Output of a phonetic correction pass with full audit trail.
#[derive(Clone, Debug, PartialEq)]
pub struct CorrectionResult {
    pub text: String,
    pub replacements: Vec<PhoneticReplacement>,
    pub blocked_by_shield: Vec<ShieldHit>,
}

/// Configuration for [`PhoneticCorrector`].
#[derive(Clone, Debug, PartialEq)]
pub struct PhoneticConfig {
    /// Minimum similarity score required for fuzzy-pinyin or transliteration fallback matches.
    pub min_similarity: f32,
    /// Whether to run fuzzy Chinese homophone correction against grounded Chinese terms.
    pub enable_chinese_fuzzy: bool,
    /// Whether to run ASCII near-spelling / phonetic correction against grounded English terms.
    pub enable_english_fuzzy: bool,
}

impl Default for PhoneticConfig {
    fn default() -> Self {
        Self {
            min_similarity: DEFAULT_MIN_SIMILARITY,
            enable_chinese_fuzzy: true,
            enable_english_fuzzy: true,
        }
    }
}

/// Built-in entry for common English technical terms & their Chinese transliterations / mishearings.
#[derive(Clone, Copy, Debug)]
struct TechTranslitEntry {
    canonical: &'static str,
    /// Spoken Chinese transliterations or common ASCII misrecognitions.
    aliases: &'static [&'static str],
    /// Approximate pinyin syllable signature for fuzzy Hanzi matching.
    pinyin: &'static [&'static str],
}

const TECH_TRANSLIT_TABLE: &[TechTranslitEntry] = &[
    TechTranslitEntry {
        canonical: "Claude",
        aliases: &["克劳德", "克劳的", "可劳德", "克罗德", "克老德", "claud", "clode"],
        pinyin: &["ke", "lao", "de"],
    },
    TechTranslitEntry {
        canonical: "Python",
        aliases: &["派森", "拍森", "派神", "拍神", "排森", "白森", "paison", "pyton"],
        pinyin: &["pai", "sen"],
    },
    TechTranslitEntry {
        canonical: "JSON",
        aliases: &["杰森", "捷森", "皆森", "节森", "结森", "jason", "jayson"],
        pinyin: &["jie", "sen"],
    },
    TechTranslitEntry {
        canonical: "Parquet",
        aliases: &["怕亏特", "帕奎特", "帕克特", "怕奎特", "帕亏特", "parket", "paquet"],
        pinyin: &["pa", "kui", "te"],
    },
    TechTranslitEntry {
        canonical: "SkyVox",
        aliases: &["斯凯沃克斯", "斯凯沃克", "思凯沃克斯", "斯凯伏克斯", "skybox", "skyfox"],
        pinyin: &["si", "kai", "wo", "ke", "si"],
    },
    TechTranslitEntry {
        canonical: "GitHub",
        aliases: &["吉特哈布", "给特哈布", "盖特哈布", "基特哈布", "吉哈布", "githab", "gethub"],
        pinyin: &["ji", "te", "ha", "bu"],
    },
    TechTranslitEntry {
        canonical: "Rust",
        aliases: &["拉斯特", "热斯特", "瑞斯特", "拉斯", "rast"],
        pinyin: &["la", "si", "te"],
    },
    TechTranslitEntry {
        canonical: "TypeScript",
        aliases: &["太普斯克瑞普特", "泰普斯克瑞普特", "太普脚本", "泰普脚本", "typescrip"],
        pinyin: &["tai", "pu", "si", "ke", "rui", "pu", "te"],
    },
    TechTranslitEntry {
        canonical: "JavaScript",
        aliases: &["加瓦斯克瑞普特", "爪哇脚本", "加瓦脚本", "javascrip"],
        pinyin: &["jia", "wa", "si", "ke", "rui", "pu", "te"],
    },
    TechTranslitEntry {
        canonical: "Docker",
        aliases: &["道克", "多克", "道客", "多客", "doker"],
        pinyin: &["dao", "ke"],
    },
    TechTranslitEntry {
        canonical: "Kubernetes",
        aliases: &["库伯内蒂斯", "酷伯内蒂斯", "库伯尼蒂斯", "kubernetis"],
        pinyin: &["ku", "bo", "nei", "di", "si"],
    },
    TechTranslitEntry {
        canonical: "Cargo",
        aliases: &["卡狗", "卡高", "卡戈", "卡构", "kargo"],
        pinyin: &["ka", "go"],
    },
    TechTranslitEntry {
        canonical: "Linux",
        aliases: &["林纳克斯", "里纳克斯", "利纳克斯", "linus"],
        pinyin: &["lin", "na", "ke", "si"],
    },
    TechTranslitEntry {
        canonical: "Windows",
        aliases: &["温斗斯", "温道斯", "温都斯"],
        pinyin: &["wen", "dou", "si"],
    },
    TechTranslitEntry {
        canonical: "Git",
        aliases: &["吉特", "给特", "盖特", "基特", "gite"],
        pinyin: &["ji", "te"],
    },
    TechTranslitEntry {
        canonical: "SQL",
        aliases: &["西口", "思口", "西扣", "sequel"],
        pinyin: &["xi", "kou"],
    },
    TechTranslitEntry {
        canonical: "Redis",
        aliases: &["瑞迪斯", "雷迪斯", "锐迪斯", "reddis"],
        pinyin: &["rui", "di", "si"],
    },
    TechTranslitEntry {
        canonical: "Nginx",
        aliases: &["恩金克斯", "恩金斯", "引擎克斯", "ngix"],
        pinyin: &["en", "jin", "ke", "si"],
    },
    TechTranslitEntry {
        canonical: "Cursor",
        aliases: &["克瑟", "科瑟", "卡瑟", "库瑟", "curser"],
        pinyin: &["ke", "se"],
    },
    TechTranslitEntry {
        canonical: "Codex",
        aliases: &["扣德克斯", "科德克斯", "考德克斯", "kodex"],
        pinyin: &["kou", "de", "ke", "si"],
    },
    TechTranslitEntry {
        canonical: "Gemini",
        aliases: &["杰米尼", "吉米尼", "杰米奈", "jemini"],
        pinyin: &["jie", "mi", "ni"],
    },
    TechTranslitEntry {
        canonical: "PyTorch",
        aliases: &["派托奇", "拍托奇", "派陶奇", "pitorch"],
        pinyin: &["pai", "tuo", "qi"],
    },
    TechTranslitEntry {
        canonical: "ONNX",
        aliases: &["欧恩恩艾克斯", "奥尼克斯", "onx"],
        pinyin: &["ao", "ni", "ke", "si"],
    },
    TechTranslitEntry {
        canonical: "Kalino",
        aliases: &["卡利诺", "卡里诺", "卡丽诺", "kalino"],
        pinyin: &["ka", "li", "nuo"],
    },
    TechTranslitEntry {
        canonical: "PostgreSQL",
        aliases: &["波斯特格雷", "波斯格雷", "postgres"],
        pinyin: &["bo", "si", "te", "ge", "lei"],
    },
    TechTranslitEntry {
        canonical: "React",
        aliases: &["瑞艾克特", "里艾克特", "reakt"],
        pinyin: &["rui", "ai", "ke", "te"],
    },
    TechTranslitEntry {
        canonical: "VSCode",
        aliases: &["微艾斯扣德", "维艾斯扣德"],
        pinyin: &["wei", "ai", "si", "kou", "de"],
    },
];

/// Negation & emergency-stop words that must NEVER be altered by phonetic guessing.
const NEGATION_AND_STOP_WORDS: &[&str] = &[
    "不要", "不是", "没有", "禁止", "取消", "停止", "暂停", "急停", "中止", "中断",
    "撤回", "撤销", "拒绝", "算了", "别", "不", "没", "勿",
    "stop", "cancel", "abort", "undo", "never", "don't", "dont", "not", "no",
];

/// Multi-char currency / amount keywords whose spans must NEVER be altered.
/// (Single-char units like `元/块/万/千` are shielded when attached to numbers.)
const AMOUNT_KEYWORDS: &[&str] = &[
    "人民币", "美元", "欧元", "港币", "日元", "转账", "转款", "付款", "支付",
    "金额", "余额", "价格", "总价", "预算",
    "¥", "￥", "$", "€", "£", "rmb", "usd", "cny",
];

/// Recipient cues: the name token immediately following any of these is protected.
const RECIPIENT_CUES: &[&str] = &[
    "发送给", "转发给", "回复给", "抄送给", "转款给", "转账给", "打款给", "发邮件给",
    "发给", "转给", "付给", "回复", "抄送", "收件人", "寄给", "打给", "发到", "元给", "块给",
    "to:", "cc:", "bcc:", "send to ", "forward to ",
];

/// Screen-grounded phonetic corrector.
#[derive(Clone, Debug, Default)]
pub struct PhoneticCorrector {
    pub config: PhoneticConfig,
}

impl PhoneticCorrector {
    pub fn new(config: PhoneticConfig) -> Self {
        Self { config }
    }

    /// Correct `text` using only targets anchored in `screen_ctx`, respecting all safety shields.
    pub fn correct(&self, text: &str, screen_ctx: &ScreenContext) -> CorrectionResult {
        if text.is_empty() || screen_ctx.is_empty() {
            return CorrectionResult {
                text: text.to_string(),
                replacements: Vec::new(),
                blocked_by_shield: Vec::new(),
            };
        }

        let grounded = screen_ctx.grounded_terms();
        if grounded.is_empty() {
            return CorrectionResult {
                text: text.to_string(),
                replacements: Vec::new(),
                blocked_by_shield: Vec::new(),
            };
        }

        let shielded = compute_shielded_spans(text);
        let candidates = self.find_candidates(text, &grounded);

        // Select non-overlapping replacements: highest score, then longest span, then earliest start.
        let mut sorted = candidates;
        sorted.sort_by(|a, b| {
            b.score
                .total_cmp(&a.score)
                .then_with(|| (b.end_byte - b.start_byte).cmp(&(a.end_byte - a.start_byte)))
                .then_with(|| a.start_byte.cmp(&b.start_byte))
        });

        let mut accepted: Vec<Candidate> = Vec::new();
        let mut blocked_by_shield: Vec<ShieldHit> = Vec::new();

        for cand in sorted {
            if accepted
                .iter()
                .any(|a| ranges_overlap(a.start_byte, a.end_byte, cand.start_byte, cand.end_byte))
            {
                continue;
            }
            if let Some(reason) = check_shield(&shielded, cand.start_byte, cand.end_byte) {
                blocked_by_shield.push(ShieldHit {
                    span_text: text[cand.start_byte..cand.end_byte].to_string(),
                    candidate: cand.replacement,
                    reason,
                });
                continue;
            }
            accepted.push(cand);
        }

        accepted.sort_by_key(|c| c.start_byte);

        let mut out = String::with_capacity(text.len() + 16);
        let mut cursor = 0usize;
        let mut replacements = Vec::with_capacity(accepted.len());

        for cand in accepted {
            out.push_str(&text[cursor..cand.start_byte]);
            out.push_str(&cand.replacement);
            replacements.push(PhoneticReplacement {
                original: text[cand.start_byte..cand.end_byte].to_string(),
                replacement: cand.replacement,
                start_byte: cand.start_byte,
                end_byte: cand.end_byte,
                score: cand.score,
            });
            cursor = cand.end_byte;
        }
        out.push_str(&text[cursor..]);

        CorrectionResult {
            text: out,
            replacements,
            blocked_by_shield,
        }
    }

    /// Convenience helper returning only the corrected string.
    pub fn correct_text(&self, text: &str, screen_ctx: &ScreenContext) -> String {
        self.correct(text, screen_ctx).text
    }

    fn find_candidates(&self, text: &str, grounded: &[String]) -> Vec<Candidate> {
        let mut out = Vec::new();

        // Precompute character byte offsets for Hanzi sliding-window scans.
        let char_offsets: Vec<(usize, char)> = text.char_indices().collect();

        for term in grounded {
            let term_trimmed = term.trim();
            if term_trimmed.chars().count() < 2 {
                continue;
            }

            // 1. Check built-in English tech transliteration table (exact aliases + pinyin signature).
            if let Some(entry) = TECH_TRANSLIT_TABLE
                .iter()
                .find(|e| e.canonical.eq_ignore_ascii_case(term_trimmed))
            {
                // Preserve exact casing from screen/user term when it matches canonical ignoring case,
                // or use table canonical if grounded term was all-lowercase.
                let target = if term_trimmed.bytes().any(|b| b.is_ascii_uppercase()) {
                    term_trimmed.to_string()
                } else {
                    entry.canonical.to_string()
                };

                // 1a. Exact transliteration / mishearing alias match (high confidence: 0.98).
                for &alias in entry.aliases {
                    for (start, end) in find_alias_occurrences(text, alias) {
                        if &text[start..end] != target {
                            out.push(Candidate {
                                start_byte: start,
                                end_byte: end,
                                replacement: target.clone(),
                                score: 0.98,
                            });
                        }
                    }
                }

                // 1b. Fuzzy-pinyin match over Hanzi windows matching the entry's pinyin signature.
                if self.config.enable_chinese_fuzzy && !entry.pinyin.is_empty() {
                    let expected_len = entry.pinyin.len();
                    scan_cjk_windows(
                        text,
                        &char_offsets,
                        expected_len,
                        entry.pinyin,
                        &target,
                        self.config.min_similarity,
                        &mut out,
                    );
                }
            }

            // 2. Grounded Chinese proper-noun fuzzy homophone matching (e.g. "章伟" -> "张伟",
            //    "非书" -> "飞书", "通意千问" -> "通义千问").
            let term_chars: Vec<char> = term_trimmed.chars().collect();
            if self.config.enable_chinese_fuzzy
                && term_chars.len() >= 2
                && term_chars.len() <= 6
                && term_chars.iter().all(|&c| is_cjk(c))
            {
                if let Some(target_pinyin) = hanzi_to_pinyin_seq(term_trimmed) {
                    let target_refs: Vec<&str> = target_pinyin.iter().copied().collect();
                    scan_cjk_windows(
                        text,
                        &char_offsets,
                        term_chars.len(),
                        &target_refs,
                        term_trimmed,
                        self.config.min_similarity.max(0.78),
                        &mut out,
                    );
                }
            }

            // 3. Grounded ASCII technical word near-spelling phonetic matching (e.g. "skybox" -> "SkyVox").
            if self.config.enable_english_fuzzy
                && term_trimmed.len() >= 4
                && term_trimmed.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-' || b == b'_')
            {
                scan_ascii_tokens(
                    text,
                    term_trimmed,
                    self.config.min_similarity.max(0.75),
                    &mut out,
                );
            }
        }

        out
    }
}

#[derive(Clone, Debug)]
struct Candidate {
    start_byte: usize,
    end_byte: usize,
    replacement: String,
    score: f32,
}

#[derive(Clone, Copy, Debug)]
struct ShieldSpan {
    start: usize,
    end: usize,
    reason: ShieldReason,
}

fn ranges_overlap(a0: usize, a1: usize, b0: usize, b1: usize) -> bool {
    a0 < b1 && b0 < a1
}

fn check_shield(spans: &[ShieldSpan], start: usize, end: usize) -> Option<ShieldReason> {
    spans
        .iter()
        .find(|s| ranges_overlap(s.start, s.end, start, end))
        .map(|s| s.reason)
}

/// Identify all protected byte spans in `text`:
/// 1. Negation and emergency-stop words;
/// 2. Numbers, currency markers, and tokens tightly bound to amount expressions;
/// 3. Recipient name spans immediately following send/forward/reply/cc cues.
fn compute_shielded_spans(text: &str) -> Vec<ShieldSpan> {
    let mut spans = Vec::new();
    let lower = text.to_lowercase();

    // 1. Negation & emergency-stop words.
    for &word in NEGATION_AND_STOP_WORDS {
        let is_ascii = word.is_ascii();
        if is_ascii {
            for (s, e) in find_ascii_word_occurrences(text, word) {
                spans.push(ShieldSpan {
                    start: s,
                    end: e,
                    reason: ShieldReason::NegationOrStop,
                });
            }
        } else {
            let mut from = 0usize;
            while let Some(rel) = text[from..].find(word) {
                let s = from + rel;
                let e = s + word.len();
                spans.push(ShieldSpan {
                    start: s,
                    end: e,
                    reason: ShieldReason::NegationOrStop,
                });
                from = e;
            }
        }
    }

    // 2. Numeric & currency / amount spans.
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    let mut i = 0usize;
    while i < chars.len() {
        let (byte_s, ch) = chars[i];
        if is_numeric_char(ch) || matches!(ch, '¥' | '￥' | '$' | '€' | '£') {
            let mut j = i + 1;
            while j < chars.len()
                && (is_numeric_char(chars[j].1)
                    || matches!(chars[j].1, '.' | ',' | '%' | '万' | '千' | '百' | '亿' | '元' | '块' | '角' | '分'))
            {
                j += 1;
            }
            let byte_e = chars.get(j).map(|&(b, _)| b).unwrap_or(text.len());
            spans.push(ShieldSpan {
                start: byte_s,
                end: byte_e,
                reason: ShieldReason::NumericOrAmount,
            });
            i = j;
        } else {
            i += 1;
        }
    }

    for &kw in AMOUNT_KEYWORDS {
        if kw.is_ascii() {
            for (s, e) in find_ascii_word_occurrences(&lower, kw) {
                if text.is_char_boundary(s) && text.is_char_boundary(e) {
                    spans.push(ShieldSpan {
                        start: s,
                        end: e,
                        reason: ShieldReason::NumericOrAmount,
                    });
                }
            }
        } else {
            let mut from = 0usize;
            while let Some(rel) = text[from..].find(kw) {
                let s = from + rel;
                let e = s + kw.len();
                spans.push(ShieldSpan {
                    start: s,
                    end: e,
                    reason: ShieldReason::NumericOrAmount,
                });
                from = e;
            }
        }
    }

    // 3. Recipient context spans immediately following send/forward/reply/cc cues.
    for &cue in RECIPIENT_CUES {
        if cue.is_ascii() {
            let mut from = 0usize;
            while let Some(rel) = lower[from..].find(cue) {
                let cue_start = from + rel;
                let after = cue_start + cue.len();
                from = after;
                if !text.is_char_boundary(after) {
                    continue;
                }
                if let Some((rs, re)) = recipient_span_after(text, after) {
                    spans.push(ShieldSpan {
                        start: rs,
                        end: re,
                        reason: ShieldReason::RecipientContext,
                    });
                }
            }
        } else {
            let mut from = 0usize;
            while let Some(rel) = text[from..].find(cue) {
                let after = from + rel + cue.len();
                from = after;
                if let Some((rs, re)) = recipient_span_after(text, after) {
                    spans.push(ShieldSpan {
                        start: rs,
                        end: re,
                        reason: ShieldReason::RecipientContext,
                    });
                }
            }
        }
    }

    spans
}

/// Extract the recipient name span immediately following a send/cc cue (up to punctuation,
/// whitespace after a token, or a sentence-continuing verb/preposition).
fn recipient_span_after(text: &str, after_cue: usize) -> Option<(usize, usize)> {
    let rest = &text[after_cue..];
    let skip_ws = rest.len() - rest.trim_start_matches(|c: char| c.is_whitespace() || c == ':' || c == '：').len();
    let start = after_cue + skip_ws;
    let body = &text[start..];
    if body.is_empty() {
        return None;
    }

    // Stop at punctuation, whitespace (once we have collected at least 1 char), or common clause boundaries.
    const STOP_VERBS: &[&str] = &[
        "看看", "确认", "一下", "一份", "一个", "这个", "那个", "关于", "说", "的", "把", "并", "和", "请",
    ];
    let mut end = start;
    let mut collected_chars = 0usize;
    for (rel, ch) in body.char_indices() {
        if is_boundary_punct(ch) || (ch.is_whitespace() && collected_chars > 0) {
            break;
        }
        if collected_chars >= 2 {
            let rem = &body[rel..];
            if STOP_VERBS.iter().any(|v| rem.starts_with(v)) {
                break;
            }
        }
        end = start + rel + ch.len_utf8();
        collected_chars += 1;
        // Cap recipient protection window to a single name/handle (up to 12 chars for ASCII handles, 4 chars for CJK names).
        if body.chars().next().is_some_and(is_cjk) && collected_chars >= 4 {
            break;
        }
        if collected_chars >= 16 {
            break;
        }
    }

    (end > start).then_some((start, end))
}

fn find_alias_occurrences(text: &str, alias: &str) -> Vec<(usize, usize)> {
    if alias.is_empty() {
        return Vec::new();
    }
    if alias.is_ascii() {
        return find_ascii_word_occurrences(text, alias);
    }
    let mut out = Vec::new();
    let mut from = 0usize;
    while let Some(rel) = text[from..].find(alias) {
        let s = from + rel;
        let e = s + alias.len();
        out.push((s, e));
        from = e;
    }
    out
}

fn find_ascii_word_occurrences(text: &str, needle: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let tb = text.as_bytes();
    let nb = needle.as_bytes();
    if nb.is_empty() || tb.len() < nb.len() {
        return out;
    }
    let mut i = 0usize;
    while i + nb.len() <= tb.len() {
        if text.is_char_boundary(i)
            && text.is_char_boundary(i + nb.len())
            && tb[i..i + nb.len()].eq_ignore_ascii_case(nb)
        {
            let left_ok = i == 0 || !tb[i - 1].is_ascii_alphanumeric();
            let right_ok = i + nb.len() == tb.len() || !tb[i + nb.len()].is_ascii_alphanumeric();
            if left_ok && right_ok {
                out.push((i, i + nb.len()));
                i += nb.len();
                continue;
            }
        }
        let ch = text[i..].chars().next().unwrap();
        i += ch.len_utf8();
    }
    out
}

fn scan_cjk_windows(
    text: &str,
    char_offsets: &[(usize, char)],
    window_chars: usize,
    target_pinyin: &[&str],
    replacement: &str,
    min_similarity: f32,
    out: &mut Vec<Candidate>,
) {
    if window_chars < 2 || char_offsets.len() < window_chars {
        return;
    }
    for i in 0..=char_offsets.len() - window_chars {
        let slice = &char_offsets[i..i + window_chars];
        if !slice.iter().all(|&(_, c)| is_cjk(c)) {
            continue;
        }
        let start_byte = slice[0].0;
        let end_byte = char_offsets
            .get(i + window_chars)
            .map(|&(b, _)| b)
            .unwrap_or(text.len());
        let segment = &text[start_byte..end_byte];
        if segment == replacement {
            continue;
        }
        let Some(seg_pinyin) = hanzi_to_pinyin_seq(segment) else {
            continue;
        };
        let score = pinyin_sequence_similarity(&seg_pinyin, target_pinyin);
        if score >= min_similarity {
            out.push(Candidate {
                start_byte,
                end_byte,
                replacement: replacement.to_string(),
                score,
            });
        }
    }
}

fn scan_ascii_tokens(
    text: &str,
    target: &str,
    min_similarity: f32,
    out: &mut Vec<Candidate>,
) {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i].is_ascii_alphabetic() {
            let start = i;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                i += 1;
            }
            let token = &text[start..i];
            if token.len() < 4 || token == target {
                continue;
            }
            // Exact case-insensitive match restores canonical casing (e.g. "skyvox" -> "SkyVox").
            if token.eq_ignore_ascii_case(target) {
                out.push(Candidate {
                    start_byte: start,
                    end_byte: i,
                    replacement: target.to_string(),
                    score: 0.99,
                });
                continue;
            }
            // Avoid rewriting unrelated words of very different length.
            let len_diff = token.len().abs_diff(target.len());
            if len_diff > 2 {
                continue;
            }
            let score = english_phonetic_similarity(token, target);
            if score >= min_similarity {
                out.push(Candidate {
                    start_byte: start,
                    end_byte: i,
                    replacement: target.to_string(),
                    score,
                });
            }
        } else {
            let ch = text[i..].chars().next().unwrap();
            i += ch.len_utf8();
        }
    }
}

/// Normalize a pinyin syllable under common Chinese fuzzy-pronunciation rules:
/// - Retroflex/alveolar merge: `zh -> z`, `ch -> c`, `sh -> s`
/// - Nasal final merge: `ang -> an`, `eng -> en`, `ing -> in`
/// - `l / n / r` initial confusion folded to `l`
/// - `f / h` initial confusion folded to `h`
pub fn normalize_fuzzy_pinyin(syllable: &str) -> String {
    let s = syllable.trim().to_ascii_lowercase();
    if s.is_empty() {
        return s;
    }

    // 1. Normalize initial.
    let (init, rest) = if let Some(r) = s.strip_prefix("zh") {
        ("z", r)
    } else if let Some(r) = s.strip_prefix("ch") {
        ("c", r)
    } else if let Some(r) = s.strip_prefix("sh") {
        ("s", r)
    } else if let Some(r) = s.strip_prefix('n') {
        ("l", r)
    } else if let Some(r) = s.strip_prefix('r') {
        ("l", r)
    } else if let Some(r) = s.strip_prefix('f') {
        ("h", r)
    } else {
        ("", s.as_str())
    };

    // 2. Normalize nasal finals.
    let norm_rest = if let Some(stem) = rest.strip_suffix("ang") {
        format!("{stem}an")
    } else if let Some(stem) = rest.strip_suffix("eng") {
        format!("{stem}en")
    } else if let Some(stem) = rest.strip_suffix("ing") {
        format!("{stem}in")
    } else {
        rest.to_string()
    };

    format!("{init}{norm_rest}")
}

/// Compute similarity (`0.0..=1.0`) between two pinyin syllable sequences.
pub fn pinyin_sequence_similarity(a: &[&str], b: &[&str]) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    if a.len() == b.len() {
        let mut total = 0.0f32;
        for (sa, sb) in a.iter().zip(b.iter()) {
            total += syllable_similarity(sa, sb);
        }
        return total / a.len() as f32;
    }
    let joined_a: String = a.iter().map(|s| normalize_fuzzy_pinyin(s)).collect();
    let joined_b: String = b.iter().map(|s| normalize_fuzzy_pinyin(s)).collect();
    normalized_edit_similarity(&joined_a, &joined_b)
}

/// Compute phonetic similarity (`0.0..=1.0`) between two individual pinyin syllables.
pub fn syllable_similarity(a: &str, b: &str) -> f32 {
    let la = a.trim().to_ascii_lowercase();
    let lb = b.trim().to_ascii_lowercase();
    if la.is_empty() || lb.is_empty() {
        return 0.0;
    }
    if la == lb {
        return 1.0;
    }
    let fa = normalize_fuzzy_pinyin(&la);
    let fb = normalize_fuzzy_pinyin(&lb);
    if fa == fb {
        return 0.92;
    }
    // Check aspirated/unaspirated pairs (p/b, t/d, k/g, j/q/x, z/c/s) sharing the same final.
    let (ia, ra) = split_initial_final(&fa);
    let (ib, rb) = split_initial_final(&fb);
    if ra == rb && !ra.is_empty() && similar_initials(ia, ib) {
        return 0.84;
    }
    if ia == ib && !ia.is_empty() && similar_finals(ra, rb) {
        return 0.80;
    }
    normalized_edit_similarity(&fa, &fb) * 0.85
}

/// Compute phonetic/spelling similarity (`0.0..=1.0`) between two ASCII technical words.
pub fn english_phonetic_similarity(a: &str, b: &str) -> f32 {
    let la = a.to_ascii_lowercase();
    let lb = b.to_ascii_lowercase();
    if la == lb {
        return 1.0;
    }
    let edit_sim = normalized_edit_similarity(&la, &lb);
    let skel_a = english_phonetic_skeleton(&la);
    let skel_b = english_phonetic_skeleton(&lb);
    let skel_sim = normalized_edit_similarity(&skel_a, &skel_b);
    // Weighted blend favoring phonetic skeleton when spelling diverges slightly (e.g. skybox vs SkyVox).
    (edit_sim * 0.55 + skel_sim * 0.45).clamp(0.0, 1.0)
}

fn english_phonetic_skeleton(word: &str) -> String {
    let mut out = String::with_capacity(word.len());
    let bytes = word.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let mapped = match bytes[i] {
            b'p' if i + 1 < bytes.len() && bytes[i + 1] == b'h' => {
                i += 1;
                b'f'
            }
            b'c' | b'k' | b'q' => b'k',
            b'v' | b'w' | b'f' => b'v',
            b'b' | b'p' => b'p',
            b'd' | b't' => b't',
            b's' | b'z' | b'x' => b's',
            b'j' | b'g' => b'g',
            b'y' | b'i' => b'i',
            other if other.is_ascii_alphanumeric() => other,
            _ => {
                i += 1;
                continue;
            }
        };
        if out.as_bytes().last().copied() != Some(mapped) {
            out.push(mapped as char);
        }
        i += 1;
    }
    out
}

fn split_initial_final(norm_syl: &str) -> (&str, &str) {
    let Some(first) = norm_syl.bytes().next() else {
        return ("", "");
    };
    if matches!(
        first,
        b'b' | b'p' | b'm' | b'f' | b'd' | b't' | b'n' | b'l' | b'g' | b'k' | b'h'
            | b'j' | b'q' | b'x' | b'z' | b'c' | b's' | b'r' | b'y' | b'w'
    ) {
        (&norm_syl[..1], &norm_syl[1..])
    } else {
        ("", norm_syl)
    }
}

fn similar_initials(a: &str, b: &str) -> bool {
    matches!(
        (a, b),
        ("p", "b")
            | ("b", "p")
            | ("t", "d")
            | ("d", "t")
            | ("k", "g")
            | ("g", "k")
            | ("j", "q")
            | ("q", "j")
            | ("j", "x")
            | ("x", "j")
            | ("z", "c")
            | ("c", "z")
            | ("z", "s")
            | ("s", "z")
            | ("c", "s")
            | ("s", "c")
    )
}

fn similar_finals(a: &str, b: &str) -> bool {
    matches!(
        (a, b),
        ("ai", "ei")
            | ("ei", "ai")
            | ("ao", "ou")
            | ("ou", "ao")
            | ("ui", "ei")
            | ("ei", "ui")
            | ("uo", "o")
            | ("o", "uo")
            | ("ie", "e")
            | ("e", "ie")
            | ("an", "en")
            | ("en", "an")
            | ("in", "en")
            | ("en", "in")
            | ("u", "ou")
            | ("ou", "u")
    )
}

fn normalized_edit_similarity(a: &str, b: &str) -> f32 {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    let max_len = ca.len().max(cb.len());
    if max_len == 0 {
        return 1.0;
    }
    let dist = levenshtein(&ca, &cb);
    (1.0 - dist as f32 / max_len as f32).clamp(0.0, 1.0)
}

fn levenshtein(a: &[char], b: &[char]) -> usize {
    let n = b.len();
    let mut prev: Vec<usize> = (0..=n).collect();
    let mut curr = vec![0usize; n + 1];
    for (i, &ca) in a.iter().enumerate() {
        curr[0] = i + 1;
        for (j, &cb) in b.iter().enumerate() {
            let cost = usize::from(ca != cb);
            curr[j + 1] = (prev[j + 1] + 1)
                .min(curr[j] + 1)
                .min(prev[j] + cost);
        }
        std::mem::swap(&mut prev, &mut curr);
    }
    prev[n]
}

/// Convert a short Hanzi string into its pinyin syllable sequence using the built-in lexicon.
/// Returns `None` if any character is not in the lookup table.
pub fn hanzi_to_pinyin_seq(text: &str) -> Option<Vec<&'static str>> {
    let mut out = Vec::new();
    for ch in text.chars() {
        let py = hanzi_pinyin(ch)?;
        out.push(py);
    }
    (!out.is_empty()).then_some(out)
}

/// Lightweight built-in Hanzi -> pinyin table covering high-frequency transliteration,
/// software/product terms, and common Chinese homophones.
pub fn hanzi_pinyin(ch: char) -> Option<&'static str> {
    let py = match ch {
        // Transliteration & tech high-frequency chars
        '克' | '可' | '科' | '客' | '刻' | '课' => "ke",
        '劳' | '老' | '佬' | '捞' => "lao",
        '罗' | '落' | '洛' | '络' => "luo",
        '德' | '的' | '得' => "de",
        '派' | '拍' | '排' | '牌' => "pai",
        '白' | '百' | '摆' | '柏' => "bai",
        '森' | '僧' => "sen",
        '神' | '身' | '深' | '申' | '审' | '什' => "shen",
        '杰' | '捷' | '皆' | '节' | '结' | '截' | '接' | '界' | '解' => "jie",
        '怕' | '帕' | '爬' | '趴' => "pa",
        '亏' | '奎' | '魁' | '窥' => "kui",
        '特' => "te",
        '斯' | '思' | '丝' | '司' | '私' | '四' | '死' => "si",
        '凯' | '开' | '楷' | '慨' => "kai",
        '沃' | '我' | '握' | '卧' => "wo",
        '伏' | '福' | '服' | '符' | '副' | '复' | '付' | '富' => "fu",
        '吉' | '基' | '机' | '集' | '极' | '级' | '记' | '技' | '计' | '既' | '辑' => "ji",
        '给' => "gei",
        '盖' | '改' | '概' | '该' => "gai",
        '哈' => "ha",
        '布' | '步' | '部' | '补' | '捕' => "bu",
        '拉' | '啦' | '辣' => "la",
        '热' | '惹' => "re",
        '瑞' | '锐' | '蕊' => "rui",
        '太' | '泰' | '台' | '态' | '抬' => "tai",
        '普' | '谱' | '铺' | '扑' => "pu",
        '加' | '家' | '佳' | '夹' | '假' | '架' | '价' => "jia",
        '瓦' | '挖' | '娃' => "wa",
        '爪' | '找' | '照' | '招' | '兆' => "zhao",
        '脚' | '角' | '交' | '教' | '叫' | '校' | '焦' => "jiao",
        '本' | '奔' | '笨' => "ben",
        '道' | '到' | '导' | '倒' | '岛' | '刀' => "dao",
        '多' | '朵' | '躲' | '夺' => "duo",
        '库' | '酷' | '苦' | '裤' => "ku",
        '伯' | '波' | '博' | '播' | '薄' | '玻' => "bo",
        '内' => "nei",
        '蒂' | '迪' | '地' | '第' | '低' | '底' | '递' | '帝' | '滴' => "di",
        '尼' | '你' | '拟' | '泥' | '逆' => "ni",
        '卡' | '咖' => "ka",
        '狗' | '构' | '购' | '够' | '勾' | '沟' => "gou",
        '高' | '搞' | '告' | '稿' => "gao",
        '戈' | '格' | '个' | '歌' | '哥' | '隔' | '各' => "ge",
        '林' | '临' | '邻' | '淋' | '琳' => "lin",
        '里' | '利' | '丽' | '力' | '立' | '理' | '离' | '例' | '历' => "li",
        '纳' | '那' | '拿' | '哪' | '呐' => "na",
        '温' | '文' | '问' | '稳' | '闻' => "wen",
        '斗' | '都' | '豆' | '抖' => "dou",
        '西' | '希' | '系' | '细' | '息' | '洗' | '喜' | '吸' | '析' => "xi",
        '口' | '扣' | '抠' => "kou",
        '雷' | '类' | '累' | '泪' => "lei",
        '恩' => "en",
        '金' | '进' | '近' | '紧' | '仅' | '尽' | '禁' | '今' => "jin",
        '引' | '音' | '因' | '印' | '隐' | '银' | '饮' => "yin",
        '擎' | '请' | '清' | '轻' | '青' | '情' | '晴' => "qing",
        '瑟' | '色' | '塞' => "se",
        '考' | '靠' | '烤' => "kao",
        '米' | '密' | '秘' | '迷' | '弥' => "mi",
        '奈' | '耐' | '奶' => "nai",
        '托' | '拖' | '脱' | '妥' => "tuo",
        '陶' | '淘' | '讨' | '套' | '逃' => "tao",
        '奇' | '起' | '其' | '期' | '器' | '启' | '企' | '气' | '弃' => "qi",
        '欧' | '偶' => "ou",
        '奥' | '傲' | '澳' => "ao",
        '艾' | '爱' | '矮' | '碍' => "ai",
        '诺' | '挪' => "nuo",
        '微' | '维' | '为' | '位' | '未' | '尾' | '围' | '伟' | '卫' | '委' => "wei",
        // Common Chinese product / UI / proper-noun homophones
        '飞' | '非' | '肥' | '费' | '废' | '菲' => "fei",
        '书' | '输' | '数' | '树' | '术' | '属' | '熟' | '舒' | '署' => "shu",
        '苏' | '速' | '素' | '诉' | '宿' | '塑' => "su",
        '剪' | '简' | '检' | '建' | '键' | '件' | '见' | '间' | '尖' | '兼' => "jian",
        '映' | '影' | '硬' | '应' | '营' | '迎' | '赢' | '英' => "ying",
        '通' | '同' | '统' | '痛' | '童' | '铜' => "tong",
        '义' | '意' | '易' | '艺' | '议' | '异' | '译' | '亿' | '一' | '已' | '以' | '移' => "yi",
        '千' | '前' | '签' | '浅' | '潜' | '迁' | '欠' | '嵌' => "qian",
        '张' | '章' | '长' | '掌' | '账' | '涨' | '障' => "zhang",
        '王' | '网' | '往' | '忘' | '望' | '旺' => "wang",
        '陈' | '晨' | '尘' | '沉' | '称' | '衬' => "chen",
        '成' | '程' | '城' | '诚' | '承' | '乘' | '呈' => "cheng",
        '刘' | '流' | '留' | '六' | '浏' => "liu",
        '杨' | '阳' | '洋' | '养' | '样' | '央' => "yang",
        '黄' | '皇' | '荒' | '慌' | '晃' => "huang",
        '周' | '洲' | '州' | '轴' | '昼' => "zhou",
        '吴' | '无' | '五' | '午' | '武' | '舞' | '物' | '务' | '误' => "wu",
        '徐' | '许' | '续' | '需' | '虚' | '序' | '蓄' => "xu",
        '孙' | '损' | '笋' => "sun",
        '马' | '码' | '妈' | '嘛' | '骂' => "ma",
        '朱' | '主' | '注' | '助' | '住' | '柱' | '驻' | '逐' => "zhu",
        '胡' | '湖' | '互' | '护' | '户' | '呼' | '忽' => "hu",
        '郭' | '国' | '过' | '果' | '锅' => "guo",
        '何' | '和' | '合' | '核' | '盒' | '河' | '贺' => "he",
        '信' | '新' | '心' | '薪' | '欣' | '辛' => "xin",
        '兴' | '星' | '行' | '型' | '形' | '醒' | '姓' | '性' => "xing",
        '腾' | '疼' | '藤' => "teng",
        '讯' | '训' | '迅' | '寻' | '循' | '询' => "xun",
        '钉' | '定' | '顶' | '订' | '丁' | '盯' => "ding",
        '度' | '读' | '独' | '毒' | '督' | '堵' | '杜' => "du",
        '阿' => "a",
        '巴' | '把' | '吧' | '八' | '拔' | '霸' => "ba",
        '云' | '运' | '允' | '晕' | '匀' => "yun",
        '天' | '填' | '添' | '甜' | '田' => "tian",
        '声' | '生' | '升' | '省' | '胜' | '剩' | '圣' => "sheng",
        '智' | '知' | '直' | '值' | '指' | '纸' | '址' | '置' | '制' | '志' | '质' => "zhi",
        '能' => "neng",
        '包' | '保' | '报' | '宝' | '抱' | '爆' | '暴' => "bao",
        '元' | '源' | '原' | '圆' | '远' | '院' | '愿' | '员' => "yuan",
        '火' | '或' | '活' | '获' | '货' | '伙' => "huo",
        '模' | '魔' | '默' | '末' | '磨' | '膜' => "mo",
        '表' | '标' | '飙' => "biao",
        '档' | '当' | '党' | '挡' => "dang",
        '盘' | '判' | '盼' | '攀' => "pan",
        '终' | '中' | '重' | '种' | '众' | '钟' | '忠' => "zhong",
        '端' | '短' | '段' | '断' | '锻' => "duan",
        '编' | '边' | '变' | '便' | '遍' | '辨' => "bian",
        '配' | '培' | '陪' | '赔' => "pei",
        '插' | '查' | '差' | '茶' | '察' => "cha",
        '据' | '具' | '句' | '局' | '聚' | '距' | '举' | '巨' => "ju",
        '测' | '策' | '侧' | '册' => "ce",
        '试' | '是' | '事' | '市' | '视' | '式' | '示' | '室' | '世' | '实' | '时' | '识' | '石' => "shi",
        '窗' | '创' | '床' | '闯' => "chuang",
        '屏' | '平' | '评' | '凭' | '瓶' => "ping",
        '幕' | '目' | '木' | '录' => "mu",
        '设' | '社' | '射' | '涉' | '舍' => "she",
        '搜' | '收' | '手' | '首' | '守' | '授' | '受' | '售' => "shou",
        '索' | '所' | '锁' | '缩' => "suo",
        _ => return None,
    };
    Some(py)
}

fn is_cjk(c: char) -> bool {
    ('\u{3400}'..='\u{9fff}').contains(&c)
}

fn is_numeric_char(c: char) -> bool {
    c.is_ascii_digit()
        || matches!(
            c,
            '零' | '〇' | '一' | '二' | '两' | '三' | '四' | '五' | '六' | '七' | '八' | '九' | '十'
        )
}

fn is_boundary_punct(c: char) -> bool {
    matches!(
        c,
        ',' | '，' | '、' | '.' | '。' | ';' | '；' | ':' | '：' | '!' | '！' | '?' | '？'
            | '(' | ')' | '（' | '）' | '[' | ']' | '{' | '}' | '"' | '\'' | '“' | '”'
    )
}

fn normalize_app_key(app: &str) -> String {
    let lower = app.trim().to_ascii_lowercase();
    lower.strip_suffix(".exe").unwrap_or(&lower).to_string()
}

fn extract_screen_tokens(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '/' | '\\' | '|' | '—' | '–' | ',' | '，' | '。' | ';' | '；' | ':' | '：'
                    | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '<' | '>' | '·' | '!' | '？' | '?'
            )
    }) {
        let token = part.trim_matches(|c: char| matches!(c, '-' | '_' | '.'));
        if token.chars().count() < 2 || token.chars().count() > 36 {
            continue;
        }
        if token.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if !out.iter().any(|x: &String| x.eq_ignore_ascii_case(token)) {
            out.push(token.to_string());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn screen_grounded_transliterations_fix_common_tech_terms() {
        let engine = PhoneticCorrector::default();
        let ctx = ScreenContext::new(
            vec![
                "Claude".into(),
                "Python".into(),
                "JSON".into(),
                "Parquet".into(),
                "SkyVox".into(),
                "GitHub".into(),
                "Rust".into(),
                "TypeScript".into(),
            ],
            vec![],
        );

        assert_eq!(
            engine.correct_text("帮我打开克劳德和派森", &ctx),
            "帮我打开Claude和Python"
        );
        assert_eq!(
            engine.correct_text("把杰森转成怕亏特格式", &ctx),
            "把JSON转成Parquet格式"
        );
        assert_eq!(
            engine.correct_text("启动斯凯沃克斯并打开吉特哈布上的拉斯特项目", &ctx),
            "启动SkyVox并打开GitHub上的Rust项目"
        );
        assert_eq!(
            engine.correct_text("切到太普脚本文件", &ctx),
            "切到TypeScript文件"
        );
    }

    #[test]
    fn ungrounded_terms_are_never_hallucinated() {
        let engine = PhoneticCorrector::default();

        // Empty context: nothing changes.
        let empty = ScreenContext::default();
        assert_eq!(
            engine.correct_text("帮我打开克劳德和派森处理杰森和怕亏特", &empty),
            "帮我打开克劳德和派森处理杰森和怕亏特"
        );

        // Only Python is on screen: Claude and JSON must NOT be rewritten.
        let partial = ScreenContext::new(vec!["Python".into()], vec![]);
        assert_eq!(
            engine.correct_text("用派森给杰森和克劳德写脚本", &partial),
            "用Python给杰森和克劳德写脚本"
        );
    }

    #[test]
    fn user_lexicon_can_ground_terms_even_when_offscreen() {
        let engine = PhoneticCorrector::default();
        let ctx = ScreenContext::new(vec![], vec!["Claude".into(), "Parquet".into()]);
        assert_eq!(
            engine.correct_text("在克劳德里查怕亏特", &ctx),
            "在Claude里查Parquet"
        );
    }

    #[test]
    fn fuzzy_pinyin_corrects_grounded_chinese_and_english_variants() {
        let engine = PhoneticCorrector::default();
        let ctx = ScreenContext::new(
            vec!["飞书".into(), "剪映".into(), "通义千问".into(), "SkyVox".into()],
            vec![],
        );

        assert_eq!(engine.correct_text("打开非书", &ctx), "打开飞书");
        assert_eq!(engine.correct_text("启动简影", &ctx), "启动剪映");
        assert_eq!(engine.correct_text("问一下通意千问", &ctx), "问一下通义千问");
        assert_eq!(engine.correct_text("open skybox settings", &ctx), "open SkyVox settings");
    }

    #[test]
    fn safety_shield_protects_negations_stops_amounts_and_recipients() {
        let engine = PhoneticCorrector::default();
        let ctx = ScreenContext::new(
            vec![
                "JSON".into(),
                "Claude".into(),
                "Python".into(),
                "飞书".into(),
                "吉特".into(),
            ],
            vec!["停止".into(), "取消".into(), "张伟".into()],
        );

        // 1. Recipient shield: "发给杰森" must keep recipient "杰森" intact even when JSON is on screen!
        let rec_res = engine.correct("把文件发给杰森，格式是杰森", &ctx);
        assert_eq!(rec_res.text, "把文件发给杰森，格式是JSON");
        assert!(rec_res
            .blocked_by_shield
            .iter()
            .any(|h| h.reason == ShieldReason::RecipientContext && h.span_text == "杰森"));

        // 2. Recipient shield with Chinese homophone name ("发给章伟" must NOT be guessed into "张伟").
        let cn_rec = engine.correct("发给章伟确认一下", &ctx);
        assert_eq!(cn_rec.text, "发给章伟确认一下");
        assert!(cn_rec
            .blocked_by_shield
            .iter()
            .any(|h| h.reason == ShieldReason::RecipientContext));

        // 3. Negation & emergency-stop shield.
        let stop_ctx = ScreenContext::new(vec!["布".into(), "别".into(), "取消".into()], vec![]);
        assert_eq!(engine.correct_text("不要取消，立即停止并撤回", &stop_ctx), "不要取消，立即停止并撤回");

        // 4. Amount / numeric shield: numbers & currency context are never mutated.
        let amt_ctx = ScreenContext::new(vec!["元宝".into(), "万元".into(), "JSON".into()], vec![]);
        let amt = engine.correct("转账500元给杰森，不要改金额", &amt_ctx);
        assert_eq!(amt.text, "转账500元给杰森，不要改金额");

        // Numeric + unit spans like "三万元" are protected, while non-numeric terms like "通义千问" stay fixable.
        let num_ctx = ScreenContext::new(vec!["散万".into(), "通义千问".into()], vec![]);
        let num_res = engine.correct("预算三万元，问一下通意千问", &num_ctx);
        assert_eq!(num_res.text, "预算三万元，问一下通义千问");
    }

    #[test]
    fn fuzzy_pinyin_normalization_and_similarity_metrics() {
        assert_eq!(normalize_fuzzy_pinyin("zhang"), "zan");
        assert_eq!(normalize_fuzzy_pinyin("cheng"), "cen");
        assert_eq!(normalize_fuzzy_pinyin("shing"), "sin");
        assert_eq!(normalize_fuzzy_pinyin("ni"), "li");
        assert_eq!(normalize_fuzzy_pinyin("fei"), "hei");

        assert!(syllable_similarity("zhang", "zan") >= 0.90);
        assert!(syllable_similarity("fei", "fei") == 1.0);
        assert!(syllable_similarity("pa", "ba") >= 0.80);
        assert!(syllable_similarity("ke", "mu") < 0.5);
    }

    #[test]
    fn latency_stays_well_under_2ms() {
        let engine = PhoneticCorrector::default();
        let ctx = ScreenContext::new(
            vec![
                "Claude".into(),
                "Python".into(),
                "JSON".into(),
                "Parquet".into(),
                "SkyVox".into(),
                "GitHub".into(),
                "Rust".into(),
                "TypeScript".into(),
                "飞书".into(),
                "剪映".into(),
            ],
            vec![],
        );
        let sample = "帮我打开克劳德，用派森把吉特哈布上的杰森转成怕亏特，再切到斯凯沃克斯看看拉斯特和太普脚本";
        let start = Instant::now();
        let res = engine.correct_text(sample, &ctx);
        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        assert!(res.contains("Claude"));
        assert!(res.contains("Python"));
        assert!(res.contains("Parquet"));
        assert!(elapsed_ms < 50.0, "phonetic pass took {elapsed_ms:.3}ms");
    }
}
