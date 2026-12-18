// ---------------------------------------------------------------------------
// Wire bodies
// ---------------------------------------------------------------------------

use std::collections::BTreeMap;

use escape_llm::{Cost, Limit};
use serde::{Deserialize, Serialize};

/// `GET /api/models/registry` body.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RegistryBody {
    pub(super) models: Vec<RegistryModel>,
    pub(super) chain: Vec<String>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) chains: BTreeMap<String, Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) fallback: Option<FallbackPolicy>,
    /// Classes an explicit `models.fallback.on` switched off, so the Models tab
    /// can warn that a failure class will not advance the chain. Only the
    /// opt-in classes (`empty_response`, `transport`) can appear: quota and
    /// rate limit always advance. Omitted when the configured set is complete.
    #[serde(rename = "fallbackDisabled", skip_serializing_if = "Vec::is_empty")]
    pub(super) fallback_disabled: Vec<&'static str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) agent_notes: BTreeMap<String, BTreeMap<String, String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) quota: Option<QuotaConfig>,
    pub(super) usage: RegistryUsage,
    /// Models the runtime currently considers unavailable (a recent failure in a
    /// model-level class). Omitted when every model is healthy, never null.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) model_health: Vec<RegistryHealth>,
    /// Per-credential cooldowns the runtime holds. A key here is out of rotation
    /// for the *same* model until `untilMs`; it never hides a model. Omitted when
    /// every key is healthy, never null.
    #[serde(rename = "keyHealth", skip_serializing_if = "Vec::is_empty")]
    pub(super) key_health: Vec<RegistryKeyHealth>,
}

/// One entry of the top-level `keyHealth` list.
///
/// This is the credential axis, not the model axis: [`RegistryHealth`] retires a
/// model for everyone, while this only takes one key out of rotation for one
/// provider. `credentialID` is omitted for a provider's environment key, which
/// has no stored credential row.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RegistryKeyHealth {
    #[serde(rename = "providerID")]
    pub(super) provider_id: String,
    #[serde(rename = "credentialID", skip_serializing_if = "Option::is_none")]
    pub(super) credential_id: Option<String>,
    pub(super) until_ms: i64,
    pub(super) kind: String,
    pub(super) failures: u32,
}

/// One entry of the top-level `modelHealth` list.
///
/// Mirrors `escape_llm::Unavailable` on the wire: `untilMs` is epoch milliseconds,
/// `kind` is the `FailureKind` wire string, and `message` is omitted when the
/// runtime did not record one.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RegistryHealth {
    #[serde(rename = "providerID")]
    pub(super) provider_id: String,
    pub(super) id: String,
    pub(super) reference: String,
    pub(super) until_ms: i64,
    pub(super) kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) message: Option<String>,
}

/// Per-model health badge: the same information as [`RegistryHealth`] without
/// the identifying fields the row already carries.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RegistryUnavailable {
    pub(super) until_ms: i64,
    pub(super) kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) message: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RegistryModel {
    #[serde(rename = "providerID")]
    pub(super) provider_id: String,
    pub(super) id: String,
    pub(super) name: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) variants: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub(super) cost: Vec<Cost>,
    pub(super) limit: Limit,
    pub(super) visible: bool,
    pub(super) favorite: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) note: Option<String>,
    /// Usage rollup for the configured window. Sparse: emitted only when the
    /// model has at least one assistant message in the window, and omitted
    /// entirely under `?usage=0`. A model with no rows has no `usage` field,
    /// never a zero-filled one (docs/15-performance.md registry budget).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) usage: Option<ModelUsage>,
    /// Per-model quota, present only when a rule exists for this reference.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) quota: Option<ModelQuota>,
    /// Present while the runtime holds this model unavailable.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) unavailable: Option<RegistryUnavailable>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModelUsage {
    pub(super) requests: i64,
    pub(super) tokens_input: i64,
    pub(super) tokens_output: i64,
    pub(super) tokens_reasoning: i64,
    pub(super) cost_usd: f64,
    pub(super) window_hours: i64,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ModelQuota {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_cost_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_requests: Option<i64>,
    pub(super) used_cost_usd: f64,
    pub(super) used_requests: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) remaining_percent: Option<f64>,
    pub(super) limited: bool,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FallbackPolicy {
    pub(super) on: Vec<String>,
    pub(super) max_hops: u32,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct QuotaConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) reserve_percent: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) window_hours: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) default: Option<QuotaRule>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub(super) models: BTreeMap<String, QuotaRule>,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct QuotaRule {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) max_cost_usd: Option<f64>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "max_requests_patch"
    )]
    pub(super) max_requests: Option<i64>,
}

#[derive(Debug, Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct RegistryUsage {
    pub(super) window_hours: i64,
    pub(super) total_cost_usd: f64,
    pub(super) total_requests: i64,
}

// ---------------------------------------------------------------------------
// Write body
// ---------------------------------------------------------------------------

