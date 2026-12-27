//! Zero-misclick UI action fingerprint and dynamic AutomationId blacklist engine.
//!
//! Enables ~5 ms re-verification of repeated UI targets without blindly clicking cached coordinates:
//! - Automatically detects and rejects dynamic/ephemeral `AutomationId` values (React `:r1:`/`:R...`,
//!   Radix `radix-:r...`, MUI/HeadlessUI/AntD/ElementPlus, pure numeric IDs, UUIDs, and random hashes),
//!   downgrading them cleanly to semantic-path matching (`control_type`, `norm_name`, `parent_chain_sig`,
//!   `rel_center`).
//! - Enforces strict zero-misclick invariants in [`verify_fingerprint_candidate`]:
//!   existence, uniqueness (exact 1 match), `enabled && !offscreen && !is_password`,
//!   unoccluded (when foreground click), and exact normalized name match (`Allow` != `Don't Allow`).
//!   Any single mismatch immediately invalidates the fast path and triggers a full scan fallback.

use serde_json::{json, Value};

/// Default maximum relative coordinate drift (fraction of window client width/height) allowed
/// when matching a fingerprint that was downgraded to semantic path (no stable `automation_id`).
pub const DEFAULT_MAX_REL_DRIFT: f32 = 0.15;

/// One ancestor signature in a control's parent chain (typically 2–3 levels above the target).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentSig {
    pub control_type: i32,
    /// Stable ancestor `AutomationId` or semantic `ClassName` (`None` if dynamic/untrusted).
    pub stable_id: Option<String>,
}

impl ParentSig {
    pub fn new(control_type: i32, raw_id: Option<&str>) -> Self {
        let stable_id = raw_id
            .map(str::trim)
            .filter(|id| !id.is_empty() && !is_unstable_automation_id(id))
            .map(ToString::to_string);
        Self {
            control_type,
            stable_id,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "control_type": self.control_type,
            "stable_id": self.stable_id,
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let control_type = obj.get("control_type")?.as_i64()?.try_into().ok()?;
        let raw_id = obj.get("stable_id").and_then(Value::as_str);
        Some(Self::new(control_type, raw_id))
    }
}

/// Stable action fingerprint for fast target re-binding.
#[derive(Clone, Debug, PartialEq)]
pub struct UiFingerprint {
    pub exe_name: String,
    pub window_class: String,
    /// Present only when the ID passed [`is_unstable_automation_id`] screening; `None` degrades
    /// automatically to semantic-path verification.
    pub automation_id: Option<String>,
    pub control_type: i32,
    pub norm_name: String,
    pub parent_chain_sig: Vec<ParentSig>,
    /// Normalized center `(0.0..=1.0, 0.0..=1.0)` relative to the window client area.
    pub rel_center: (f32, f32),
}

impl UiFingerprint {
    /// Construct a sanitized fingerprint, automatically filtering unstable `automation_id` values
    /// and normalizing `exe_name` and `norm_name`.
    pub fn new(
        exe_name: &str,
        window_class: &str,
        raw_automation_id: Option<&str>,
        control_type: i32,
        raw_name: &str,
        parent_chain_sig: Vec<ParentSig>,
        rel_center: (f32, f32),
    ) -> Self {
        let automation_id = raw_automation_id
            .map(str::trim)
            .filter(|id| !id.is_empty() && !is_unstable_automation_id(id))
            .map(ToString::to_string);
        let sanitized_parents = parent_chain_sig
            .into_iter()
            .map(|p| ParentSig::new(p.control_type, p.stable_id.as_deref()))
            .collect();
        let rx = if rel_center.0.is_finite() {
            rel_center.0.clamp(0.0, 1.0)
        } else {
            0.5
        };
        let ry = if rel_center.1.is_finite() {
            rel_center.1.clamp(0.0, 1.0)
        } else {
            0.5
        };
        Self {
            exe_name: normalize_exe_name(exe_name),
            window_class: window_class.trim().to_string(),
            automation_id,
            control_type,
            norm_name: normalize_control_name(raw_name),
            parent_chain_sig: sanitized_parents,
            rel_center: (rx, ry),
        }
    }

