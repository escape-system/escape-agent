use std::sync::Arc;

use serde_json::{Map, Value};

use super::super::types::{ModelInfo, Variant};
use super::claude_gemini::anthropic_variants;
use super::{
    SupportKind, body_variant, budget_variants, effort_values, settings_variant, toggle_variants,
    with_settings, with_settings_and_body,
};

pub(super) fn openai_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    // Both Go feeds mark HungerG reasoning-capable but omit its effort list.
    // Pin its maximum in the shared synthesizer so feed parsing and later
    // config overlays cannot drop the selectable `#max` variant.
    if model.provider_id == "opencode-go" && model.id == "hungerg-free" {
        return vec![with_settings(
            "max",
            Map::from_iter([(
                "reasoningEffort".to_string(),
                Value::String("max".to_string()),
            )]),
        )];
    }
    let SupportKind::Effort(values) = support else {
        return Vec::new();
    };
    effort_values(values, &["low", "medium", "high"])
        .into_iter()
        .map(|effort| {
            with_settings(
                &effort,
                Map::from_iter([("reasoningEffort".to_string(), Value::String(effort.clone()))]),
            )
        })
        .collect()
}

fn responses_effort_variants(support: SupportKind<'_>, defaults: &[&str]) -> Vec<Variant> {
    let SupportKind::Effort(values) = support else {
        return Vec::new();
    };
    effort_values(values, defaults)
        .into_iter()
        .map(|effort| {
            settings_variant(
                &effort,
                &serde_json::json!({
                    "reasoningEffort": effort,
                    "reasoningSummary": "auto",
                    "include": ["reasoning.encrypted_content"],
                }),
            )
        })
        .collect()
}

pub(super) fn openai_responses_variants(support: SupportKind<'_>) -> Vec<Variant> {
    responses_effort_variants(
        support,
        &["none", "minimal", "low", "medium", "high", "xhigh"],
    )
}

pub(super) fn open_responses_variants(support: SupportKind<'_>) -> Vec<Variant> {
    responses_effort_variants(support, &["low", "medium", "high"])
}

pub(super) fn cloudflare_ai_gateway_variants(
    model: &ModelInfo,
    support: SupportKind<'_>,
) -> Vec<Variant> {
    if model.model_id.starts_with("openai/") {
        return openai_responses_variants(support);
    }
    if model.model_id.starts_with("anthropic/") {
        return anthropic_variants(model, support);
    }
    openai_variants(model, support)
}

pub(super) fn vercel_gateway_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    if model.model_id.starts_with("openai/gpt-") {
        return openai_responses_variants(support);
    }
    if model.model_id.starts_with("spacexai/grok-") {
        return open_responses_variants(support);
    }
    vercel_messages_variants(model, support)
}

pub(super) fn vercel_responses_variants(
    model: &ModelInfo,
    support: SupportKind<'_>,
) -> Vec<Variant> {
    if model.model_id.starts_with("openai/gpt-") {
        openai_responses_variants(support)
    } else {
        open_responses_variants(support)
    }
}

pub(super) fn vercel_messages_variants(
    model: &ModelInfo,
    support: SupportKind<'_>,
) -> Vec<Variant> {
    if model.model_id.starts_with("anthropic/") {
        anthropic_variants(model, support)
    } else {
        vercel_chat_variants(model, support)
    }
}

pub(super) fn vercel_chat_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    match support {
        SupportKind::Effort(_) => openai_variants(model, support),
        SupportKind::Toggle => toggle_variants(
            &serde_json::json!({"thinking": {"type": "disabled"}}),
            &serde_json::json!({"thinking": {"type": "adaptive"}}),
        ),
        SupportKind::Budget(budget) => {
            let ceiling = if model.model_id.starts_with("alibaba/") {
                64_000
            } else {
                model.limit.output.max(1)
            };
            budget_variants(
                model,
                budget,
                ceiling,
                |tokens| serde_json::json!({"thinking": {"type": "enabled", "budgetTokens": tokens}}),
            )
        }
    }
}

pub(super) fn cohere_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    match support {
        SupportKind::Effort(_) => Vec::new(),
        SupportKind::Toggle => toggle_variants(
            &serde_json::json!({"thinking": {"type": "disabled"}}),
            &serde_json::json!({"thinking": {"type": "enabled"}}),
        ),
        SupportKind::Budget(budget) => budget_variants(
            model,
            budget,
            model.limit.output.max(1),
            |tokens| serde_json::json!({"thinking": {"type": "enabled", "tokenBudget": tokens}}),
        ),
    }
}

