//! Gemini and open-weight model family variant resolution.

use super::{ResolvedTargetModel, ThinkingMode, strip_known_suffix};
use crate::accounts::ModelFamily;
use crate::constants::HeaderStyle;

pub(crate) fn is_known_tiered_gemini_base(base: &str) -> bool {
    matches!(
        base,
        "gemini-4-hydrogen"
            | "gemini-4-neon"
            | "gemini-4-helium"
            | "gemini-4-argon"
            | "gemini-4-carbon"
            | "gemini-3.8-flash"
    )
}

pub(crate) fn is_dynamic_tiered_gemini4_base(base: &str) -> bool {
    base.len() > "gemini-4-".len()
        && base.starts_with("gemini-4-")
        && !base.ends_with('-')
        && !is_known_tiered_gemini_base(base)
        && !base.contains("lite")
        && !base.contains("image")
        && !base.contains("disabled")
        && !base.contains("sonar")
        && !base.contains("preview")
}

pub(super) fn resolve_gemini_model(
    raw_model: &str,
    unprefixed: &str,
    variant: Option<&str>,
    header_style: HeaderStyle,
    is_antigravity_explicit: bool,
) -> ResolvedTargetModel {
    let lower = unprefixed.to_ascii_lowercase();

    // Open-weight OSS models hosted on Antigravity (e.g. `gpt-oss-120b-medium`) have tier baked into ID.
    if lower.starts_with("gpt-oss-") {
        return ResolvedTargetModel {
            raw_model: raw_model.to_owned(),
            actual_model: lower,
            family: ModelFamily::Gemini,
            header_style: HeaderStyle::Antigravity,
            thinking: ThinkingMode::Disabled,
            is_antigravity_explicit,
        };
    }

    let (raw_canonical_base, suffix_variant) = strip_known_suffix(
        &lower,
        &[
            "extra-low",
            "xhigh",
            "extra",
            "minimal",
            "low",
            "medium",
            "high",
            "max",
        ],
    );
    let canonical_base = if raw_canonical_base == "gemini-helium" {
        "gemini-4-helium".to_owned()
    } else {
        raw_canonical_base
    };
    let chosen_variant = variant
        .map(str::to_ascii_lowercase)
        .or_else(|| suffix_variant.map(str::to_owned));

    // Tiered Gemini 4 / 3.8 Antigravity Hub models (`<base>-{low,medium,high[,xhigh]}`).
    let tiered_spec = match canonical_base.as_str() {
        "gemini-4-hydrogen" | "gemini-4-neon" | "gemini-4-helium" => {
            Some((canonical_base.as_str(), true, "high"))
        }
        "gemini-4-argon" | "gemini-4-carbon" => Some((canonical_base.as_str(), false, "medium")),
        "gemini-3.8-flash" | "gemini-3.8-flash-tiered" => {
            Some(("gemini-3.8-flash", false, "medium"))
        }
        base if is_dynamic_tiered_gemini4_base(base) && chosen_variant.is_some() => {
            if matches!(chosen_variant.as_deref(), Some("none" | "off" | "disabled")) {
                return ResolvedTargetModel {
                    raw_model: raw_model.to_owned(),
                    actual_model: base.to_owned(),
                    family: ModelFamily::Gemini,
                    header_style,
                    thinking: ThinkingMode::Disabled,
                    is_antigravity_explicit,
                };
            }
            Some((base, true, "high"))
        }
        _ => None,
    };
    if let Some((base_name, supports_xhigh, default_tier)) = tiered_spec {
        return resolve_tiered_hub_gemini(
            raw_model,
            base_name,
            chosen_variant.as_deref(),
            supports_xhigh,
            default_tier,
            header_style,
            is_antigravity_explicit,
        );
    }

    // Gemini 3 Pro / 3.1 Pro, Gemini 3 Flash, and newer discovered Gemini 3/4 models.
    if canonical_base.starts_with("gemini-3") || canonical_base.starts_with("gemini-4") {
        return resolve_gemini_3_or_newer(
            raw_model,
            unprefixed,
            canonical_base,
            chosen_variant,
            header_style,
            is_antigravity_explicit,
        );
    }

    // Gemini 2.5 Pro / Flash
    if canonical_base.contains("2.5") {
        return resolve_gemini_25_model(
            raw_model,
            canonical_base,
            chosen_variant.as_deref(),
            header_style,
            is_antigravity_explicit,
        );
    }

    ResolvedTargetModel {
        raw_model: raw_model.to_owned(),
        actual_model: unprefixed.to_owned(),
        family: ModelFamily::Gemini,
        header_style,
        thinking: ThinkingMode::Disabled,
        is_antigravity_explicit,
    }
}