    /// Whether this fingerprint was downgraded to semantic-path matching (no trusted `automation_id`).
    #[inline]
    pub fn is_semantic_fallback(&self) -> bool {
        self.automation_id.is_none()
    }

    pub fn to_json(&self) -> Value {
        json!({
            "exe_name": self.exe_name,
            "window_class": self.window_class,
            "automation_id": self.automation_id,
            "control_type": self.control_type,
            "norm_name": self.norm_name,
            "parent_chain_sig": self.parent_chain_sig.iter().map(ParentSig::to_json).collect::<Vec<_>>(),
            "rel_center": [self.rel_center.0, self.rel_center.1],
        })
    }

    pub fn from_json(v: &Value) -> Option<Self> {
        let obj = v.as_object()?;
        let exe_name = obj.get("exe_name")?.as_str()?;
        let window_class = obj.get("window_class")?.as_str()?;
        let raw_automation_id = obj.get("automation_id").and_then(Value::as_str);
        let control_type: i32 = obj.get("control_type")?.as_i64()?.try_into().ok()?;
        let norm_name = obj.get("norm_name")?.as_str()?;
        let parents = obj
            .get("parent_chain_sig")
            .and_then(Value::as_array)
            .map(|arr| arr.iter().filter_map(ParentSig::from_json).collect())
            .unwrap_or_default();
        let rel = obj.get("rel_center")?.as_array()?;
        if rel.len() != 2 {
            return None;
        }
        let rx = rel[0].as_f64()? as f32;
        let ry = rel[1].as_f64()? as f32;
        Some(Self::new(
            exe_name,
            window_class,
            raw_automation_id,
            control_type,
            norm_name,
            parents,
            (rx, ry),
        ))
    }
}

/// Live UIA candidate element fetched during 5 ms fast re-verification.
#[derive(Clone, Debug, PartialEq)]
pub struct FingerprintCandidate {
    pub exe_name: String,
    pub window_class: String,
    pub automation_id: Option<String>,
    pub control_type: i32,
    pub name: String,
    pub parent_chain_sig: Vec<ParentSig>,
    pub rel_center: (f32, f32),
    pub enabled: bool,
    pub offscreen: bool,
    pub is_password: bool,
    pub occluded: bool,
}

/// Configurable verification bounds for [`verify_fingerprint_candidate_with_options`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VerifyOptions {
    pub max_rel_drift: f32,
    pub require_unoccluded: bool,
}

impl Default for VerifyOptions {
    fn default() -> Self {
        Self {
            max_rel_drift: DEFAULT_MAX_REL_DRIFT,
            require_unoccluded: true,
        }
    }
}

/// Specific reason a fast fingerprint verification rejected candidates and fell back to full scan.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyRejectReason {
    EmptyFingerprintName,
    NoCandidates,
    Ambiguous { match_count: usize },
    WindowIdentityMismatch,
    ControlTypeMismatch,
    Disabled,
    Offscreen,
    PasswordField,
    Occluded,
    NameMismatch,
    AutomationIdMismatch,
    ParentChainMismatch,
    PositionDrifted,
}

/// Outcome of 5 ms fingerprint verification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerifyResult {
    /// Exactly one candidate passed every safety and semantic invariant.
    Verified { index: usize },
    /// Fast path rejected; caller MUST fall back to full UIA scan without clicking.
    FallbackFullScan(VerifyRejectReason),
}

impl VerifyResult {
    pub const fn verified_index(self) -> Option<usize> {
        match self {
            Self::Verified { index } => Some(index),
            Self::FallbackFullScan(_) => None,
        }
    }
}

/// Normalize executable name to lowercase without trailing `.exe`.
pub fn normalize_exe_name(exe: &str) -> String {
    let trimmed = exe.trim();
    let base = trimmed
        .rsplit(['\\', '/'])
        .next()
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    base.strip_suffix(".exe").unwrap_or(&base).to_string()
}

