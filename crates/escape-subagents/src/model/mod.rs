//! Model resolution for a child session.
//!
//! Candidate order, highest first (per `docs/05-subagents.md`):
//! call model → `models.chains.<agent>` else `models.chain` →
//! `agents.<id>.model` → `subagents.agents.<id>.model` →
//! `subagents.default_model` → parent session model.
//!
//! The merged list is deduplicated by exact reference string (the first
//! occurrence wins, so a chain entry that repeats the call reference is dropped
//! and cannot shadow it) and then filtered by [`CandidateFilter::deny`], which
//! is variant-insensitive because quota is tracked per `provider/id`.
//!
//! Selection falls through: a candidate that is malformed or absent from the
//! catalog is recorded as a [`ModelSkip`] and the next candidate is tried. A
//! typo in `models.chain` therefore degrades to the next entry instead of
//! aborting the spawn, while a list with no usable entry still fails loudly
//! with the full ordered chain and every skip.

use std::collections::BTreeMap;

mod resolve;
#[cfg(test)]
mod tests;

pub use resolve::{resolve_model, resolve_model_with};

/// Where a candidate came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ModelSource {
    /// The `model` argument of the `subagent` tool call.
    Call,
    /// A `models.chains.<agent>` / `models.chain` entry
    /// ([`CandidateFilter::chain`]).
    Chain,
    /// `agents.<id>.model` or `subagents.agents.<id>.model`.
    Agent,
    /// `subagents.default_model`.
    Default,
    /// The parent session's model.
    Parent,
}

impl ModelSource {
    /// Stable wire string (`modelSource` in tool metadata).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Call => "call",
            Self::Chain => "chain",
            Self::Agent => "agent",
            Self::Default => "default",
            Self::Parent => "parent",
        }
    }
}

impl std::fmt::Display for ModelSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One entry of the candidate chain, kept for error reporting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelCandidate {
    pub reference: String,
    pub source: ModelSource,
}

impl ModelCandidate {
    #[must_use]
    pub fn new(reference: impl Into<String>, source: ModelSource) -> Self {
        Self {
            reference: reference.into(),
            source,
        }
    }
}

/// The resolved model and its provenance.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelChoice {
    pub reference: String,
    pub source: ModelSource,
    /// Candidates that were tried and rejected, in the order they were seen.
    /// Empty when the first candidate won.
    pub skipped: Vec<ModelSkip>,
}

/// Why a candidate was not usable.
///
/// The [`SkipReason::as_str`] values appear in tool errors and spawn metadata,
/// so they are stable wire strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SkipReason {
    /// The reference is not `provider/id[#variant]`.
    Malformed,
    /// The reference is well-formed but absent from the catalog.
    NotAvailable,
    /// The reference was removed by [`CandidateFilter::deny`] (quota, or a
    /// caller-supplied denial such as an unhealthy model).
    Denied,
}

impl SkipReason {
    /// Stable wire string (`rejectedModels[].reason`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Malformed => "malformed",
            Self::NotAvailable => "not_available",
            Self::Denied => "denied",
        }
    }
}

impl std::fmt::Display for SkipReason {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One candidate that was tried and rejected during resolution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelSkip {
    /// The reference exactly as it appeared in the candidate list.
    pub reference: String,
    /// Where the reference came from.
    pub source: ModelSource,
    /// Why it was rejected.
    pub reason: SkipReason,
}

impl ModelSkip {
    #[must_use]
    pub fn new(reference: impl Into<String>, source: ModelSource, reason: SkipReason) -> Self {
        Self {
            reference: reference.into(),
            source,
            reason,
        }
    }
}

impl std::fmt::Display for ModelSkip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({}, {})", self.reference, self.reason, self.source)
    }
}

/// Already-resolved config lookups. The runtime builds these from
/// `ConfigService`; the policy crate never reads config.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ModelDefaults {
    /// `agent.<id>.model`.
    pub agent_models: BTreeMap<String, String>,
    /// `subagents.agents.<id>.model`.
    pub policy_models: BTreeMap<String, String>,
    /// `subagents.default_model`.
    pub default_model: Option<String>,
}

impl ModelDefaults {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    #[must_use]
    pub fn with_agent_model(mut self, agent: impl Into<String>, model: impl Into<String>) -> Self {
        self.agent_models.insert(agent.into(), model.into());
        self
    }

    #[must_use]
    pub fn with_policy_model(mut self, agent: impl Into<String>, model: impl Into<String>) -> Self {
        self.policy_models.insert(agent.into(), model.into());
        self
    }

    #[must_use]
    pub fn with_default_model(mut self, model: impl Into<String>) -> Self {
        self.default_model = Some(model.into());
        self
    }
}

/// Optional per-call filter over the candidate list.
///
/// `chain` is the `models.chains.<agent>` / `models.chain` list, inserted after
/// the call model and before the agent rows in declared order. It is a
/// preference order, not a gate: a call model outside the chain still wins.
/// Entries are deduplicated by exact reference against the rest of the list.
///
/// `deny` entries are removed from the merged list variant-insensitively (a
/// quota is tracked per `provider/id`, so denying a model denies every variant
/// of it) and reported as [`SkipReason::Denied`].
///
/// Both lists are plain references so the policy crate keeps owning no config:
/// the runtime builds them from `models.chain` / `models.chains.<agent>` and
/// from the quota policy.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CandidateFilter<'a> {
    pub chain: &'a [String],
    pub deny: &'a [String],
}

impl<'a> CandidateFilter<'a> {
    #[must_use]
    pub const fn new(chain: &'a [String], deny: &'a [String]) -> Self {
        Self { chain, deny }
    }
}
