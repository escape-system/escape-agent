//! Antigravity & Gemini CLI model name resolution, variant tier parsing, and thinking config.

mod gemini;

#[cfg(test)]
mod tests;

use crate::accounts::ModelFamily;
use crate::constants::HeaderStyle;
use gemini::resolve_gemini_model;
pub(crate) use gemini::{is_dynamic_tiered_gemini4_base, is_known_tiered_gemini_base};
use serde::{Deserialize, Serialize};

/// Resolved thinking configuration derived from model ID, variant, and request options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ThinkingMode {
    /// Thinking disabled.
    Disabled,
    /// Gemini 3 `thinkingLevel` mode (`minimal`, `low`, `medium`, `high`).
    GeminiLevel(String),
    /// Token-budget thinking mode used by Gemini 2.5 and Claude thinking models.
    Budget(u32),
}

/// Complete upstream target resolved from a catalog model ID and optional variant.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTargetModel {
    /// Original model ID passed in (e.g. `antigravity-gemini-3.1-pro`).
    pub raw_model: String,
    /// Upstream Cloud Code model name (e.g. `gemini-3.1-pro-high`, `claude-opus-4-6-thinking`).
    pub actual_model: String,
    /// Target model family.
    pub family: ModelFamily,
    /// Primary Cloud Code header/pool style (`antigravity` vs `gemini-cli`).
    pub header_style: HeaderStyle,
    /// Resolved thinking mode.
    pub thinking: ThinkingMode,
    /// True when the model comes from an explicit `antigravity-` catalog ID.
    pub is_antigravity_explicit: bool,
}

/// Resolve catalog model reference + optional variant into upstream Cloud Code parameters.
#[must_use]
pub fn resolve_antigravity_model(
    raw_model: &str,
    variant: Option<&str>,
    cli_first: bool,
) -> ResolvedTargetModel {
    let stripped_provider = raw_model
        .trim()
        .strip_prefix("google/")
        .unwrap_or(raw_model.trim());

    let (base_name, inline_variant) = match stripped_provider.split_once('#') {
        Some((m, v)) => (m.trim(), Some(v.trim())),
        None => (stripped_provider, None),
    };

    let effective_variant = variant
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default"))
        .or_else(|| inline_variant.filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("default")));

    let is_antigravity_explicit =
        base_name.starts_with("antigravity-") || base_name.contains("claude");
    let unprefixed = base_name.strip_prefix("antigravity-").unwrap_or(base_name);

    let lower = unprefixed.to_ascii_lowercase();
    let family = ModelFamily::from_model(&lower);

    let header_style = if family == ModelFamily::Claude {
        HeaderStyle::Antigravity
    } else if is_antigravity_explicit {
        if cli_first
            && !unprefixed.starts_with("gemini-3")
            && !unprefixed.starts_with("gemini-4")
            && lower.contains("2.5")
        {
            HeaderStyle::GeminiCli
        } else {
            HeaderStyle::Antigravity
        }
    } else {
        HeaderStyle::GeminiCli
    };

    if family == ModelFamily::Claude {
        return resolve_claude_model(
            base_name,
            unprefixed,
            effective_variant,
            is_antigravity_explicit,
        );
    }

    resolve_gemini_model(
        base_name,
        unprefixed,
        effective_variant,
        header_style,
        is_antigravity_explicit,
    )
}

fn resolve_claude_model(
    raw_model: &str,
    unprefixed: &str,
    variant: Option<&str>,
    is_antigravity_explicit: bool,
) -> ResolvedTargetModel {
    let lower = unprefixed.to_ascii_lowercase();

    // Strip any explicit variant suffix (`claude-opus-4-6-thinking-max` -> `claude-opus-4-6-thinking`).
    let (canonical, suffix_variant) = strip_known_suffix(
        &lower,
        &["xhigh", "extra", "minimal", "low", "medium", "high", "max"],
    );
    let chosen_variant = variant.or(suffix_variant);

    // Claude 5.x models (`claude-opus-5-5`, `claude-sonnet-5-5`) use tiered upstream model IDs
    // (`claude-opus-5-5-low`, `claude-opus-5-5-medium`, `claude-opus-5-5-high`) + thinking budget.
    if is_tiered_claude_model(&canonical) {
        let lower_variant = chosen_variant.map(str::to_ascii_lowercase);
        if matches!(lower_variant.as_deref(), Some("none" | "off" | "disabled")) {
            return ResolvedTargetModel {
                raw_model: raw_model.to_owned(),
                actual_model: format!("{canonical}-low"),
                family: ModelFamily::Claude,
                header_style: HeaderStyle::Antigravity,
                thinking: ThinkingMode::Disabled,
                is_antigravity_explicit,
            };
        }
        let (tier, budget) = match lower_variant.as_deref() {
            Some("minimal" | "low") => ("low", 8192),
            Some("high" | "max" | "xhigh" | "extra") => ("high", 32768),
            Some("medium") | None => ("medium", 16384),
            Some(other) => {
                if let Ok(b) = other.parse::<u32>() {
                    let t = if b <= 8192 {
                        "low"
                    } else if b <= 16384 {
                        "medium"
                    } else {
                        "high"
                    };
                    (t, b)
                } else {
                    ("medium", 16384)
                }
            }
        };
        return ResolvedTargetModel {
            raw_model: raw_model.to_owned(),
            actual_model: format!("{canonical}-{tier}"),
            family: ModelFamily::Claude,
            header_style: HeaderStyle::Antigravity,
            thinking: ThinkingMode::Budget(budget),
            is_antigravity_explicit,
        };
    }

    let is_thinking_model = canonical.contains("thinking");
    let thinking = if is_thinking_model {
        let budget = match chosen_variant.map(str::to_ascii_lowercase).as_deref() {
            Some("minimal" | "low") => 8192,
            Some("medium") => 16384,
            Some("high" | "max" | "xhigh" | "extra") | None => 32768,
            Some(other) => other.parse::<u32>().unwrap_or(32768),
        };
        ThinkingMode::Budget(budget)
    } else if let Some(v) = chosen_variant {
        let budget = match v.to_ascii_lowercase().as_str() {
            "minimal" | "low" => 4096,
            "medium" => 8192,
            "high" => 16384,
            "max" | "xhigh" | "extra" => 32768,
            _ => 0,
        };
        if budget > 0 {
            ThinkingMode::Budget(budget)
        } else {
            ThinkingMode::Disabled
        }
    } else {
        ThinkingMode::Disabled
    };

    ResolvedTargetModel {
        raw_model: raw_model.to_owned(),
        actual_model: canonical,
        family: ModelFamily::Claude,
        header_style: HeaderStyle::Antigravity,
        thinking,
        is_antigravity_explicit,
    }
}

fn is_tiered_claude_model(canonical: &str) -> bool {
    canonical == "claude-opus-5-5"
        || canonical == "claude-sonnet-5-5"
        || canonical.starts_with("claude-opus-5")
        || canonical.starts_with("claude-sonnet-5")
}

pub(super) fn strip_known_suffix<'a>(
    model: &str,
    suffixes: &[&'a str],
) -> (String, Option<&'a str>) {
    for &suf in suffixes {
        if let Some(prefix) = model.strip_suffix(&format!("-{suf}")) {
            return (prefix.to_owned(), Some(suf));
        }
    }
    (model.to_owned(), None)
}
