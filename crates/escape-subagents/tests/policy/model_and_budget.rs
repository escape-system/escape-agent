use escape_subagents::{
    BudgetError, CandidateFilter, Limits, ModelDefaults, ModelError, ModelSkip, ModelSource,
    SiblingBudget, SkipReason, SpawnBudget, resolve_model, resolve_model_with,
};

use super::helpers::available_models;

#[test]
fn model_resolution_order() {
    let available = available_models();
    let defaults = ModelDefaults::new()
        .with_agent_model("general", "agent/model")
        .with_policy_model("general", "policy/model")
        .with_default_model("default/model");

    let choice = resolve_model(
        Some("call/model"),
        Some("general"),
        defaults.clone(),
        "parent/model",
        &available,
    )
    .expect("call wins");
    assert_eq!(choice.source, ModelSource::Call);
    assert_eq!(choice.source.as_str(), "call");
    assert_eq!(choice.reference, "call/model");
    assert!(choice.skipped.is_empty(), "{:?}", choice.skipped);

    // The chain sits between the call and the agent rows.
    let chain = vec!["chain/model".to_owned()];
    let filter = CandidateFilter::new(&chain, &[]);
    let choice = resolve_model_with(
        None,
        Some("general"),
        defaults.clone(),
        "parent/model",
        &available,
        Some(&filter),
    )
    .expect("chain entry wins over the agent model");
    assert_eq!(choice.reference, "chain/model");
    assert_eq!(choice.source, ModelSource::Chain);
    assert_eq!(choice.source.as_str(), "chain");

    let choice = resolve_model(
        None,
        Some("general"),
        defaults.clone(),
        "parent/model",
        &available,
    )
    .expect("agent config wins next");
    assert_eq!(
        choice,
        escape_subagents::ModelChoice {
            reference: "agent/model".to_owned(),
            source: ModelSource::Agent,
            skipped: Vec::new(),
        }
    );

    let policy_only = ModelDefaults::new().with_policy_model("general", "policy/model");
    let choice = resolve_model(
        None,
        Some("general"),
        policy_only,
        "parent/model",
        &available,
    )
    .expect("policy model wins over the default");
    assert_eq!(choice.reference, "policy/model");

    let default_only = ModelDefaults::new().with_default_model("default/model");
    let choice = resolve_model(
        None,
        Some("general"),
        default_only,
        "parent/model",
        &available,
    )
    .expect("default wins over the parent");
    assert_eq!(choice.source, ModelSource::Default);
    assert_eq!(choice.reference, "default/model");

    let choice = resolve_model(None, None, ModelDefaults::new(), "parent/model", &available)
        .expect("parent is the last resort");
    assert_eq!(choice.source, ModelSource::Parent);
    assert_eq!(choice.reference, "parent/model");

    let mut dotted_catalog = available.clone();
    dotted_catalog.push("anthropic/claude-sonnet-4-5".to_owned());
    let dotted = resolve_model(
        Some("anthropic/claude-sonnet-4.5"),
        Some("general"),
        ModelDefaults::new(),
        "parent/model",
        &dotted_catalog,
    )
    .expect("dot-separated version alias resolves to catalog hyphenated id");
    assert_eq!(dotted.reference, "anthropic/claude-sonnet-4-5");
    assert_eq!(dotted.source, ModelSource::Call);
}

#[test]
fn model_resolution_falls_through_bad_candidates() {
    let available = available_models();
    let defaults = ModelDefaults::new()
        .with_agent_model("general", "agent/model")
        .with_policy_model("general", "policy/model")
        .with_default_model("default/model");
    let chain = vec!["chain/model".to_owned()];
    let filter = CandidateFilter::new(&chain, &[]);

    // An unavailable call model now falls through to the chain entry; the
    // rejected call reference is surfaced in `skipped`.
    let choice = resolve_model_with(
        Some("missing/model"),
        Some("general"),
        defaults,
        "parent/model",
        &available,
        Some(&filter),
    )
    .expect("the next candidate is used, not an error");
    assert_eq!(choice.reference, "chain/model");
    assert_eq!(choice.source, ModelSource::Chain);
    assert_eq!(
        choice.skipped,
        vec![ModelSkip::new(
            "missing/model",
            ModelSource::Call,
            SkipReason::NotAvailable
        )]
    );
    assert_eq!(choice.skipped[0].reason.as_str(), "not_available");

    // An unknown variant is just another unavailable candidate.
    let choice = resolve_model(
        Some("call/model#unknown"),
        None,
        ModelDefaults::new(),
        "parent/model",
        &available,
    )
    .expect("the parent model is used");
    assert_eq!(choice.reference, "parent/model");
    assert_eq!(
        choice.skipped,
        vec![ModelSkip::new(
            "call/model#unknown",
            ModelSource::Call,
            SkipReason::NotAvailable
        )]
    );

    // A malformed call reference falls through too.
    let choice = resolve_model(
        Some("nonsense"),
        None,
        ModelDefaults::new(),
        "parent/model",
        &available,
    )
    .expect("the parent model is used");
    assert_eq!(choice.reference, "parent/model");
    assert_eq!(
        choice.skipped,
        vec![ModelSkip::new(
            "nonsense",
            ModelSource::Call,
            SkipReason::Malformed
        )]
    );
}

