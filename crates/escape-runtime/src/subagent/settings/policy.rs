use std::collections::BTreeMap;

use escape_config::ConfigService;
use escape_llm::FailureKind;
use escape_subagents::ModelDefaults;
use serde_json::Value;

use super::quota::QuotaPolicy;
use super::quota::{as_count, parse_quota};

/// `models` control-plane policy ([`docs/14-config-permissions.md`]).
///
/// Parsed per call — never cached — because `PUT /api/config/models` writes the
/// shared config cell in place and every spawn must read the current document. A
/// malformed value is recorded in [`ModelsPolicy::error`] instead of panicking;
/// the spawn chooser turns it into a typed tool error before any session row is
/// written.
#[derive(Debug, Clone, Default)]
pub struct ModelsPolicy {
    /// `models.chains.<agent>`.
    pub(crate) chains: BTreeMap<String, Vec<String>>,
    /// `models.chain`.
    pub(crate) chain: Vec<String>,
    /// `models.favorites`.
    pub(crate) favorites: Vec<String>,
    /// `models.restrict_coordinators`: opt-in operator policy restricting
    /// coordinators (and `key_health` default view) to curated `chain`/`favorites`
    /// allowlists. Defaults to `false` so `models.chain`/`favorites` act purely as
    /// preference ordering, never a visibility filter.
    pub(crate) restrict_coordinators: bool,
    /// `models.quota`; `None` reproduces the pre-quota behavior exactly.
    pub(crate) quota: Option<QuotaPolicy>,
    /// `models.fallback`.
    pub(crate) fallback: FallbackPolicy,
    /// First malformed `models` value, surfaced by the spawn chooser.
    pub(crate) error: Option<ModelsConfigError>,
}

impl ModelsPolicy {
    /// Ordered chain for `agent`: `models.chains.<agent>` wins over
    /// `models.chain`.
    #[must_use]
    pub fn chain_for(&self, agent: &str) -> &[String] {
        self.chains
            .get(agent)
            .map_or(self.chain.as_slice(), Vec::as_slice)
    }

    /// Explicit per-role chain (`models.chains.<agent>`), empty if unset.
    #[must_use]
    pub fn explicit_chain_for(&self, agent: &str) -> &[String] {
        self.chains.get(agent).map_or(&[], Vec::as_slice)
    }

    /// Global fallback chain (`models.chain`), empty if unset.
    #[must_use]
    pub fn global_chain(&self) -> &[String] {
        self.chain.as_slice()
    }

    /// Curated models allowed when a coordinator spawns `agent` under opt-in
    /// `models.restrict_coordinators: true`, or `None` when unrestricted (the
    /// default) or when neither `chain_for(agent)` nor `favorites` is configured.
    #[must_use]
    pub(crate) fn coordinator_allowlist_for(
        &self,
        agent: &str,
        defaults: &ModelDefaults,
    ) -> Option<Vec<String>> {
        if !self.restrict_coordinators {
            return None;
        }
        self.curated_models_for(agent, defaults)
    }

    /// Curated model preference list for `agent` (favorites + chain + configured
    /// defaults), regardless of `restrict_coordinators`. Used by `key_health`
    /// when `curated_only: true` is requested.
    #[must_use]
    pub(crate) fn curated_models_for(
        &self,
        agent: &str,
        defaults: &ModelDefaults,
    ) -> Option<Vec<String>> {
        let chain = self.chain_for(agent);
        if chain.is_empty() && self.favorites.is_empty() {
            return None;
        }
        let mut allowed = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut push = |reference: &str| {
            let trimmed = reference.trim();
            if trimmed.is_empty() {
                return;
            }
            if seen.insert(normalize_model_ref(trimmed)) {
                allowed.push(trimmed.to_owned());
            }
        };
        for reference in self.favorites.iter().chain(chain.iter()) {
            push(reference);
        }
        if let Some(reference) = defaults.agent_models.get(agent) {
            push(reference);
        }
        if let Some(reference) = defaults.policy_models.get(agent) {
            push(reference);
        }
        if let Some(reference) = defaults.default_model.as_deref() {
            push(reference);
        }
        Some(allowed)
    }

    /// `models.fallback` as parsed, for callers that need the hop budget or the
    /// raw configured list.
    #[must_use]
    pub fn fallback(&self) -> &FallbackPolicy {
        &self.fallback
    }
}

/// Normalize a model reference (stripping `#variant`, lowercasing, folding `.` to `-`)
/// for case/punctuation-insensitive matching across config and catalog entries.
#[must_use]
pub(crate) fn normalize_model_ref(reference: &str) -> String {
    model_key(reference)
        .trim()
        .to_ascii_lowercase()
        .replace('.', "-")
}

/// `models.fallback`: which failure classes advance the chain and how far.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FallbackPolicy {
    /// Failure kinds that advance the chain (`models.fallback.on`).
    pub(crate) on: Vec<FailureKind>,
    /// Maximum model switches per turn (`models.fallback.max_hops`).
    pub(crate) max_hops: u32,
    /// True when `models.fallback` was present (an explicit empty `on` is a
    /// deliberate "never fall back").
    pub(crate) configured: bool,
}