fn resolve_gemini_3_or_newer(
    raw_model: &str,
    unprefixed: &str,
    canonical_base: String,
    chosen_variant: Option<String>,
    header_style: HeaderStyle,
    is_antigravity_explicit: bool,
) -> ResolvedTargetModel {
    if (canonical_base == "gemini-3.1-pro" || canonical_base == "gemini-3-pro")
        && header_style == HeaderStyle::Antigravity
    {
        let level = match chosen_variant.as_deref() {
            Some("minimal" | "low") => "low",
            _ => "high",
        };
        return ResolvedTargetModel {
            raw_model: raw_model.to_owned(),
            actual_model: format!("{canonical_base}-{level}"),
            family: ModelFamily::Gemini,
            header_style,
            thinking: ThinkingMode::GeminiLevel(level.to_owned()),
            is_antigravity_explicit,
        };
    }

    if canonical_base == "gemini-3-flash" || canonical_base == "gemini-3-flash-preview" {
        let level = match chosen_variant.as_deref() {
            Some("minimal") => "minimal",
            Some("low") => "low",
            Some("high" | "max") => "high",
            _ => "medium",
        };
        return ResolvedTargetModel {
            raw_model: raw_model.to_owned(),
            actual_model: if header_style == HeaderStyle::Antigravity {
                "gemini-3-flash".to_owned()
            } else {
                canonical_base
            },
            family: ModelFamily::Gemini,
            header_style,
            thinking: ThinkingMode::GeminiLevel(level.to_owned()),
            is_antigravity_explicit,
        };
    }

    let thinking = if let Some(level) = chosen_variant {
        ThinkingMode::GeminiLevel(level)
    } else if canonical_base.contains("lite") || canonical_base.contains("image") {
        ThinkingMode::Disabled
    } else {
        ThinkingMode::GeminiLevel("high".to_owned())
    };
    ResolvedTargetModel {
        raw_model: raw_model.to_owned(),
        actual_model: unprefixed.to_owned(),
        family: ModelFamily::Gemini,
        header_style,
        thinking,
        is_antigravity_explicit,
    }
}

fn resolve_gemini_25_model(
    raw_model: &str,
    canonical_base: String,
    chosen_variant: Option<&str>,
    header_style: HeaderStyle,
    is_antigravity_explicit: bool,
) -> ResolvedTargetModel {
    let thinking = match chosen_variant {
        Some("none" | "off" | "disabled") => ThinkingMode::Disabled,
        Some("minimal" | "low") | None => ThinkingMode::Budget(if canonical_base.contains("pro") {
            8192
        } else {
            4096
        }),
        Some("medium") => ThinkingMode::Budget(12288),
        Some("high" | "max") => ThinkingMode::Budget(24576),
        Some(other) => other
            .parse::<u32>()
            .map_or(ThinkingMode::Disabled, ThinkingMode::Budget),
    };
    ResolvedTargetModel {
        raw_model: raw_model.to_owned(),
        actual_model: canonical_base,
        family: ModelFamily::Gemini,
        header_style,
        thinking,
        is_antigravity_explicit,
    }
}

fn resolve_tiered_hub_gemini(
    raw_model: &str,
    base_name: &str,
    chosen_variant: Option<&str>,
    supports_xhigh: bool,
    default_tier: &str,
    header_style: HeaderStyle,
    is_antigravity_explicit: bool,
) -> ResolvedTargetModel {
    let tier = match chosen_variant {
        Some("extra-low" | "minimal" | "low") => "low",
        Some("medium") => "medium",
        Some("xhigh" | "extra" | "max") if supports_xhigh => "xhigh",
        Some("high" | "max" | "xhigh" | "extra") => "high",
        _ => default_tier,
    };
    ResolvedTargetModel {
        raw_model: raw_model.to_owned(),
        actual_model: if header_style == HeaderStyle::Antigravity {
            format!("{base_name}-{tier}")
        } else {
            base_name.to_owned()
        },
        family: ModelFamily::Gemini,
        header_style,
        thinking: ThinkingMode::GeminiLevel(tier.to_owned()),
        is_antigravity_explicit,
    }
}