pub(super) type NullableNotesMap = BTreeMap<String, Option<String>>;
pub(super) type AgentNotesPatch = BTreeMap<String, Option<NullableNotesMap>>;

/// The `models` config subset `PUT /api/config/models` accepts.
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ModelsPatch {
    #[serde(default)]
    pub(super) chain: Option<Vec<String>>,
    #[serde(default)]
    pub(super) chains: Option<BTreeMap<String, Option<Vec<String>>>>,
    #[serde(default)]
    pub(super) fallback: Option<FallbackPatch>,
    #[serde(default)]
    pub(super) notes: Option<NullableNotesMap>,
    #[serde(default)]
    pub(super) agent_notes: Option<AgentNotesPatch>,
    #[serde(default)]
    pub(super) hidden: Option<Vec<String>>,
    #[serde(default)]
    pub(super) favorites: Option<Vec<String>>,
    #[serde(default)]
    pub(super) pricing: Option<BTreeMap<String, Option<PricingEntry>>>,
    #[serde(default)]
    pub(super) quota: Option<QuotaPatch>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct FallbackPatch {
    #[serde(default)]
    pub(super) on: Option<Vec<String>>,
    #[serde(default)]
    pub(super) max_hops: Option<u32>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PricingEntry {
    pub(super) input: f64,
    pub(super) output: f64,
    #[serde(default)]
    pub(super) cache_read: Option<f64>,
    #[serde(default)]
    pub(super) cache_write: Option<f64>,
}

#[derive(Debug, Clone, Copy, Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
#[allow(clippy::option_option)]
pub(super) struct QuotaRulePatch {
    #[serde(default, deserialize_with = "double_option_f64")]
    pub(super) max_cost_usd: Option<Option<f64>>,
    #[serde(default, deserialize_with = "double_option_max_requests")]
    pub(super) max_requests: Option<Option<i64>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct QuotaPatch {
    #[serde(default, deserialize_with = "reserve_percent_patch")]
    pub(super) reserve_percent: Option<i64>,
    #[serde(default, deserialize_with = "window_hours_patch")]
    pub(super) window_hours: Option<i64>,
    #[serde(default)]
    pub(super) default: Option<QuotaRulePatch>,
    #[serde(default)]
    pub(super) models: Option<BTreeMap<String, Option<QuotaRulePatch>>>,
}

/// Decode an optional integer config field, accepting an integral float.
///
/// JSON has no int/float distinction and this route used to persist
/// `reserve_percent` as `10.0`; `10` and `10.0` are the same quota value to
/// `escape-runtime`'s `parse_quota`, so the writer normalizes to the integer it
/// documents. A fractional number is rounded rather than refused (the route
/// accepted it before, and a rounded integer is always loadable), and the value
/// is clamped to the documented range with the same bounds `parse_quota`
/// applies, so a successful `PUT` always leaves a document the loader accepts.
fn integer_field<'de, D>(deserializer: D, min: i64, max: i64) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        Integer(i64),
        Float(f64),
    }

    let Some(number) = Option::<Number>::deserialize(deserializer)? else {
        return Ok(None);
    };
    // `f64 -> i64` casts saturate (NaN maps to 0), so one conversion covers
    // non-finite and out-of-range input; clamping afterwards in integer space
    // applies the documented range without a lossy `i64 -> f64` conversion.
    #[allow(clippy::cast_possible_truncation)]
    Ok(Some(match number {
        Number::Integer(value) => value.clamp(min, max),
        Number::Float(value) => (value.round() as i64).clamp(min, max),
    }))
}

/// `quota.reservePercent` — documented `0..=100`.
fn reserve_percent_patch<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    integer_field(deserializer, 0, 100)
}

/// `quota.windowHours` — documented `1..=720`.
fn window_hours_patch<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    integer_field(deserializer, 1, 720)
}

/// `quota.*.maxRequests` — a non-negative request count, unbounded above.
fn max_requests_patch<'de, D>(deserializer: D) -> Result<Option<i64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Number {
        Integer(i64),
        Float(f64),
    }

    let Some(number) = Option::<Number>::deserialize(deserializer)? else {
        return Ok(None);
    };
    match number {
        Number::Integer(value) if value >= 0 => Ok(Some(value)),
        Number::Float(value) if value.is_finite() && value >= 0.0 && value.fract() == 0.0 =>
        {
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            Ok(Some(value as i64))
        }
        Number::Integer(value) => Err(serde::de::Error::custom(format!(
            "maxRequests must be a non-negative integer, got {value}"
        ))),
        Number::Float(value) => Err(serde::de::Error::custom(format!(
            "maxRequests must be a non-negative integer, got {value}"
        ))),
    }
}

#[allow(clippy::option_option)]
fn double_option_f64<'de, D>(deserializer: D) -> Result<Option<Option<f64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<f64>::deserialize(deserializer).map(Some)
}

#[allow(clippy::option_option)]
fn double_option_max_requests<'de, D>(deserializer: D) -> Result<Option<Option<i64>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    max_requests_patch(deserializer).map(Some)
}