impl FallbackPolicy {
    /// Automatic mid-turn model fallback is disabled: callers rotate keys on
    /// the same model via [`escape_llm::KeyPool`], and model selection belongs to
    /// the caller/main agent rather than a silent fallback hop.
    #[must_use]
    pub fn allows(&self, _kind: FailureKind) -> bool {
        false
    }

    /// The classes an explicit `models.fallback.on` switched off, for wire
    /// reporting only.
    ///
    /// [`FallbackPolicy::allows`] is always `false`, so the list is advisory:
    /// no class advances the chain whatever the document says. The recovery
    /// classes (`quota`, `rate_limit`) are excluded for compatibility with the
    /// Models control plane. Empty when `models.fallback` is absent — the
    /// Models tab renders a warning from this list instead of adding a route.
    #[must_use]
    pub fn disabled_by_config(&self) -> Vec<&'static str> {
        if !self.configured {
            return Vec::new();
        }
        retryable_kinds()
            .into_iter()
            .filter(|kind| !recovery_kinds().contains(kind))
            .filter(|kind| !self.on.contains(kind))
            .map(FailureKind::as_str)
            .collect()
    }

    /// The effective `on` set: the configured `on` plus the recovery classes,
    /// kept for wire compatibility. It no longer advances anything —
    /// [`FallbackPolicy::allows`] is always `false`. [`FallbackPolicy::on`]
    /// stays the raw configured list so a round trip through
    /// `PUT /api/config/models` never rewrites the document behind the user's
    /// back.
    #[must_use]
    pub fn effective_on(&self) -> Vec<FailureKind> {
        let mut kinds = self.on.clone();
        for kind in recovery_kinds() {
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        kinds
    }
}

/// Classes that advance the chain in raw config compatibility checks.
pub(crate) fn recovery_kinds() -> [FailureKind; 2] {
    [FailureKind::Quota, FailureKind::RateLimit]
}

/// The four retryable failure classes, in event-payload order.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn retryable_kinds() -> Vec<FailureKind> {
    vec![
        FailureKind::EmptyResponse,
        FailureKind::Transport,
        FailureKind::RateLimit,
        FailureKind::Quota,
    ]
}

/// Every failure class `models.fallback.on` may name: the retryable set plus the
/// unconditionally-advancing [`FailureKind::ModelUnavailable`].
fn accepted_fallback_kinds() -> Vec<FailureKind> {
    let mut kinds = retryable_kinds();
    kinds.push(FailureKind::ModelUnavailable);
    kinds
}

/// Variant-insensitive budget key: quota is tracked per `provider/id`.
pub(crate) fn model_key(reference: &str) -> String {
    reference
        .split_once('#')
        .map_or(reference, |(base, _)| base)
        .to_owned()
}

/// A malformed `models` value. Never panics: the parse functions return this
/// and the spawn chooser fails the tool call with it.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum ModelsConfigError {
    #[error("models.{key} must be an array of model references")]
    ChainShape { key: String },
    #[error("models.chains must be an object of agent -> array of model references")]
    ChainsShape,
    #[error("models.{key}[{index}] must be a non-empty model reference string")]
    ChainEntry { key: String, index: usize },
    #[error(
        "models.fallback.on must be an array of failure kinds; {value:?} is not one of {allowed}"
    )]
    FallbackOn { value: String, allowed: String },
    #[error("models.fallback.max_hops must be an integer in 0..=5, got {value}")]
    FallbackMaxHops { value: String },
    #[error("models.quota.reserve_percent must be an integer in 0..=100, got {value}")]
    ReservePercent { value: String },
    #[error("models.quota.window_hours must be an integer in 1..=720, got {value}")]
    WindowHours { value: String },
    #[error("models.quota.{scope}.max_cost_usd must be a non-negative number, got {value}")]
    MaxCost { scope: String, value: String },
    #[error("models.quota.{scope}.max_requests must be a non-negative integer, got {value}")]
    MaxRequests { scope: String, value: String },
    #[error("models.{scope} must be an object with max_cost_usd/max_requests")]
    BudgetShape { scope: String },
}

/// Parse the `models` control-plane section into [`ModelsPolicy`].
///
/// Every malformed value becomes the first [`ModelsConfigError`] and parsing
/// stops there: a half-read quota is worse than a loud refusal, and the spawn
/// chooser must not decide on a partially applied policy.
pub(super) fn parse_models_policy(section: &Value) -> ModelsPolicy {
    let mut policy = ModelsPolicy::default();
    match parse_models_policy_inner(section, &mut policy) {
        Ok(()) => policy,
        Err(error) => {
            policy.error = Some(error);
            policy
        }
    }
}