/// Normalize a control's accessible label for exact semantic comparison.
///
/// Collapses whitespace, removes zero-width/control formatting characters, and folds case so
/// harmless whitespace differences match while distinct labels (e.g. `"Allow"` vs `"Don't Allow"`)
/// never collide.
pub fn normalize_control_name(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    let mut prev_space = true;
    for ch in name.chars() {
        if matches!(ch, '\u{200B}' | '\u{200C}' | '\u{200D}' | '\u{FEFF}' | '\u{00AD}') {
            continue;
        }
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Dynamic/ephemeral AutomationId blacklist detector (zero-allocation fast path).
///
/// Returns `true` when `id` should be **distrusted** and downgraded to semantic-path matching:
/// - Empty / whitespace / overly long (>128 bytes)
/// - React 18/19 `useId()`: `:r1:`, `:r12a:`, `:R3kq:`, `«r1»`, or embedded `:r<alnum>:`
/// - Radix UI: `radix-:r...`, `radix-123`
/// - MUI / Emotion / Styled / AntD / HeadlessUI / ElementPlus / Downshift / Ariakit / Chakra
/// - Pure numeric IDs (`"123"`, `"10045"`)
/// - UUIDs (`xxxxxxxx-xxxx-xxxx-xxxx-xxxxxxxxxxxx` or 32-char hex)
/// - Long random hashes or high-entropy alphanumeric tokens (while preserving readable semantic IDs
///   such as `"SendButton"`, `"feedback"`, `"file_save_as"`, `"btn_v2"`).
pub fn is_unstable_automation_id(id: &str) -> bool {
    let s = id.trim();
    if s.is_empty() || s.len() > 128 {
        return true;
    }

    // 1. Pure numeric (including numeric segments separated only by '-' or '_' or '.').
    if s.bytes().all(|b| b.is_ascii_digit() || b == b'-' || b == b'_' || b == b'.')
        && s.bytes().any(|b| b.is_ascii_digit())
    {
        return true;
    }

    // 2. React 18/19 useId() patterns: `:r0:`, `:R1a:`, `«r2»`, `«R1a»` (whole or embedded).
    if contains_react_use_id(s) {
        return true;
    }

    // 3. Known dynamic UI framework prefixes (ASCII case-insensitive).
    const DYNAMIC_PREFIXES: &[&str] = &[
        "radix-",
        "mui-",
        "headlessui-",
        "rc-tabs-",
        "rc_select_",
        "rc-select-",
        "el-id-",
        "downshift-",
        "react-aria",
        "ariakit-",
        "chakra-",
        "antd-",
        "gwt-uid-",
        "ext-gen",
        "ext-comp-",
        "yui_",
        "select2-",
        "css-",
        "sc-",
        "ember",
    ];
    for prefix in DYNAMIC_PREFIXES {
        if starts_with_ignore_ascii_case(s, prefix) {
            // For short ambiguous prefixes like "ember", "css-", "sc-", require trailing digits or hash-like body.
            let rest = &s[prefix.len()..];
            if matches!(*prefix, "ember" | "css-" | "sc-") {
                if !rest.is_empty() && rest.bytes().any(|b| b.is_ascii_digit()) {
                    return true;
                }
            } else {
                return true;
            }
        }
    }

    // 4. UUID anywhere inside the ID (`8-4-4-4-12` hex).
    if contains_uuid(s) {
        return true;
    }

    // 5. Inspect individual tokens split on delimiters for random hashes / 32-hex / high-entropy strings.
    for token in s.split(['-', '_', ':', '.', '/', ' ']).filter(|t| !t.is_empty()) {
        if is_random_hash_token(token) {
            return true;
        }
    }

    false
}

fn starts_with_ignore_ascii_case(haystack: &str, prefix: &str) -> bool {
    haystack.len() >= prefix.len()
        && haystack.is_char_boundary(prefix.len())
        && haystack.as_bytes()[..prefix.len()].eq_ignore_ascii_case(prefix.as_bytes())
}

fn contains_react_use_id(s: &str) -> bool {
    // Check `«r...»` / `«R...»` (React 19).
    if let Some(pos) = s.find('«') {
        let after = &s[pos + '«'.len_utf8()..];
        if let Some(end) = after.find('»') {
            let inner = &after[..end];
            if matches!(inner.as_bytes().first(), Some(b'r' | b'R'))
                && inner.len() >= 2
                && inner[1..].bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                return true;
            }
        }
    }

    // Check `:r<alnum>:` or `:R<alnum>:` or leading `:R<alnum>` (React 18).
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b':' && i + 2 < bytes.len() && matches!(bytes[i + 1], b'r' | b'R') {
            let mut j = i + 2;
            let mut has_digit = false;
            while j < bytes.len() && (bytes[j].is_ascii_alphanumeric() || bytes[j] == b'_') {
                if bytes[j].is_ascii_digit() {
                    has_digit = true;
                }
                j += 1;
            }
            // React `:r1:` / `:r1a:` / `:R123:` ends with `:` or reaches end-of-string (with at least 1 digit).
            let valid_body = j > i + 2 && (has_digit || bytes[i + 1] == b'R');
            if valid_body && (j == bytes.len() || bytes[j] == b':') {
                return true;
            }
        }
        i += 1;
    }
    false
}

