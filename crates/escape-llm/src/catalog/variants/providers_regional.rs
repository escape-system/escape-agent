use super::super::types::{ModelInfo, Variant};
use super::{SupportKind, budget_variants, effort_values, settings_variant, toggle_variants};

pub(super) fn zai_chat_variants(
    model: &ModelInfo,
    package: &str,
    support: SupportKind<'_>,
) -> Vec<Variant> {
    let lower = model.model_id.to_ascii_lowercase();
    let (major, minor) = glm_version(&lower).unwrap_or((u64::MAX, 0));
    let coding = package.contains("zai-coding-plan");
    let latest = coding || major == u64::MAX || major > 5 || (major == 5 && minor >= 3);
    let is_52 = major == 5 && minor == 2;
    let unconfigured_effort = matches!(support, SupportKind::Effort(values) if values.is_empty());
    if matches!(support, SupportKind::Toggle) || (!latest && !is_52 && unconfigured_effort) {
        if latest {
            return Vec::new();
        }
        return toggle_variants(
            &serde_json::json!({"thinking": {"type": "disabled"}}),
            &serde_json::json!({"thinking": {"type": "enabled", "clear_thinking": false}}),
        );
    }
    let SupportKind::Effort(values) = support else {
        return Vec::new();
    };
    let defaults: &[&str] = if latest {
        &["low", "high", "max"]
    } else {
        &["high", "max"]
    };
    effort_values(values, defaults)
        .into_iter()
        .map(|value| {
            if value == "none" || value == "minimal" {
                settings_variant(
                    &value,
                    &serde_json::json!({"thinking": {"type": "disabled"}}),
                )
            } else {
                settings_variant(
                    &value,
                    &serde_json::json!({
                        "thinking": {"type": "enabled", "clear_thinking": false},
                        "reasoningEffort": value,
                    }),
                )
            }
        })
        .collect()
}

pub(super) fn zai_messages_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    let lower = model.model_id.to_ascii_lowercase();
    let forced =
        lower.contains("glm-5.3") || lower.contains("glm-5-3") || lower.contains("glm-5p3");
    match support {
        SupportKind::Effort(values) => {
            let defaults: &[&str] = if forced {
                &["low", "high", "max"]
            } else {
                &["high", "max"]
            };
            effort_values(values, defaults)
                .into_iter()
                .map(|effort| {
                    let thinking_type = if effort == "none" || effort == "minimal" {
                        "disabled"
                    } else {
                        "enabled"
                    };
                    settings_variant(
                        &effort,
                        &serde_json::json!({
                            "thinking": {"type": thinking_type},
                            "effort": effort,
                        }),
                    )
                })
                .collect()
        }
        SupportKind::Toggle => {
            if forced {
                Vec::new()
            } else {
                toggle_variants(
                    &serde_json::json!({"thinking": {"type": "disabled"}}),
                    &serde_json::json!({"thinking": {"type": "enabled"}}),
                )
            }
        }
        SupportKind::Budget(_) => Vec::new(),
    }
}

pub(super) fn moonshot_chat_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    let id = model.model_id.to_ascii_lowercase();
    let toggleable =
        id.contains("k2.5") || id.contains("k2-5") || id.contains("k2.6") || id.contains("k2-6");
    let fixed = id.contains("k2-thinking") || id.contains("k2.7-code") || id.contains("k2-7-code");
    if fixed {
        return Vec::new();
    }
    if toggleable
        && (matches!(support, SupportKind::Toggle)
            || matches!(support, SupportKind::Effort(values) if values.is_empty()))
    {
        return toggle_variants(
            &serde_json::json!({"thinking": {"type": "disabled"}}),
            &serde_json::json!({"thinking": {"type": "enabled"}}),
        );
    }
    if toggleable {
        return Vec::new();
    }
    let SupportKind::Effort(values) = support else {
        return Vec::new();
    };
    effort_values(values, &["low", "high", "max"])
        .into_iter()
        .map(|effort| settings_variant(&effort, &serde_json::json!({"reasoningEffort": effort})))
        .collect()
}

pub(super) fn moonshot_messages_variants(
    model: &ModelInfo,
    support: SupportKind<'_>,
) -> Vec<Variant> {
    let id = model.model_id.to_ascii_lowercase();
    let is_k2 = id.contains("kimi-k2") || id.contains("kimi.k2");
    if is_k2 {
        return Vec::new();
    }
    let SupportKind::Effort(values) = support else {
        return Vec::new();
    };
    effort_values(values, &["low", "high", "max"])
        .into_iter()
        .map(|effort| settings_variant(&effort, &serde_json::json!({"effort": effort})))
        .collect()
}