pub(super) fn deepseek_variants(support: SupportKind<'_>) -> Vec<Variant> {
    match support {
        SupportKind::Effort(values) => effort_values(values, &["low", "high", "max"])
            .into_iter()
            .map(|effort| {
                if effort == "none" {
                    body_variant(
                        &effort,
                        &serde_json::json!({"thinking": {"type": "disabled"}}),
                    )
                } else {
                    with_settings_and_body(
                        &effort,
                        &serde_json::json!({"reasoningEffort": effort}),
                        &serde_json::json!({"thinking": {"type": "enabled"}}),
                    )
                }
            })
            .collect(),
        SupportKind::Toggle => vec![
            body_variant(
                "none",
                &serde_json::json!({"thinking": {"type": "disabled"}}),
            ),
            body_variant(
                "thinking",
                &serde_json::json!({"thinking": {"type": "enabled"}}),
            ),
        ],
        SupportKind::Budget(_) => Vec::new(),
    }
}

pub(super) fn openrouter_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    match support {
        SupportKind::Effort(values) => effort_values(values, &["low", "medium", "high"])
            .into_iter()
            .map(|effort| {
                settings_variant(
                    &effort,
                    &serde_json::json!({"reasoning": {"effort": effort}}),
                )
            })
            .collect(),
        SupportKind::Toggle => toggle_variants(
            &serde_json::json!({"reasoning": {"enabled": false}}),
            &serde_json::json!({"reasoning": {"enabled": true}}),
        ),
        SupportKind::Budget(budget) => budget_variants(
            model,
            budget,
            model.limit.output.max(1),
            |tokens| serde_json::json!({"reasoning": {"max_tokens": tokens}}),
        ),
    }
}

pub(super) fn venice_variants(support: SupportKind<'_>) -> Vec<Variant> {
    match support {
        SupportKind::Effort(values) => effort_values(values, &["low", "medium", "high"])
            .into_iter()
            .map(|effort| {
                settings_variant(&effort, &serde_json::json!({"reasoningEffort": effort}))
            })
            .collect(),
        SupportKind::Toggle => toggle_variants(
            &serde_json::json!({"reasoning": {"enabled": false}}),
            &serde_json::json!({"reasoning": {"enabled": true}}),
        ),
        SupportKind::Budget(_) => Vec::new(),
    }
}

pub(super) fn deepinfra_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    let id = model.model_id.to_ascii_lowercase();
    if id.contains("k2.7-code") || id.contains("k2-7-code") {
        return Vec::new();
    }
    match support {
        SupportKind::Effort(values) => effort_values(values, &["low", "medium", "high"])
            .into_iter()
            .map(|effort| {
                settings_variant(&effort, &serde_json::json!({"reasoningEffort": effort}))
            })
            .collect(),
        SupportKind::Toggle => vec![
            body_variant(
                "none",
                &serde_json::json!({"reasoning": {"enabled": false}}),
            ),
            body_variant(
                "thinking",
                &serde_json::json!({"reasoning": {"enabled": true}}),
            ),
        ],
        SupportKind::Budget(_) => Vec::new(),
    }
}

pub(super) fn workers_ai_variants(support: SupportKind<'_>) -> Vec<Variant> {
    let tpl = |id: &str, thinking: bool| {
        body_variant(
            id,
            &serde_json::json!({"chat_template_kwargs": {"enable_thinking": thinking, "thinking": thinking}}),
        )
    };
    match support {
        SupportKind::Effort(values) => effort_values(values, &["low", "medium", "high"])
            .into_iter()
            .map(|effort| {
                if effort == "none" {
                    tpl(&effort, false)
                } else {
                    settings_variant(&effort, &serde_json::json!({"reasoningEffort": effort}))
                }
            })
            .collect(),
        SupportKind::Toggle => vec![tpl("none", false), tpl("thinking", true)],
        SupportKind::Budget(_) => Vec::new(),
    }
}

