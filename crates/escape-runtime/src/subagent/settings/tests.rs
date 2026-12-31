use std::collections::BTreeMap;

use escape_llm::FailureKind;
use serde_json::json;

use super::policy::{
    FallbackPolicy, ModelsConfigError, ModelsPolicy, model_key, parse_models_policy,
};
use super::quota::{ModelBudget, QuotaPolicy};

fn quota_of(parsed: &ModelsPolicy) -> QuotaPolicy {
    parsed.quota.clone().expect("quota parsed")
}

#[test]
fn models_policy_parses_a_valid_document() {
    let parsed = parse_models_policy(&json!({
        "chain": ["google/gemini-3-pro", "opencode-go/glm-5.3-flash"],
        "chains": {"coordinator": ["google/gemini-3-pro"]},
        "fallback": {"on": ["empty_response", "quota"], "max_hops": 1},
        "quota": {
            "reserve_percent": 10,
            "window_hours": 5,
            "default": {"max_cost_usd": 5.0, "max_requests": 100},
            "models": {"google/gemini-3-pro#thinking": {"max_cost_usd": 2.0}},
        },
    }));
    assert_eq!(parsed.error, None);
    assert_eq!(parsed.chain.len(), 2);
    assert_eq!(
        parsed.chains.get("coordinator"),
        Some(&vec!["google/gemini-3-pro".to_owned()])
    );
    assert_eq!(
        parsed.fallback.on,
        vec![FailureKind::EmptyResponse, FailureKind::Quota]
    );
    assert_eq!(parsed.fallback.max_hops, 1);
    assert!(parsed.fallback.configured);

    let quota = quota_of(&parsed);
    assert_eq!(quota.reserve_percent, 10);
    assert_eq!(quota.window_hours, 5);
    assert_eq!(quota.default.max_requests, Some(100));
    assert!(
        quota
            .default
            .max_cost_usd
            .is_some_and(|max| (max - 5.0).abs() < 1e-9)
    );
    // The variant suffix is stripped, so a variant shares its base budget.
    let per_model = quota.models.get("google/gemini-3-pro").expect("per-model");
    assert_eq!(per_model.max_requests, None);
    assert!(
        per_model
            .max_cost_usd
            .is_some_and(|max| (max - 2.0).abs() < 1e-9)
    );
}

#[test]
fn models_policy_absent_section_is_the_default_policy() {
    // `models_section()` always hands the parser an object; an absent key
    // therefore reaches it as `{}`.
    let parsed = parse_models_policy(&json!({}));
    assert_eq!(parsed.error, None);
    assert!(parsed.chain.is_empty());
    assert!(parsed.chains.is_empty());
    assert!(parsed.quota.is_none());
    let expected = FallbackPolicy {
        on: Vec::new(),
        max_hops: 0,
        configured: false,
    };
    assert_eq!(parsed.fallback, expected);
}

#[test]
fn malformed_models_values_become_typed_errors() {
    let cases = [
        (
            json!({"quota": {"reserve_percent": "ten"}}),
            "ReservePercent",
        ),
        (json!({"quota": {"window_hours": -5}}), "WindowHours"),
        (json!({"quota": []}), "BudgetShape"),
        (
            json!({"quota": {"default": {"max_cost_usd": -1}}}),
            "MaxCost",
        ),
        (
            json!({"quota": {"default": {"max_requests": "many"}}}),
            "MaxRequests",
        ),
        (json!({"fallback": {"max_hops": 9}}), "FallbackMaxHops"),
        (json!({"fallback": {"on": ["auth"]}}), "FallbackOn"),
        (json!({"chain": "google/gemini-3-pro"}), "ChainShape"),
        (json!({"chains": []}), "ChainsShape"),
        (json!({"chain": [""]}), "ChainEntry"),
    ];
    for (document, expected) in cases {
        let error = parse_models_policy(&document)
            .error
            .unwrap_or_else(|| panic!("{document} must not parse silently"));
        let name = match &error {
            ModelsConfigError::ReservePercent { .. } => "ReservePercent",
            ModelsConfigError::WindowHours { .. } => "WindowHours",
            ModelsConfigError::BudgetShape { .. } => "BudgetShape",
            ModelsConfigError::MaxCost { .. } => "MaxCost",
            ModelsConfigError::MaxRequests { .. } => "MaxRequests",
            ModelsConfigError::FallbackMaxHops { .. } => "FallbackMaxHops",
            ModelsConfigError::FallbackOn { .. } => "FallbackOn",
            ModelsConfigError::ChainShape { .. } => "ChainShape",
            ModelsConfigError::ChainsShape => "ChainsShape",
            ModelsConfigError::ChainEntry { .. } => "ChainEntry",
        };
        assert_eq!(name, expected, "{document}: {error}");
        // Typed, displayed and never a panic: the message names the field.
        assert!(!error.to_string().is_empty());
    }
}