fn contains_uuid(s: &str) -> bool {
    let bytes = s.as_bytes();
    if bytes.len() < 36 {
        return false;
    }
    for start in 0..=bytes.len() - 36 {
        let win = &bytes[start..start + 36];
        if win[8] == b'-'
            && win[13] == b'-'
            && win[18] == b'-'
            && win[23] == b'-'
            && win
                .iter()
                .enumerate()
                .all(|(idx, &b)| matches!(idx, 8 | 13 | 18 | 23) || b.is_ascii_hexdigit())
        {
            return true;
        }
    }
    false
}

fn is_random_hash_token(token: &str) -> bool {
    let bytes = token.as_bytes();
    let len = bytes.len();
    if len < 6 {
        return false;
    }

    let has_digit = bytes.iter().any(u8::is_ascii_digit);
    let has_alpha = bytes.iter().any(u8::is_ascii_alphabetic);
    if !has_digit {
        // Pure alphabetic English/semantic words (even all-hex words like "feedback") are NOT random hashes.
        return false;
    }

    // Pure numeric long tokens inside composite IDs (e.g. "item-1739284712" -> >= 6 digits).
    if !has_alpha {
        return len >= 6;
    }

    // Hex-only hash token with both digits and a-f letters, length >= 8 (e.g. "8f3a91c0", "a1b2c3d4e5f6").
    if len >= 8 && bytes.iter().all(u8::is_ascii_hexdigit) {
        return true;
    }

    // High-entropy alphanumeric hash (e.g. "1dbjc4n", "k9x2m7p4"): frequent digit/letter transitions.
    if len >= 7 && bytes.iter().all(u8::is_ascii_alphanumeric) {
        let mut transitions = 0usize;
        let mut digit_count = 0usize;
        for w in bytes.windows(2) {
            if w[0].is_ascii_digit() != w[1].is_ascii_digit() {
                transitions += 1;
            }
        }
        for &b in bytes {
            if b.is_ascii_digit() {
                digit_count += 1;
            }
        }
        // 3+ transitions (like "a1b2c3d") or >=3 digits inside a >=8-char alphanumeric slug.
        if transitions >= 3 || (len >= 8 && digit_count >= 3 && transitions >= 2) {
            return true;
        }
    }

    false
}

/// Fast (~5 ms) zero-misclick candidate verification using default options.
///
/// Requires ALL of:
/// - Existence (`candidates` non-empty);
/// - Uniqueness (strictly 1 matching candidate);
/// - Window identity (`exe_name`, `window_class`) & `control_type` match;
/// - `enabled && !offscreen && !is_password && !occluded`;
/// - Exact normalized name match (`Allow` != `Don't Allow`);
/// - Trusted `automation_id` match when present, OR (`parent_chain_sig` + bounded `rel_center` drift)
///   when downgraded to semantic-path matching.
pub fn verify_fingerprint_candidate(
    fp: &UiFingerprint,
    candidates: &[FingerprintCandidate],
) -> VerifyResult {
    verify_fingerprint_candidate_with_options(fp, candidates, VerifyOptions::default())
}

