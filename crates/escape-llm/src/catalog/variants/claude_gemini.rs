use serde_json::{Map, Value};

use super::super::types::{ModelInfo, Variant};
use super::{
    SupportKind, budget_variants, effort_values, settings_variant, toggle_variants, with_settings,
};

#[derive(Debug)]
struct ClaudeInfo {
    family: Option<String>,
    major: u64,
    minor: u64,
    manual: bool,
    always: bool,
}

fn claude_info(model: &ModelInfo) -> ClaudeInfo {
    let id = model.model_id.to_ascii_lowercase();
    let families = ["opus", "sonnet", "haiku", "fable", "mythos"];
    let mut family = None;
    let mut major = 0;
    let mut minor = 0;
    let tokens: Vec<&str> = id
        .split(|character: char| !character.is_ascii_alphanumeric())
        .collect();
    for (index, token) in tokens.iter().enumerate() {
        if !families.contains(token) {
            continue;
        }
        family = Some((*token).to_string());
        // family-first: claude-sonnet-4-5
        if let Some(number) = tokens
            .get(index + 1)
            .and_then(|token| token.parse::<u64>().ok())
        {
            major = number;
            minor = tokens
                .get(index + 2)
                .and_then(|token| token.parse().ok())
                .unwrap_or(0);
        // version-first: claude-4-5-sonnet
        } else if let (Some(major_token), Some(minor_token)) = (
            index.checked_sub(2).and_then(|index| tokens.get(index)),
            index.checked_sub(1).and_then(|index| tokens.get(index)),
        ) && let (Ok(major_value), Ok(minor_value)) =
            (major_token.parse::<u64>(), minor_token.parse::<u64>())
        {
            major = major_value;
            minor = minor_value;
        }
        break;
    }
    let manual = (major == 3 && minor == 7) || (major == 4 && minor < 6);
    let always = family.as_deref() == Some("fable")
        || family.as_deref() == Some("mythos")
        || id.contains("mythos-preview");
    ClaudeInfo {
        family,
        major,
        minor,
        manual,
        always,
    }
}

fn manual_thinking(model: &ModelInfo) -> Option<Map<String, Value>> {
    let tokens = model.limit.output.min(16_000).saturating_sub(1);
    if tokens < 1024 {
        return None;
    }
    Some(Map::from_iter([(
        "thinking".to_string(),
        Value::Object(Map::from_iter([
            ("type".to_string(), Value::String("enabled".to_string())),
            ("budgetTokens".to_string(), Value::Number(tokens.into())),
        ])),
    )]))
}

#[allow(
    clippy::too_many_lines,
    reason = "Claude effort/budget/toggle variants are a single precedence table"
)]
pub(super) fn anthropic_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    let info = claude_info(model);
    if info.family.is_none() {
        match support {
            SupportKind::Effort(values) => {
                return effort_values(values, &["low", "medium", "high"])
                    .into_iter()
                    .map(|effort| {
                        if effort == "none" {
                            settings_variant(
                                "none",
                                &serde_json::json!({"thinking": {"type": "disabled"}}),
                            )
                        } else {
                            settings_variant(
                                &effort,
                                &serde_json::json!({
                                    "thinking": {"type": "adaptive"},
                                    "effort": effort,
                                }),
                            )
                        }
                    })
                    .collect();
            }
            SupportKind::Toggle => {
                return toggle_variants(
                    &serde_json::json!({"thinking": {"type": "disabled"}}),
                    &serde_json::json!({"thinking": {"type": "adaptive"}}),
                );
            }
            SupportKind::Budget(budget) => {
                return budget_variants(
                    model,
                    budget,
                    32_000,
                    |tokens| serde_json::json!({"thinking": {"type": "enabled", "budgetTokens": tokens}}),
                );
            }
        }
    }

    match support {
        SupportKind::Effort(values) => {
            if info.manual
                && !(info.family.as_deref() == Some("opus") && info.major == 4 && info.minor == 5)
            {
                return anthropic_variants(model, SupportKind::Budget((Some(1024), None)));
            }
            let defaults: Vec<String> = if info.major == 4 && info.minor == 6 {
                ["low", "medium", "high", "max"]
                    .map(str::to_string)
                    .to_vec()
            } else {
                ["low", "medium", "high", "xhigh", "max"]
                    .map(str::to_string)
                    .to_vec()
            };
            let values = if values.is_empty() {
                defaults
            } else {
                values.to_vec()
            };
            let opus45 =
                info.family.as_deref() == Some("opus") && info.major == 4 && info.minor == 5;
            values
                .into_iter()
                .filter(|effort| !(info.always && effort == "none"))
                .map(|effort| {
                    if effort == "none" {
                        return settings_variant(
                            "none",
                            &serde_json::json!({"thinking": {"type": "disabled"}}),
                        );
                    }
                    let mut settings = if opus45 {
                        manual_thinking(model).unwrap_or_else(|| {
                            Map::from_iter([(
                                "thinking".to_string(),
                                serde_json::json!({"type": "enabled"}),
                            )])
                        })
                    } else {
                        Map::from_iter([(
                            "thinking".to_string(),
                            serde_json::json!({"type": "adaptive", "display": "summarized"}),
                        )])
                    };
                    settings.insert("effort".to_string(), Value::String(effort.clone()));
                    with_settings(&effort, settings)
                })
                .collect()
        }
        SupportKind::Toggle => {
            if info.always {
                return Vec::new();
            }
            let thinking = if info.manual {
                manual_thinking(model).unwrap_or_else(|| {
                    Map::from_iter([(
                        "thinking".to_string(),
                        serde_json::json!({"type": "enabled"}),
                    )])
                })
            } else {
                Map::from_iter([(
                    "thinking".to_string(),
                    serde_json::json!({"type": "adaptive", "display": "summarized"}),
                )])
            };
            toggle_variants(
                &serde_json::json!({"thinking": {"type": "disabled"}}),
                &Value::Object(thinking),
            )
        }
        SupportKind::Budget(budget) => budget_variants(
            model,
            budget,
            32_000,
            |tokens| serde_json::json!({"thinking": {"type": "enabled", "budgetTokens": tokens}}),
        ),
    }
}

pub(super) fn gemini_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    match support {
        SupportKind::Effort(values) => effort_values(values, &["low", "medium", "high"])
            .into_iter()
            .map(|effort| {
                with_settings(
                    &effort,
                    serde_json::json!({"thinkingConfig": {"includeThoughts": true, "thinkingLevel": effort}})
                        .as_object()
                        .cloned()
                        .unwrap_or_default(),
                )
            })
            .collect(),
        SupportKind::Budget(budget) => budget_variants(
            model,
            budget,
            model.limit.output.max(1),
            |tokens| serde_json::json!({"thinkingConfig": {"includeThoughts": true, "thinkingBudget": tokens}}),
        ),
        SupportKind::Toggle => toggle_variants(
            &serde_json::json!({"thinkingConfig": {"includeThoughts": false, "thinkingBudget": 0}}),
            &serde_json::json!({"thinkingConfig": {"includeThoughts": true, "thinkingBudget": -1}}),
        ),
    }
}
