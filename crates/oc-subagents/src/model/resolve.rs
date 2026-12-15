//! Candidate chain assembly, normalization, and resolution logic.

use std::collections::BTreeSet;

use super::{
    CandidateFilter, ModelCandidate, ModelChoice, ModelDefaults, ModelSkip, ModelSource, SkipReason,
};

/// Resolve the child's model reference.
///
/// `available` is the catalog's exact reference list (`provider/id[#variant]`).
/// An unknown variant fails membership; that candidate is skipped and the next
/// one is tried.
pub fn resolve_model(
    call: Option<&str>,
    agent: Option<&str>,
    defaults: ModelDefaults,
    parent: &str,
    available: &[String],
) -> Result<ModelChoice, crate::ModelError> {
    resolve_model_with(call, agent, defaults, parent, available, None)
}

/// [`resolve_model`] with an optional candidate filter.
///
/// The merged list is built in this order: call model, `filter.chain` entries
/// in declared order, `agents.<id>.model`, `subagents.agents.<id>.model`,
/// `subagents.default_model`, parent session model. Entries with an empty or
/// whitespace-only reference are ignored, as are repeats of an earlier exact
/// reference (first occurrence wins, so a chain entry cannot shadow the call).
/// `filter.deny` then removes matching models variant-insensitively.
///
/// The first well-formed candidate present in `available` wins. Every rejected
/// candidate is reported in [`ModelChoice::skipped`]; if the list is empty the
/// error is [`crate::ModelError::NoCandidate`], and if nothing in it is usable
/// the error is [`crate::ModelError::NoUsableCandidate`].
pub fn resolve_model_with(
    call: Option<&str>,
    agent: Option<&str>,
    defaults: ModelDefaults,
    parent: &str,
    available: &[String],
    filter: Option<&CandidateFilter<'_>>,
) -> Result<ModelChoice, crate::ModelError> {
    let ModelDefaults {
        agent_models,
        policy_models,
        default_model,
    } = defaults;

    let mut merged: Vec<ModelCandidate> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();

    if let Some(reference) = call {
        push_candidate(&mut merged, &mut seen, reference, ModelSource::Call);
    }
    if let Some(filter) = filter {
        for reference in filter.chain {
            push_candidate(&mut merged, &mut seen, reference, ModelSource::Chain);
        }
    }
    if let Some(agent) = agent {
        if let Some(reference) = agent_models.get(agent) {
            push_candidate(&mut merged, &mut seen, reference, ModelSource::Agent);
        }
        if let Some(reference) = policy_models.get(agent) {
            push_candidate(&mut merged, &mut seen, reference, ModelSource::Agent);
        }
    }
    if let Some(reference) = default_model {
        push_candidate(&mut merged, &mut seen, &reference, ModelSource::Default);
    }
    push_candidate(&mut merged, &mut seen, parent, ModelSource::Parent);

    if merged.is_empty() {
        return Err(crate::ModelError::NoCandidate { chain: merged });
    }

    // Denial is per model, not per variant: a quota is tracked on
    // `provider/id`, so denying the model denies every variant of it. Every
    // unusable candidate is recorded in `skipped` at its original position.
    let mut skipped: Vec<ModelSkip> = Vec::new();
    for candidate in &merged {
        let denied = filter.is_some_and(|filter| {
            filter
                .deny
                .iter()
                .any(|denied| same_model(denied, &candidate.reference))
        });
        if denied {
            skipped.push(ModelSkip::new(
                candidate.reference.clone(),
                candidate.source,
                SkipReason::Denied,
            ));
            continue;
        }
        if !well_formed(&candidate.reference) {
            skipped.push(ModelSkip::new(
                candidate.reference.clone(),
                candidate.source,
                SkipReason::Malformed,
            ));
            continue;
        }
        if let Some(exact) = lookup_available(&candidate.reference, available) {
            return Ok(ModelChoice {
                reference: exact,
                source: candidate.source,
                skipped,
            });
        }
        skipped.push(ModelSkip::new(
            candidate.reference.clone(),
            candidate.source,
            SkipReason::NotAvailable,
        ));
    }

    Err(crate::ModelError::NoUsableCandidate {
        chain: merged,
        skipped,
    })
}

/// Append a candidate unless its reference is blank or already present.
///
/// Exact-string dedup only: `ModelSource` still records the first origin, so a
/// chain entry that repeats the call reference is dropped, not preferred.
fn push_candidate(
    merged: &mut Vec<ModelCandidate>,
    seen: &mut BTreeSet<String>,
    reference: &str,
    source: ModelSource,
) {
    if reference.trim().is_empty() || !seen.insert(reference.to_owned()) {
        return;
    }
    merged.push(ModelCandidate::new(reference, source));
}

/// Exact catalog reference or the dot-to-hyphen alias `resolve_model` has
/// always accepted.
fn lookup_available(reference: &str, available: &[String]) -> Option<String> {
    if let Some(exact) = available.iter().find(|model| *model == reference) {
        return Some(exact.clone());
    }
    let normalized_chosen = normalize_model_ref(reference);
    available
        .iter()
        .find(|model| normalize_model_ref(model) == normalized_chosen)
        .cloned()
}

fn normalize_model_ref(reference: &str) -> String {
    match reference.split_once('#') {
        Some((base, variant)) if variant.eq_ignore_ascii_case("default") => {
            base.to_ascii_lowercase().replace('.', "-")
        }
        Some((base, variant)) => format!(
            "{}#{}",
            base.to_ascii_lowercase().replace('.', "-"),
            variant
        ),
        None => reference.to_ascii_lowercase().replace('.', "-"),
    }
}

/// `provider/id` or `provider/id#variant`.
fn well_formed(reference: &str) -> bool {
    let (base, variant) = match reference.split_once('#') {
        Some((base, variant)) => (base, Some(variant)),
        None => (reference, None),
    };
    if variant.is_some_and(|variant| variant.is_empty() || variant.contains('#')) {
        return false;
    }
    match base.split_once('/') {
        Some((provider, id)) => !provider.is_empty() && !id.is_empty(),
        None => false,
    }
}

/// Equality on the model (variant-insensitive): quota is tracked per
/// `provider/id`, so denying a model removes all of its variants.
fn same_model(left: &str, right: &str) -> bool {
    normalize_model_ref(model_base(left)) == normalize_model_ref(model_base(right))
}

/// Variant-insensitive part of a reference. A free function (not a closure):
/// rustc cannot generalize a closure with a free input lifetime to `for<'a>`.
fn model_base(reference: &str) -> &str {
    reference
        .split_once('#')
        .map_or(reference, |(base, _)| base)
}