/// Configurable variant of [`verify_fingerprint_candidate`] (e.g. setting `require_unoccluded = false`
/// for background UIA Pattern invocations that do not require foreground pointer access).
pub fn verify_fingerprint_candidate_with_options(
    fp: &UiFingerprint,
    candidates: &[FingerprintCandidate],
    opts: VerifyOptions,
) -> VerifyResult {
    if fp.norm_name.is_empty() {
        return VerifyResult::FallbackFullScan(VerifyRejectReason::EmptyFingerprintName);
    }
    if candidates.is_empty() {
        return VerifyResult::FallbackFullScan(VerifyRejectReason::NoCandidates);
    }

    let mut matched_indices: Vec<usize> = Vec::new();
    let mut first_reject: Option<VerifyRejectReason> = None;

    for (idx, cand) in candidates.iter().enumerate() {
        match check_single_candidate(fp, cand, opts) {
            Ok(()) => matched_indices.push(idx),
            Err(reason) => {
                if first_reject.is_none() {
                    first_reject = Some(reason);
                }
            }
        }
    }

    match matched_indices.len() {
        1 => VerifyResult::Verified {
            index: matched_indices[0],
        },
        0 => VerifyResult::FallbackFullScan(first_reject.unwrap_or(VerifyRejectReason::NoCandidates)),
        match_count => VerifyResult::FallbackFullScan(VerifyRejectReason::Ambiguous { match_count }),
    }
}

fn check_single_candidate(
    fp: &UiFingerprint,
    cand: &FingerprintCandidate,
    opts: VerifyOptions,
) -> Result<(), VerifyRejectReason> {
    // 1. Window identity & control type.
    if normalize_exe_name(&cand.exe_name) != fp.exe_name || cand.window_class.trim() != fp.window_class {
        return Err(VerifyRejectReason::WindowIdentityMismatch);
    }
    if cand.control_type != fp.control_type {
        return Err(VerifyRejectReason::ControlTypeMismatch);
    }

    // 2. Hard safety gates: enabled && !offscreen && !is_password (plus occlusion when required).
    if cand.is_password {
        return Err(VerifyRejectReason::PasswordField);
    }
    if !cand.enabled {
        return Err(VerifyRejectReason::Disabled);
    }
    if cand.offscreen {
        return Err(VerifyRejectReason::Offscreen);
    }
    if opts.require_unoccluded && cand.occluded {
        return Err(VerifyRejectReason::Occluded);
    }

    // 3. Exact normalized accessible name match (strictly forbids substring/fuzzy matches).
    if normalize_control_name(&cand.name) != fp.norm_name {
        return Err(VerifyRejectReason::NameMismatch);
    }

    // 4. Stable AutomationId check OR semantic-path fallback (parent chain + bounded relative drift).
    if let Some(expected_id) = &fp.automation_id {
        let cand_id = cand.automation_id.as_deref().map(str::trim);
        if cand_id != Some(expected_id.as_str()) {
            return Err(VerifyRejectReason::AutomationIdMismatch);
        }
    } else {
        if !parent_chain_matches(&fp.parent_chain_sig, &cand.parent_chain_sig) {
            return Err(VerifyRejectReason::ParentChainMismatch);
        }
        let dx = (cand.rel_center.0 - fp.rel_center.0).abs();
        let dy = (cand.rel_center.1 - fp.rel_center.1).abs();
        if !dx.is_finite() || !dy.is_finite() || dx > opts.max_rel_drift || dy > opts.max_rel_drift {
            return Err(VerifyRejectReason::PositionDrifted);
        }
    }

    Ok(())
}

