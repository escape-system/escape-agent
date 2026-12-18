//! Graded intensity level and command parsing for compaction runs.

use serde::{Deserialize, Serialize};

/// Graded intensity level for a compaction run.
///
/// Unified entry points (`/compact`, `/compaction`, `/compress`, and
/// `POST /api/session/:sid/compact`) share this single scale: higher levels
/// trim more stale tool outputs before summarizing and shrink the verbatim tail
/// preserved via `keepID`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionLevel {
    /// Level 1 (`1`, `light`, `soft`, `micro`): aggressive stale-tool trimming
    /// while preserving a generous recent conversation tail verbatim.
    Light = 1,
    /// Level 2 (`2`, `standard`, `normal`, `default`): balanced default compaction.
    #[default]
    Standard = 2,
    /// Level 3 (`3`, `deep`, `high`, `aggressive`): tight tail and aggressive collapse.
    Deep = 3,
    /// Level 4 (`4`, `full`, `max`, `clean`, `reset`): zero verbatim tail (`keepID` omitted),
    /// replacing all prior turns purely with the handoff summary.
    Full = 4,
}

/// Parsed arguments for a unified compaction command (`/compact`, `/compaction`, `/compress`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompactionCommandArgs {
    /// Selected intensity level (defaults to [`CompactionLevel::Standard`]).
    pub level: CompactionLevel,
    /// Whether the caller explicitly specified a grade token.
    pub explicit_level: bool,
    /// Optional focus / handoff note passed after the command/grade.
    pub note: Option<String>,
}

impl CompactionLevel {
    /// Numeric grade in `1..=4`.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Canonical wire keyword for this grade.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Standard => "standard",
            Self::Deep => "deep",
            Self::Full => "full",
        }
    }

    /// Parameters `(keep_recent_messages, stale_tool_min_chars)` used by deterministic
    /// stale-output pre-compression before summarization.
    #[must_use]
    pub const fn microcompact_params(self) -> (usize, usize) {
        match self {
            Self::Light => (4, 1_500),
            Self::Standard => (6, 4_000),
            Self::Deep => (2, 800),
            Self::Full => (0, 400),
        }
    }

    /// Effective recent-context `keep_tokens` budget derived from the configured base.
    #[must_use]
    pub fn keep_tokens(self, configured: u64) -> u64 {
        match self {
            Self::Light => configured.max(24_000),
            Self::Standard => configured,
            Self::Deep => configured.min(4_000),
            Self::Full => 0,
        }
    }

    /// Context-window-bounded variant of [`Self::keep_tokens`], preventing
    /// `Light` from expanding `keep_tokens` beyond a small model's trigger/window ceiling.
    #[must_use]
    pub fn keep_tokens_for_window(self, configured: u64, max_budget: u64) -> u64 {
        self.keep_tokens(configured).min(max_budget)
    }

    /// Parse a single explicit grade token (`1..=4`, `l1..=l4`, or canonical
    /// `light|standard|deep|full`), plus optional English aliases when `allow_aliases` is true.
    fn parse_token_with_aliases(raw: &str, allow_aliases: bool) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "l1" | "light" => Some(Self::Light),
            "2" | "l2" | "standard" => Some(Self::Standard),
            "3" | "l3" | "deep" => Some(Self::Deep),
            "4" | "l4" | "full" => Some(Self::Full),
            "soft" | "micro" if allow_aliases => Some(Self::Light),
            "normal" | "default" | "medium" if allow_aliases => Some(Self::Standard),
            "high" | "aggressive" | "hard" if allow_aliases => Some(Self::Deep),
            "max" | "clean" | "reset" if allow_aliases => Some(Self::Full),
            _ => None,
        }
    }

    /// Parse a single grade token (`1..=4` or named alias like `light`, `standard`, `deep`, `full`).
    #[must_use]
    pub fn parse_token(raw: &str) -> Option<Self> {
        Self::parse_token_with_aliases(raw, true)
    }

    /// Parse a grade from a JSON wire value (integer `1..=4` or keyword string).
    #[must_use]
    pub fn parse_value(value: &serde_json::Value) -> Option<Self> {
        match value {
            serde_json::Value::Number(num) => match num.as_u64() {
                Some(1) => Some(Self::Light),
                Some(2) => Some(Self::Standard),
                Some(3) => Some(Self::Deep),
                Some(4) => Some(Self::Full),
                _ => None,
            },
            serde_json::Value::String(text) => Self::parse_token(text),
            _ => None,
        }
    }

    /// Parse optional `[level] [note...]` arguments following a compaction command.
    #[must_use]
    pub fn parse_command_args(raw: &str) -> CompactionCommandArgs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return CompactionCommandArgs::default();
        }
        let split_at = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
        let first = &trimmed[..split_at];
        let rest = trimmed[split_at..].trim();
        // When a focus note follows the command, only accept unambiguous grade
        // numbers (`1..=4`, `l1..=l4`) or canonical names (`light|standard|deep|full`)
        // so English prose like `/compact clean up errors` is not misparsed as `Full`.
        if let Some(level) = Self::parse_token_with_aliases(first, rest.is_empty()) {
            return CompactionCommandArgs {
                level,
                explicit_level: true,
                note: (!rest.is_empty()).then(|| rest.to_owned()),
            };
        }
        CompactionCommandArgs {
            level: Self::Standard,
            explicit_level: false,
            note: Some(trimmed.to_owned()),
        }
    }

    /// Returns `true` when `name` refers to the unified compaction command
    /// (`compact`, `compaction`, or `compress`, case-insensitive).
    #[must_use]
    pub fn is_command_name(name: &str) -> bool {
        let t = name.trim();
        t.eq_ignore_ascii_case("compact")
            || t.eq_ignore_ascii_case("compaction")
            || t.eq_ignore_ascii_case("compress")
    }

    /// Parse a raw `/compact`, `/compaction`, or `/compress` slash invocation with
    /// optional grade and focus note.
    #[must_use]
    pub fn parse_slash_invocation(raw: &str) -> Option<CompactionCommandArgs> {
        let trimmed = raw.trim();
        let after_slash = trimmed.strip_prefix('/')?;
        let split_at = after_slash
            .find(char::is_whitespace)
            .unwrap_or(after_slash.len());
        let name = &after_slash[..split_at];
        if !Self::is_command_name(name) {
            return None;
        }
        let args = &after_slash[split_at..];
        Some(Self::parse_command_args(args))
    }
}