#[test]
fn out_of_range_quota_integers_clamp_rather_than_failing() {
    // Pins the implemented behavior (`parse_quota` clamps on purpose): the
    // typed error is reserved for non-integers. Asserting the clamp keeps a
    // future "reject out-of-range" change honest instead of silent.
    let parsed = parse_models_policy(&json!({
        "quota": {"reserve_percent": 150, "window_hours": 0},
    }));
    assert_eq!(parsed.error, None);
    let quota = quota_of(&parsed);
    assert_eq!(quota.reserve_percent, 100);
    assert_eq!(quota.window_hours, 1);

    let wide = quota_of(&parse_models_policy(&json!({
        "quota": {"window_hours": 1000},
    })));
    assert_eq!(wide.window_hours, 720);
}

#[test]
fn integral_floats_parse_as_quota_integers() {
    // Regression: `PUT /api/config/models` used to persist
    // `"reserve_percent": 10.0`. `as_u64` returned `None` for that float,
    // so the parser emitted `ReservePercent` and every subagent spawn hard
    // failed. JSON numbers are untyped: an integral float is the same value.
    let parsed = parse_models_policy(&json!({
        "quota": {
            "reserve_percent": 10.0,
            "window_hours": 5.0,
            "default": {"max_cost_usd": 5.0, "max_requests": 100.0},
        },
        "fallback": {"max_hops": 1.0},
    }));
    assert_eq!(parsed.error, None, "{:?}", parsed.error);
    let quota = quota_of(&parsed);
    assert_eq!(quota.reserve_percent, 10);
    assert_eq!(quota.window_hours, 5);
    assert_eq!(quota.default.max_requests, Some(100));
    assert_eq!(parsed.fallback.max_hops, 1);

    // The integer spelling is unchanged.
    let ints = quota_of(&parse_models_policy(&json!({
        "quota": {"reserve_percent": 10, "window_hours": 5},
    })));
    assert_eq!(ints.reserve_percent, 10);
    assert_eq!(ints.window_hours, 5);

    // A zero reserve survives either spelling.
    let zero = quota_of(&parse_models_policy(&json!({
        "quota": {"reserve_percent": 0.0, "window_hours": 0.0},
    })));
    assert_eq!(zero.reserve_percent, 0);
    assert_eq!(zero.window_hours, 1);
}

#[test]
fn integral_float_quota_values_still_clamp() {
    let high = quota_of(&parse_models_policy(&json!({
        "quota": {"reserve_percent": 1000.0, "window_hours": 1000.0},
    })));
    assert_eq!(high.reserve_percent, 100);
    assert_eq!(high.window_hours, 720);
    // Same clamp as the integer spelling.
    let high_int = quota_of(&parse_models_policy(&json!({
        "quota": {"reserve_percent": 1000, "window_hours": 1000},
    })));
    assert_eq!(high_int.reserve_percent, high.reserve_percent);
    assert_eq!(high_int.window_hours, high.window_hours);
}

#[test]
fn genuine_non_integers_still_error_after_the_float_leniency() {
    let cases = [
        (
            json!({"quota": {"reserve_percent": "ten"}}),
            "ReservePercent",
        ),
        (json!({"quota": {"reserve_percent": -5}}), "ReservePercent"),
        (
            json!({"quota": {"reserve_percent": 10.5}}),
            "ReservePercent",
        ),
        (
            json!({"quota": {"reserve_percent": true}}),
            "ReservePercent",
        ),
        (json!({"quota": {"window_hours": 5.5}}), "WindowHours"),
        (
            json!({"quota": {"default": {"max_requests": 1.5}}}),
            "MaxRequests",
        ),
        (json!({"fallback": {"max_hops": 1.5}}), "FallbackMaxHops"),
    ];
    for (document, expected) in cases {
        let error = parse_models_policy(&document)
            .error
            .unwrap_or_else(|| panic!("{document} must not parse silently"));
        let name = match &error {
            ModelsConfigError::ReservePercent { .. } => "ReservePercent",
            ModelsConfigError::WindowHours { .. } => "WindowHours",
            ModelsConfigError::MaxRequests { .. } => "MaxRequests",
            ModelsConfigError::FallbackMaxHops { .. } => "FallbackMaxHops",
            other => panic!("{document}: unexpected {other:?}"),
        };
        assert_eq!(name, expected, "{document}: {error}");
    }
}