fn parent_chain_matches(expected: &[ParentSig], actual: &[ParentSig]) -> bool {
    if expected.is_empty() {
        return true;
    }
    if actual.len() < expected.len() {
        return false;
    }
    for (exp, act) in expected.iter().zip(actual.iter()) {
        if exp.control_type != act.control_type {
            return false;
        }
        if let Some(exp_id) = &exp.stable_id {
            let act_id = act.stable_id.as_deref().map(str::trim);
            if act_id != Some(exp_id.as_str()) {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    const BUTTON_TYPE: i32 = 50000;
    const GROUP_TYPE: i32 = 50026;
    const TOOLBAR_TYPE: i32 = 50021;

    #[test]
    fn dynamic_automation_id_blacklist_catches_ephemeral_ids_and_keeps_semantic_ids() {
        // Must reject (unstable / dynamic):
        for unstable in [
            "",
            "   ",
            ":r0:",
            ":r1:",
            ":r12a:",
            ":R3kq:",
            ":r5:-label",
            "«r3»",
            "radix-:r1:",
            "radix-:R2a3:",
            "radix-42",
            "mui-12345",
            "mui-p-98765-P-1",
            "headlessui-listbox-button-:r2:",
            "rc-tabs-0-tab-1",
            "el-id-1024-5",
            "css-1dbjc4n",
            "sc-f9a82b1c",
            "123",
            "10045",
            "0",
            "550e8400-e29b-41d4-a716-446655440000",
            "btn-550e8400-e29b-41d4-a716-446655440000",
            "a1b2c3d4e5f6",
            "item_9f3a8c1b2e",
            "row-1739284712",
        ] {
            assert!(
                is_unstable_automation_id(unstable),
                "expected unstable dynamic ID to be rejected: {unstable:?}"
            );
        }

        // Must trust (stable semantic IDs):
        for stable in [
            "SendButton",
            "SearchBox",
            "AddressEditBox",
            "NavBackButton",
            "file_save_as",
            "menu-settings",
            "tab_general",
            "feedback",
            "btn-v2",
            "toolbar.refresh",
            "AppBarButton_Close",
        ] {
            assert!(
                !is_unstable_automation_id(stable),
                "expected stable semantic ID to be trusted: {stable:?}"
            );
        }
    }

    #[test]
    fn fingerprint_downgrades_dynamic_ids_to_semantic_path_and_roundtrips_json() {
        let fp = UiFingerprint::new(
            "Code.exe",
            "Chrome_WidgetWin_1",
            Some("radix-:r12:"),
            BUTTON_TYPE,
            "  Run   and\u{200B} Debug ",
            vec![
                ParentSig::new(TOOLBAR_TYPE, Some("workbench.action.bar")),
                ParentSig::new(GROUP_TYPE, Some(":r99:")), // dynamic parent ID also stripped
            ],
            (0.42, 0.18),
        );

        assert_eq!(fp.exe_name, "code");
        assert_eq!(fp.norm_name, "run and debug");
        assert!(fp.is_semantic_fallback());
        assert_eq!(fp.automation_id, None);
        assert_eq!(fp.parent_chain_sig[0].stable_id.as_deref(), Some("workbench.action.bar"));
        assert_eq!(fp.parent_chain_sig[1].stable_id, None);

        let rt = UiFingerprint::from_json(&fp.to_json()).expect("json roundtrip");
        assert_eq!(rt, fp);
    }

    fn sample_candidate(fp: &UiFingerprint, name: &str) -> FingerprintCandidate {
        FingerprintCandidate {
            exe_name: "WeChat.exe".to_string(),
            window_class: fp.window_class.clone(),
            automation_id: fp.automation_id.clone(),
            control_type: fp.control_type,
            name: name.to_string(),
            parent_chain_sig: fp.parent_chain_sig.clone(),
            rel_center: fp.rel_center,
            enabled: true,
            offscreen: false,
            is_password: false,
            occluded: false,
        }
    }

    #[test]
    fn verify_enforces_existence_uniqueness_safety_gates_and_exact_name() {
        let fp = UiFingerprint::new(
            "WeChat.exe",
            "WeChatMainWndForPC",
            Some("SendButton"),
            BUTTON_TYPE,
            "Allow",
            vec![ParentSig::new(TOOLBAR_TYPE, Some("ChatToolbar"))],
            (0.88, 0.92),
        );
        let good = sample_candidate(&fp, "  Allow ");

        // Happy path: single matching candidate verified.
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[good.clone()]),
            VerifyResult::Verified { index: 0 }
        );

        // 1. Existence check.
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[]),
            VerifyResult::FallbackFullScan(VerifyRejectReason::NoCandidates)
        );

        // 2. Uniqueness check: two identical matches -> Ambiguous -> fallback full scan!
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[good.clone(), good.clone()]),
            VerifyResult::FallbackFullScan(VerifyRejectReason::Ambiguous { match_count: 2 })
        );

        // 3. Safety gates: disabled / offscreen / password / occluded.
        let mut disabled = good.clone();
        disabled.enabled = false;
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[disabled]),
            VerifyResult::FallbackFullScan(VerifyRejectReason::Disabled)
        );

        let mut offscreen = good.clone();
        offscreen.offscreen = true;
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[offscreen]),
            VerifyResult::FallbackFullScan(VerifyRejectReason::Offscreen)
        );

        let mut password = good.clone();
        password.is_password = true;
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[password]),
            VerifyResult::FallbackFullScan(VerifyRejectReason::PasswordField)
        );

        let mut occluded = good.clone();
        occluded.occluded = true;
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[occluded.clone()]),
            VerifyResult::FallbackFullScan(VerifyRejectReason::Occluded)
        );
        // Background UIA pattern call may opt out of foreground occlusion requirement.
        assert_eq!(
            verify_fingerprint_candidate_with_options(
                &fp,
                &[occluded],
                VerifyOptions {
                    require_unoccluded: false,
                    ..VerifyOptions::default()
                }
            ),
            VerifyResult::Verified { index: 0 }
        );

        // 4. Exact normalized name red line: "Don't Allow" MUST NEVER match "Allow"!
        let opposite = sample_candidate(&fp, "Don't Allow");
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[opposite]),
            VerifyResult::FallbackFullScan(VerifyRejectReason::NameMismatch)
        );

        // 5. Window identity mismatch.
        let mut wrong_win = good.clone();
        wrong_win.window_class = "OtherDialogClass".to_string();
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[wrong_win]),
            VerifyResult::FallbackFullScan(VerifyRejectReason::WindowIdentityMismatch)
        );
    }

    #[test]
    fn semantic_fallback_checks_parent_chain_and_relative_position_drift() {
        // React dynamic ID -> automatically downgraded to semantic path.
        let fp = UiFingerprint::new(
            "msedge.exe",
            "Chrome_WidgetWin_1",
            Some(":r7:"),
            BUTTON_TYPE,
            "发送",
            vec![ParentSig::new(TOOLBAR_TYPE, Some("composer-actions"))],
            (0.80, 0.85),
        );
        assert!(fp.is_semantic_fallback());

        let mut cand = FingerprintCandidate {
            exe_name: "msedge.exe".to_string(),
            window_class: "Chrome_WidgetWin_1".to_string(),
            // Dynamic ID changed on reload from ":r7:" to ":r99:" — still matches via semantic path!
            automation_id: Some(":r99:".to_string()),
            control_type: BUTTON_TYPE,
            name: "发送".to_string(),
            parent_chain_sig: vec![ParentSig::new(TOOLBAR_TYPE, Some("composer-actions"))],
            rel_center: (0.82, 0.86),
            enabled: true,
            offscreen: false,
            is_password: false,
            occluded: false,
        };
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[cand.clone()]),
            VerifyResult::Verified { index: 0 }
        );

        // Parent chain mismatch -> reject & fallback.
        let mut bad_parent = cand.clone();
        bad_parent.parent_chain_sig = vec![ParentSig::new(GROUP_TYPE, Some("other-panel"))];
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[bad_parent]),
            VerifyResult::FallbackFullScan(VerifyRejectReason::ParentChainMismatch)
        );

        // Large position drift (> 0.15) -> reject & fallback.
        cand.rel_center = (0.10, 0.10);
        assert_eq!(
            verify_fingerprint_candidate(&fp, &[cand]),
            VerifyResult::FallbackFullScan(VerifyRejectReason::PositionDrifted)
        );
    }
}
