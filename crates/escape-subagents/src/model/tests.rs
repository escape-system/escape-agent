use super::*;

fn catalog() -> Vec<String> {
    [
        "google/gemini-3-pro",
        "test/alpha",
        "test/beta",
        "test/gamma",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn refs(list: &[String]) -> Vec<&str> {
    list.iter().map(String::as_str).collect()
}

#[test]
fn call_wins_over_the_chain() {
    let available = catalog();
    let chain = vec!["test/gamma".to_owned()];
    let filter = CandidateFilter::new(&chain, &[]);
    let choice = resolve_model_with(
        Some("test/alpha"),
        None,
        ModelDefaults::new(),
        "test/beta",
        &available,
        Some(&filter),
    )
    .expect("call wins");
    assert_eq!(choice.reference, "test/alpha");
    assert_eq!(choice.source, ModelSource::Call);
    assert_eq!(choice.source.as_str(), "call");
    assert!(choice.skipped.is_empty(), "{:?}", choice.skipped);
}

#[test]
fn chain_entries_come_before_agent_default_and_parent() {
    let available = catalog();
    let chain = vec!["test/gamma".to_owned(), "test/beta".to_owned()];
    let filter = CandidateFilter::new(&chain, &[]);
    let defaults = ModelDefaults::new()
        .with_agent_model("general", "test/alpha")
        .with_policy_model("general", "test/alpha")
        .with_default_model("test/alpha");
    let choice = resolve_model_with(
        None,
        Some("general"),
        defaults,
        "test/alpha",
        &available,
        Some(&filter),
    )
    .expect("the first chain entry wins");
    assert_eq!(choice.reference, "test/gamma");
    assert_eq!(choice.source, ModelSource::Chain);
    assert_eq!(choice.source.as_str(), "chain");
    assert!(choice.skipped.is_empty(), "{:?}", choice.skipped);

    // Declared order is preserved, not sorted.
    let chain = vec!["test/beta".to_owned(), "test/gamma".to_owned()];
    let filter = CandidateFilter::new(&chain, &[]);
    let choice = resolve_model_with(
        None,
        None,
        ModelDefaults::new(),
        "test/alpha",
        &available,
        Some(&filter),
    )
    .expect("declared order wins");
    assert_eq!(choice.reference, "test/beta");
    assert_eq!(choice.source, ModelSource::Chain);
}

#[test]
fn unavailable_call_falls_through_to_the_chain() {
    let available = catalog();
    let chain = vec!["test/gamma".to_owned()];
    let filter = CandidateFilter::new(&chain, &[]);
    let choice = resolve_model_with(
        Some("test/retired"),
        None,
        ModelDefaults::new(),
        "test/alpha",
        &available,
        Some(&filter),
    )
    .expect("an unavailable call falls through");
    assert_eq!(choice.reference, "test/gamma");
    assert_eq!(choice.source, ModelSource::Chain);
    assert_eq!(
        choice.skipped,
        vec![ModelSkip::new(
            "test/retired",
            ModelSource::Call,
            SkipReason::NotAvailable
        )]
    );
}

#[test]
fn malformed_call_falls_through() {
    let available = catalog();
    let chain = vec!["test/gamma".to_owned()];
    let filter = CandidateFilter::new(&chain, &[]);
    let choice = resolve_model_with(
        Some("nonsense"),
        None,
        ModelDefaults::new(),
        "test/alpha",
        &available,
        Some(&filter),
    )
    .expect("a malformed call falls through");
    assert_eq!(choice.reference, "test/gamma");
    assert_eq!(
        choice.skipped,
        vec![ModelSkip::new(
            "nonsense",
            ModelSource::Call,
            SkipReason::Malformed
        )]
    );
    assert_eq!(choice.skipped[0].reason.as_str(), "malformed");
}

#[test]
fn deny_is_variant_insensitive_and_is_reported() {
    let available = catalog();
    let deny = vec!["test/beta".to_owned()];
    let filter = CandidateFilter::new(&[], &deny);
    let choice = resolve_model_with(
        Some("test/beta#low"),
        None,
        ModelDefaults::new(),
        "test/gamma",
        &available,
        Some(&filter),
    )
    .expect("the variant of a denied model is denied too");
    assert_eq!(choice.reference, "test/gamma");
    assert_eq!(choice.source, ModelSource::Parent);
    assert_eq!(
        choice.skipped,
        vec![ModelSkip::new(
            "test/beta#low",
            ModelSource::Call,
            SkipReason::Denied
        )]
    );
    assert_eq!(choice.skipped[0].reason.as_str(), "denied");
}

#[test]
fn duplicate_reference_keeps_the_highest_source() {
    let available = catalog();
    let chain = vec!["test/alpha".to_owned(), "test/beta".to_owned()];
    let filter = CandidateFilter::new(&chain, &[]);
    let choice = resolve_model_with(
        Some("test/alpha"),
        None,
        ModelDefaults::new(),
        "",
        &available,
        Some(&filter),
    )
    .expect("the call reference wins its duplicate");
    assert_eq!(choice.reference, "test/alpha");
    assert_eq!(choice.source, ModelSource::Call);
    assert!(choice.skipped.is_empty(), "{:?}", choice.skipped);

    // The duplicate is gone from the chain, not merely ignored on pick.
    let error = resolve_model_with(
        Some("test/alpha"),
        None,
        ModelDefaults::new(),
        "",
        &[],
        Some(&filter),
    )
    .expect_err("nothing is available");
    match error {
        crate::ModelError::NoUsableCandidate { chain, skipped } => {
            assert_eq!(
                chain,
                vec![
                    ModelCandidate::new("test/alpha", ModelSource::Call),
                    ModelCandidate::new("test/beta", ModelSource::Chain),
                ]
            );
            assert_eq!(
                skipped,
                vec![
                    ModelSkip::new("test/alpha", ModelSource::Call, SkipReason::NotAvailable),
                    ModelSkip::new("test/beta", ModelSource::Chain, SkipReason::NotAvailable),
                ]
            );
        }
        other @ crate::ModelError::NoCandidate { .. } => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn empty_candidate_list_is_no_candidate() {
    let available = catalog();
    let error = resolve_model(None, None, ModelDefaults::new(), "", &available)
        .expect_err("no candidate at all");
    match error {
        crate::ModelError::NoCandidate { chain } => assert!(chain.is_empty(), "{chain:?}"),
        other @ crate::ModelError::NoUsableCandidate { .. } => {
            panic!("unexpected error: {other:?}")
        }
    }

    // A deny list that empties the chain is still no candidate.
    let deny = vec!["test/alpha".to_owned()];
    let filter = CandidateFilter::new(&[], &deny);
    let error = resolve_model_with(
        Some("test/alpha"),
        None,
        ModelDefaults::new(),
        "",
        &available,
        Some(&filter),
    )
    .expect_err("everything was denied");
    assert!(
        matches!(error, crate::ModelError::NoUsableCandidate { .. }),
        "{error:?}"
    );
}

#[test]
fn all_bad_candidates_report_the_chain_and_every_skip() {
    let available = catalog();
    let chain = vec!["test/retired".to_owned()];
    let filter = CandidateFilter::new(&chain, &[]);
    let error = resolve_model_with(
        Some("nonsense"),
        None,
        ModelDefaults::new(),
        "",
        &available,
        Some(&filter),
    )
    .expect_err("nothing is usable");
    let message = match &error {
        crate::ModelError::NoUsableCandidate { chain, skipped } => {
            assert_eq!(
                chain,
                &vec![
                    ModelCandidate::new("nonsense", ModelSource::Call),
                    ModelCandidate::new("test/retired", ModelSource::Chain),
                ]
            );
            assert_eq!(
                skipped,
                &vec![
                    ModelSkip::new("nonsense", ModelSource::Call, SkipReason::Malformed),
                    ModelSkip::new("test/retired", ModelSource::Chain, SkipReason::NotAvailable),
                ]
            );
            error.to_string()
        }
        other @ crate::ModelError::NoCandidate { .. } => panic!("unexpected error: {other:?}"),
    };
    assert_eq!(
        message,
        "no usable model candidate; skipped: nonsense (malformed, call), \
         test/retired (not_available, chain); candidates: nonsense (call), \
         test/retired (chain)"
    );
    assert_eq!(SkipReason::Malformed.as_str(), "malformed");
    assert_eq!(SkipReason::NotAvailable.as_str(), "not_available");
    assert_eq!(SkipReason::Denied.as_str(), "denied");
}

#[test]
fn dot_separated_version_alias_resolves() {
    let mut available = catalog();
    available.push("anthropic/claude-sonnet-4-5".to_owned());
    let choice = resolve_model(
        Some("anthropic/claude-sonnet-4.5"),
        None,
        ModelDefaults::new(),
        "test/alpha",
        &available,
    )
    .expect("dot-separated version alias resolves");
    assert_eq!(choice.reference, "anthropic/claude-sonnet-4-5");
    assert_eq!(choice.source, ModelSource::Call);
    assert!(choice.skipped.is_empty(), "{:?}", choice.skipped);
    assert_eq!(
        refs(&available),
        [
            "google/gemini-3-pro",
            "test/alpha",
            "test/beta",
            "test/gamma",
            "anthropic/claude-sonnet-4-5",
        ]
    );
}

#[test]
fn explicit_default_variant_suffix_resolves_to_base_model() {
    let available = catalog();
    let choice = resolve_model(
        Some("test/alpha#default"),
        None,
        ModelDefaults::new(),
        "",
        &available,
    )
    .expect("#default resolves to base model");
    assert_eq!(choice.reference, "test/alpha");
}