#[test]
fn usable_fraction_is_the_share_left_after_the_reserve() {
    let fraction = |reserve: u8| {
        QuotaPolicy {
            reserve_percent: reserve,
            window_hours: 5,
            default: ModelBudget::default(),
            models: BTreeMap::new(),
        }
        .usable_fraction()
    };
    assert!((fraction(0) - 1.0).abs() < f64::EPSILON);
    assert!((fraction(10) - 0.9).abs() < 1e-9);
    assert!((fraction(50) - 0.5).abs() < f64::EPSILON);
    assert!((fraction(100) - 0.0).abs() < f64::EPSILON);
}

#[test]
fn budget_is_limited_only_when_a_cap_is_set() {
    assert!(!ModelBudget::default().is_limited());
    // A zero cap is still a cap: the model is exhausted from the start.
    assert!(
        ModelBudget {
            max_cost_usd: Some(0.0),
            max_requests: None,
        }
        .is_limited()
    );
    assert!(
        ModelBudget {
            max_cost_usd: None,
            max_requests: Some(1),
        }
        .is_limited()
    );
}

#[test]
fn budget_for_prefers_the_per_model_entry_over_the_default() {
    let quota = QuotaPolicy {
        reserve_percent: 10,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: Some(5.0),
            max_requests: Some(100),
        },
        models: BTreeMap::from([(
            "google/gemini-3-pro".to_owned(),
            ModelBudget {
                max_cost_usd: Some(2.0),
                max_requests: None,
            },
        )]),
    };
    let per_model = quota
        .budget_for("google/gemini-3-pro#thinking")
        .expect("per-model entry");
    assert_eq!(per_model.max_requests, None);
    let default = quota
        .budget_for("opencode-go/glm-5.3-flash")
        .expect("default entry");
    assert_eq!(default.max_requests, Some(100));

    // An unlimited default denies nothing: no budget means no quota.
    let unlimited = QuotaPolicy {
        reserve_percent: 10,
        window_hours: 5,
        default: ModelBudget::default(),
        models: BTreeMap::new(),
    };
    assert!(unlimited.budget_for("any/model").is_none());
}

#[test]
fn model_key_strips_only_the_variant_suffix() {
    assert_eq!(
        model_key("google/gemini-3-pro#thinking"),
        "google/gemini-3-pro"
    );
    assert_eq!(model_key("google/gemini-3-pro"), "google/gemini-3-pro");
    assert_eq!(model_key("#weird"), "");
}

#[test]
fn chain_for_selects_the_agent_chain_and_is_empty_without_config() {
    // The empty slice is the predicate `prepare_spawn_context` uses to take
    // the legacy `resolve_model` path (no filter, no quota reads).
    let empty = parse_models_policy(&json!({}));
    assert!(empty.chain_for("build").is_empty());

    let parsed = parse_models_policy(&json!({
        "chain": ["opencode-go/glm-5.3-flash"],
        "chains": {"coordinator": ["google/gemini-3-pro"]},
    }));
    assert_eq!(
        parsed.chain_for("coordinator"),
        ["google/gemini-3-pro".to_owned()].as_slice()
    );
    assert_eq!(
        parsed.chain_for("build"),
        ["opencode-go/glm-5.3-flash".to_owned()].as_slice()
    );
}

#[test]
fn fallback_allows_is_always_false_while_config_tracking_stays_honest() {
    let parsed = parse_models_policy(&json!({
        "fallback": {"on": ["empty_response", "transport"], "max_hops": 2}
    }));
    assert_eq!(parsed.error, None);
    assert!(parsed.fallback.configured);
    assert_eq!(
        parsed.fallback.on,
        vec![FailureKind::EmptyResponse, FailureKind::Transport]
    );
    for kind in [
        FailureKind::Quota,
        FailureKind::RateLimit,
        FailureKind::ModelUnavailable,
        FailureKind::EmptyResponse,
        FailureKind::Transport,
        FailureKind::Auth,
        FailureKind::InvalidRequest,
    ] {
        assert!(!parsed.fallback.allows(kind), "{kind:?}");
    }
    assert!(parsed.fallback.disabled_by_config().is_empty());
}

#[test]
fn disabled_by_config_and_effective_on_report_raw_config_compat() {
    let empty = parse_models_policy(&json!({"fallback": {"on": []}}));
    assert_eq!(empty.error, None);
    assert!(!empty.fallback.allows(FailureKind::Quota));
    assert_eq!(
        empty.fallback.disabled_by_config(),
        vec!["empty_response", "transport"]
    );
    assert_eq!(
        empty.fallback.effective_on(),
        vec![FailureKind::Quota, FailureKind::RateLimit]
    );

    let default = parse_models_policy(&json!({}));
    assert!(default.fallback.disabled_by_config().is_empty());

    let partial = parse_models_policy(&json!({"fallback": {"on": ["transport"]}}));
    assert_eq!(
        partial.fallback.disabled_by_config(),
        vec!["empty_response"]
    );

    let recovery_only = parse_models_policy(&json!({"fallback": {"on": ["quota"]}}));
    assert_eq!(
        recovery_only.fallback.disabled_by_config(),
        vec!["empty_response", "transport"]
    );
}