pub(super) fn alibaba_chat_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    let id = model.model_id.to_ascii_lowercase();
    let fixed = id.contains("-thinking")
        || id.contains("qwq")
        || id.contains("deepseek-r1")
        || id.contains("minimax-m2");
    match support {
        SupportKind::Effort(values) => {
            if fixed && values.is_empty() {
                return Vec::new();
            }
            let hosted = id.contains("glm") || id.contains("deepseek");
            let defaults: &[&str] = if hosted {
                &["high", "max"]
            } else {
                &["low", "medium", "xhigh"]
            };
            effort_values(values, defaults)
                .into_iter()
                .map(|effort| {
                    if effort == "none" {
                        settings_variant(&effort, &serde_json::json!({"enableThinking": false}))
                    } else {
                        settings_variant(
                            &effort,
                            &serde_json::json!({"enableThinking": true, "reasoningEffort": effort}),
                        )
                    }
                })
                .collect()
        }
        SupportKind::Toggle => toggle_variants(
            &serde_json::json!({"enableThinking": false}),
            &serde_json::json!({"enableThinking": true}),
        ),
        SupportKind::Budget(budget) => budget_variants(
            model,
            budget,
            64_000,
            |tokens| serde_json::json!({"enableThinking": true, "thinkingBudget": tokens}),
        ),
    }
}

pub(super) fn alibaba_messages_variants(
    model: &ModelInfo,
    support: SupportKind<'_>,
) -> Vec<Variant> {
    let id = model.model_id.to_ascii_lowercase();
    match support {
        SupportKind::Effort(values) => {
            let hosted = id.contains("glm") || id.contains("deepseek");
            let defaults: &[&str] = if hosted {
                &["high", "max"]
            } else {
                &["low", "medium", "xhigh"]
            };
            effort_values(values, defaults)
                .into_iter()
                .map(|effort| {
                    if effort == "none" {
                        settings_variant(
                            &effort,
                            &serde_json::json!({"thinking": {"type": "disabled"}}),
                        )
                    } else {
                        settings_variant(
                            &effort,
                            &serde_json::json!({"thinking": {"type": "enabled"}, "effort": effort}),
                        )
                    }
                })
                .collect()
        }
        SupportKind::Toggle => toggle_variants(
            &serde_json::json!({"thinking": {"type": "disabled"}}),
            &serde_json::json!({"thinking": {"type": "enabled"}}),
        ),
        SupportKind::Budget(budget) => budget_variants(
            model,
            budget,
            64_000,
            |tokens| serde_json::json!({"thinking": {"type": "enabled", "budgetTokens": tokens}}),
        ),
    }
}

pub(super) fn minimax_messages_variants(
    model: &ModelInfo,
    support: SupportKind<'_>,
) -> Vec<Variant> {
    let id = model.model_id.to_ascii_lowercase();
    if id.contains("minimax-m2") || id.contains("minimax.m2") {
        return Vec::new();
    }
    let configurable = matches!(support, SupportKind::Toggle)
        || matches!(support, SupportKind::Effort(values) if values.is_empty());
    if !configurable {
        return Vec::new();
    }
    toggle_variants(
        &serde_json::json!({"thinking": {"type": "disabled"}}),
        &serde_json::json!({"thinking": {"type": "adaptive"}}),
    )
}

fn glm_version(lower: &str) -> Option<(u64, u64)> {
    let idx = lower.find("glm")?;
    let mut rest = lower[idx + 3..].trim_start_matches('-');
    let major_end = rest
        .find(|ch: char| !ch.is_ascii_digit())
        .unwrap_or(rest.len());
    if major_end == 0 {
        return None;
    }
    let major = rest[..major_end].parse::<u64>().ok()?;
    rest = &rest[major_end..];
    let minor = if rest.starts_with(['.', '-', 'p']) {
        let after = &rest[1..];
        let minor_end = after
            .find(|ch: char| !ch.is_ascii_digit())
            .unwrap_or(after.len());
        if minor_end > 0 {
            after[..minor_end].parse::<u64>().unwrap_or(0)
        } else {
            0
        }
    } else {
        0
    };
    Some((major, minor))
}