pub(super) fn baseten_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    let id = model.model_id.to_ascii_lowercase();
    let tpl = |name: &str, enable: bool| {
        body_variant(
            name,
            &serde_json::json!({"chat_template_args": {"enable_thinking": enable}}),
        )
    };
    match support {
        SupportKind::Effort(values) => {
            let glm = id.contains("glm-5.2") || id.contains("glm-5-2") || id.contains("glm-5p2");
            let ds_pro = id.contains("deepseek-v4-pro-0813");
            effort_values(values, &["low", "medium", "high"])
                .into_iter()
                .map(|effort| {
                    let mut body = Map::new();
                    if glm {
                        body.insert(
                            "chat_template_args".to_string(),
                            serde_json::json!({"enable_thinking": effort != "none"}),
                        );
                    }
                    if ds_pro && effort != "none" {
                        body.insert(
                            "thinking".to_string(),
                            serde_json::json!({"type": "enabled"}),
                        );
                    }
                    Variant {
                        id: crate::catalog::SharedStr::intern(&effort),
                        settings: Some(Arc::new(Map::from_iter([(
                            "reasoningEffort".to_string(),
                            Value::String(effort),
                        )]))),
                        headers: None,
                        body: (!body.is_empty()).then_some(Box::new(body)),
                    }
                })
                .collect()
        }
        SupportKind::Toggle => vec![tpl("none", false), tpl("thinking", true)],
        SupportKind::Budget(_) => Vec::new(),
    }
}

pub(super) fn vertex_chat_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    if !matches!(support, SupportKind::Toggle) {
        return openai_variants(model, support);
    }
    let key = if model.model_id.to_ascii_lowercase().contains("deepseek") {
        "thinking"
    } else {
        "enable_thinking"
    };
    vec![
        body_variant(
            "none",
            &serde_json::json!({"chat_template_kwargs": {key: false}}),
        ),
        body_variant(
            "thinking",
            &serde_json::json!({"chat_template_kwargs": {key: true}}),
        ),
    ]
}

pub(super) fn nvidia_variants(model: &ModelInfo, support: SupportKind<'_>) -> Vec<Variant> {
    let id = model.model_id.to_ascii_lowercase();
    let tpl = |name: &str, kwargs: Value| {
        body_variant(name, &serde_json::json!({"chat_template_kwargs": kwargs}))
    };
    let toggle_key = |key: &str| {
        vec![
            tpl("none", serde_json::json!({key: false})),
            tpl("thinking", serde_json::json!({key: true})),
        ]
    };
    if id.contains("deepseek-v4") {
        return match support {
            SupportKind::Toggle => toggle_key("thinking"),
            SupportKind::Effort(values) => effort_values(values, &["none", "high", "max"])
                .into_iter()
                .map(|effort| {
                    if effort == "none" {
                        tpl(&effort, serde_json::json!({"thinking": false}))
                    } else {
                        tpl(
                            &effort,
                            serde_json::json!({"thinking": true, "reasoning_effort": effort}),
                        )
                    }
                })
                .collect(),
            SupportKind::Budget(_) => Vec::new(),
        };
    }
    if id.contains("kimi-k2.6") || id.contains("kimi-k2-6") {
        return toggle_key("thinking");
    }
    if crate::registry::inference::is_kimi_k3_family(&id) {
        return match support {
            SupportKind::Toggle => toggle_key("thinking"),
            SupportKind::Effort(values) => effort_values(values, &["low", "high", "max"])
                .into_iter()
                .map(|effort| {
                    settings_variant(&effort, &serde_json::json!({"reasoningEffort": effort}))
                })
                .collect(),
            SupportKind::Budget(_) => Vec::new(),
        };
    }
    if id.contains("minimax-m3") {
        return vec![
            tpl("none", serde_json::json!({"thinking_mode": "disabled"})),
            tpl("thinking", serde_json::json!({"thinking_mode": "enabled"})),
        ];
    }
    if id.contains("glm") {
        return vec![
            tpl("none", serde_json::json!({"enable_thinking": false})),
            tpl(
                "thinking",
                serde_json::json!({"enable_thinking": true, "clear_thinking": false}),
            ),
        ];
    }
    let toggle_only = id.contains("qwen") || id.contains("gemma") || id.contains("nemotron");
    match support {
        SupportKind::Effort(values) if toggle_only && values.is_empty() => toggle_key("enable_thinking"),
        SupportKind::Effort(_) => openai_variants(model, support),
        SupportKind::Toggle => toggle_key("enable_thinking"),
        SupportKind::Budget(budget) => budget_variants(model, budget, model.limit.output.max(1), |tokens| {
            serde_json::json!({"chat_template_kwargs": {"enable_thinking": true}, "reasoning_budget": tokens})
        })
        .into_iter()
        .map(|mut variant| {
            variant.body = variant.settings.take().map(|map| Box::new((*map).clone()));
            variant
        })
        .collect(),
    }
}