/// Parse the `models` control-plane section for crate-level consumers (the turn
/// fallback). Same parser the spawn chooser uses, so one document cannot mean
/// two different policies.
#[must_use]
pub fn models_policy(config: &ConfigService) -> ModelsPolicy {
    parse_models_policy(&config.models_section())
}

fn parse_models_policy_inner(
    section: &Value,
    policy: &mut ModelsPolicy,
) -> Result<(), ModelsConfigError> {
    let object = section.as_object().cloned().unwrap_or_default();

    if let Some(value) = object.get("chain").filter(|value| !value.is_null()) {
        policy.chain = parse_chain(value, "chain")?;
    }
    if let Some(value) = object.get("chains").filter(|value| !value.is_null()) {
        let chains = value.as_object().ok_or(ModelsConfigError::ChainsShape)?;
        for (agent, entries) in chains {
            if entries.is_null() {
                continue;
            }
            let canonical = escape_config::normalize_agent_id(agent).to_owned();
            let key = format!("chains.{agent}");
            policy.chains.insert(canonical, parse_chain(entries, &key)?);
        }
    }
    policy.favorites = parse_favorites(object.get("favorites"));
    policy.restrict_coordinators = object
        .get("restrict_coordinators")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    policy.fallback = parse_fallback(object.get("fallback"))?;
    if let Some(value) = object.get("quota").filter(|value| !value.is_null()) {
        policy.quota = Some(parse_quota(value)?);
    }
    Ok(())
}

fn parse_favorites(value: Option<&Value>) -> Vec<String> {
    let mut ordered = Vec::new();
    let mut seen = std::collections::HashSet::new();
    match value {
        Some(Value::Array(items)) => {
            for item in items {
                if let Some(reference) = item.as_str().map(str::trim).filter(|s| !s.is_empty())
                    && seen.insert(normalize_model_ref(reference))
                {
                    ordered.push(reference.to_owned());
                }
            }
        }
        Some(Value::Object(map)) => {
            for (reference, flag) in map {
                if flag.as_bool() == Some(true) {
                    let trimmed = reference.trim();
                    if !trimmed.is_empty() && seen.insert(normalize_model_ref(trimmed)) {
                        ordered.push(trimmed.to_owned());
                    }
                }
            }
        }
        _ => {}
    }
    ordered
}

/// `models.chain` / `models.chains.<agent>`: an array of model references.
fn parse_chain(value: &Value, key: &str) -> Result<Vec<String>, ModelsConfigError> {
    if value.is_null() {
        return Ok(Vec::new());
    }
    let entries = value
        .as_array()
        .ok_or_else(|| ModelsConfigError::ChainShape {
            key: key.to_owned(),
        })?;
    let mut out = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let reference = entry
            .as_str()
            .map(str::trim)
            .filter(|reference| !reference.is_empty())
            .ok_or_else(|| ModelsConfigError::ChainEntry {
                key: key.to_owned(),
                index,
            })?;
        out.push(reference.to_owned());
    }
    Ok(out)
}

/// `models.fallback` — failure classes that advance the chain and hop cap.
fn parse_fallback(value: Option<&Value>) -> Result<FallbackPolicy, ModelsConfigError> {
    let mut policy = FallbackPolicy::default();
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(policy);
    };
    policy.configured = true;
    let object = value.as_object().cloned().unwrap_or_default();
    if let Some(on) = object.get("on").filter(|value| !value.is_null()) {
        let entries = on.as_array().ok_or_else(|| ModelsConfigError::FallbackOn {
            value: on.to_string(),
            allowed: kind_list(),
        })?;
        let mut kinds = Vec::with_capacity(entries.len());
        for entry in entries {
            let text = entry.as_str().map(str::trim).unwrap_or_default();
            let kind = accepted_fallback_kinds()
                .into_iter()
                .find(|kind| kind.as_str() == text)
                .ok_or_else(|| ModelsConfigError::FallbackOn {
                    value: text.to_owned(),
                    allowed: kind_list(),
                })?;
            if !kinds.contains(&kind) {
                kinds.push(kind);
            }
        }
        policy.on = kinds;
    }
    if let Some(hops) = object.get("max_hops").filter(|value| !value.is_null()) {
        let raw = as_count(hops).ok_or_else(|| ModelsConfigError::FallbackMaxHops {
            value: hops.to_string(),
        })?;
        if raw > 5 {
            return Err(ModelsConfigError::FallbackMaxHops {
                value: hops.to_string(),
            });
        }
        policy.max_hops = u32::try_from(raw).unwrap_or(u32::MAX);
    }
    Ok(policy)
}

/// Read a JSON number as a non-negative integer.
///
/// JSON carries no int/float distinction, and `PUT /api/config/models` used to
/// persist `reserve_percent` as `10.0`; a float without a fractional part is the
/// same quota value and must parse. A real fraction (`10.5`), a negative number
/// or a non-number still becomes a typed error, exactly like the previous
/// `as_u64` reader.
fn kind_list() -> String {
    accepted_fallback_kinds()
        .iter()
        .map(|kind| kind.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}