#[test]
fn model_errors_carry_the_candidate_chain() {
    let available = available_models();
    // Nothing usable at all: the error carries the ordered chain and every
    // skipped entry, and its Display names each reference with reason/source.
    let chain = vec!["missing/chain".to_owned()];
    let deny = vec!["agent/model".to_owned()];
    let filter = CandidateFilter::new(&chain, &deny);
    let error = resolve_model_with(
        Some("nonsense"),
        Some("general"),
        ModelDefaults::new()
            .with_agent_model("general", "agent/model")
            .with_default_model("missing/default"),
        "missing/parent",
        &available,
        Some(&filter),
    )
    .expect_err("nothing is usable");
    match &error {
        ModelError::NoUsableCandidate { chain, skipped } => {
            let refs: Vec<&str> = chain.iter().map(|entry| entry.reference.as_str()).collect();
            assert_eq!(
                refs,
                [
                    "nonsense",
                    "missing/chain",
                    "agent/model",
                    "missing/default",
                    "missing/parent",
                ]
            );
            let skips: Vec<(&str, &str, &str)> = skipped
                .iter()
                .map(|skip| {
                    (
                        skip.reference.as_str(),
                        skip.reason.as_str(),
                        skip.source.as_str(),
                    )
                })
                .collect();
            assert_eq!(
                skips,
                [
                    ("nonsense", "malformed", "call"),
                    ("missing/chain", "not_available", "chain"),
                    ("agent/model", "denied", "agent"),
                    ("missing/default", "not_available", "default"),
                    ("missing/parent", "not_available", "parent"),
                ]
            );
        }
        other @ ModelError::NoCandidate { .. } => panic!("unexpected error: {other:?}"),
    }
    let message = error.to_string();
    for expected in [
        "nonsense (malformed, call)",
        "missing/chain (not_available, chain)",
        "agent/model (denied, agent)",
        "missing/default (not_available, default)",
        "missing/parent (not_available, parent)",
        "candidates: nonsense (call)",
    ] {
        assert!(message.contains(expected), "{message}");
    }

    // An empty candidate list is a distinct error.
    let error = resolve_model(None, None, ModelDefaults::new(), "", &available)
        .expect_err("no candidate at all");
    assert!(matches!(error, ModelError::NoCandidate { .. }), "{error:?}");
}

#[test]
fn spawn_budget_allows_eight_per_minute() {
    let mut budget = SpawnBudget::new(100, 8);
    for tick in 0..8 {
        assert!(budget.try_spawn(tick * 1_000).is_ok());
    }
    assert!(matches!(
        budget.try_spawn(8_000),
        Err(BudgetError::RateLimited {
            max_per_minute: 8,
            retry_after_ms: 52_000,
        })
    ));
    assert!(budget.try_spawn(60_000).is_ok());
    assert_eq!(budget.total(), 9);

    let mut capped = SpawnBudget::new(2, 8);
    assert!(capped.try_spawn(0).is_ok());
    assert!(capped.try_spawn(0).is_ok());
    assert_eq!(
        capped.try_spawn(0),
        Err(BudgetError::SessionLimit { max: 2 })
    );
    capped.sync_active(1);
    assert!(capped.try_spawn(0).is_ok());
    assert_eq!(
        capped.try_spawn(0),
        Err(BudgetError::SessionLimit { max: 2 })
    );
}

#[test]
fn sibling_budget_allows_twenty_per_minute() {
    let mut budget = SiblingBudget::from_limits(&Limits::default());
    for tick in 0..20 {
        assert!(budget.try_message(tick * 100).is_ok());
    }
    assert!(matches!(
        budget.try_message(2_000),
        Err(BudgetError::RateLimited {
            max_per_minute: 20,
            retry_after_ms: 58_000,
        })
    ));
    assert!(budget.try_message(60_000).is_ok());
}