#[test]
fn quota_budget_and_candidate_lookup_normalize_dots_variants_and_disabled_providers() {
    let policy = parse_models_policy(&json!({
        "quota": {
            "models": {
                "anthropic/claude-sonnet-4.5": { "max_requests": 10 }
            }
        }
    }));
    let quota = policy.quota.expect("quota");
    assert_eq!(
        quota
            .budget_for("anthropic/claude-sonnet-4-5#high")
            .and_then(|b| b.max_requests),
        Some(10)
    );

    let mut catalog = escape_llm::Catalog::default();
    catalog
        .apply_config(&json!({
            "acme": {
                "enabled": true,
                "models": { "alpha-4-5": { "name": "Alpha" } }
            },
            "off": {
                "disabled": true,
                "models": { "beta": { "name": "Beta" } }
            }
        }))
        .expect("apply config");

    let client = escape_llm::SharedLlmClient::new(escape_llm::LlmClient::new().expect("client"));
    let empty_registry = crate::runtime::HarnessRegistry::new();
    let avail = super::candidate_available_models(
        &["acme/alpha-4.5#default".to_owned(), "off/beta".to_owned()],
        &catalog,
        &client,
        &empty_registry,
    );
    assert_eq!(avail, vec!["acme/alpha-4-5"]);
}

#[test]
fn quota_evaluate_matches_reserve_and_request_boundaries() {
    let usage = |cost: f64, requests: i64| {
        vec![escape_store::ModelUsageRow {
            provider_id: "test".to_owned(),
            model_id: "alpha".to_owned(),
            requests,
            tokens_in: 1,
            tokens_out: 1,
            tokens_reasoning: 0,
            cost,
        }]
    };

    // reserve_percent = 0, max_cost_usd = 0.0 -> immediately limited at 0 spend.
    let zero_cost = QuotaPolicy {
        reserve_percent: 0,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: Some(0.0),
            max_requests: None,
        },
        models: BTreeMap::new(),
    };
    let s = zero_cost.evaluate("test/alpha", &[]).expect("state");
    assert!(s.over_cost && s.limited);
    assert_eq!(s.remaining_percent, Some(0.0));

    // reserve_percent = 100 -> spend nothing.
    let full_reserve = QuotaPolicy {
        reserve_percent: 100,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: Some(10.0),
            max_requests: Some(10),
        },
        models: BTreeMap::new(),
    };
    let s = full_reserve.evaluate("test/alpha", &[]).expect("state");
    assert!(s.over_cost && s.over_requests && s.limited);
    assert_eq!(s.remaining_percent, Some(0.0));
    assert_eq!(s.remaining_requests, Some(0));

    // reserve_percent = 10, max_requests = 3 -> div_ceil(270, 100) = 3 usable.
    let req_three = QuotaPolicy {
        reserve_percent: 10,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: None,
            max_requests: Some(3),
        },
        models: BTreeMap::new(),
    };
    let below = req_three
        .evaluate("test/alpha", &usage(0.0, 2))
        .expect("below");
    assert!(!below.over_requests && !below.limited);
    assert_eq!(below.remaining_requests, Some(1));
    let at = req_three
        .evaluate("test/alpha", &usage(0.0, 3))
        .expect("at");
    assert!(at.over_requests && at.limited);
    assert_eq!(at.remaining_requests, Some(0));
    assert_eq!(at.remaining_percent, Some(0.0));

    // reserve_percent = 10, max_requests = 10 -> usable = 9.
    let req_ten = QuotaPolicy {
        reserve_percent: 10,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: None,
            max_requests: Some(10),
        },
        models: BTreeMap::new(),
    };
    let below = req_ten
        .evaluate("test/alpha", &usage(0.0, 8))
        .expect("below 9");
    assert!(!below.limited);
    assert_eq!(below.remaining_requests, Some(1));
    let at = req_ten
        .evaluate("test/alpha", &usage(0.0, 9))
        .expect("at 9");
    assert!(at.over_requests && at.limited);
    assert_eq!(at.remaining_requests, Some(0));

    // reserve_percent = 0, max_requests = 0 -> immediately exhausted.
    let req_zero = QuotaPolicy {
        reserve_percent: 0,
        window_hours: 5,
        default: ModelBudget {
            max_cost_usd: None,
            max_requests: Some(0),
        },
        models: BTreeMap::new(),
    };
    let s = req_zero.evaluate("test/alpha", &[]).expect("zero");
    assert!(s.over_requests && s.limited);
    assert_eq!(s.remaining_requests, Some(0));
    assert_eq!(s.remaining_percent, Some(0.0));
}
