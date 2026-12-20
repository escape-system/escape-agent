// ---------------------------------------------------------------------------
// Parsed config
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, BTreeSet, HashMap};

use escape_llm::{Cost, CostCache};
use serde_json::Value;

use super::wire::{FallbackPolicy, PricingEntry, QuotaConfig, QuotaRule};
use super::{DEFAULT_MAX_HOPS, DEFAULT_QUOTA_WINDOW_HOURS, DEFAULT_RESERVE_PERCENT, MAX_CHAIN};

impl QuotaRule {
    fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        let rule = Self {
            max_cost_usd: number_f64(
                object
                    .get("max_cost_usd")
                    .or_else(|| object.get("maxCostUsd")),
            ),
            max_requests: number_i64(
                object
                    .get("max_requests")
                    .or_else(|| object.get("maxRequests")),
            ),
        };
        (rule.max_cost_usd.is_some() || rule.max_requests.is_some()).then_some(rule)
    }
}

impl PricingEntry {
    fn parse(value: &Value) -> Option<Self> {
        let object = value.as_object()?;
        Some(Self {
            input: number_f64(object.get("input")).unwrap_or(0.0),
            output: number_f64(object.get("output")).unwrap_or(0.0),
            cache_read: number_f64(object.get("cacheRead").or_else(|| object.get("cache_read"))),
            cache_write: number_f64(
                object
                    .get("cacheWrite")
                    .or_else(|| object.get("cache_write")),
            ),
        })
    }

    /// The catalog price replaced by this override (USD per 1M tokens).
    pub(super) fn cost(self) -> Vec<Cost> {
        vec![Cost {
            tier: None,
            input: self.input,
            output: self.output,
            cache: CostCache {
                read: self.cache_read.unwrap_or(0.0),
                write: self.cache_write.unwrap_or(0.0),
            },
        }]
    }
}

#[derive(Debug, Default)]
pub(super) struct ParsedQuota {
    configured: bool,
    reserve_percent: Option<i64>,
    pub(super) window_hours: Option<i64>,
    default: Option<QuotaRule>,
    models: BTreeMap<String, QuotaRule>,
}

pub(super) fn normalize_model_ref(reference: &str) -> String {
    reference
        .split_once('#')
        .map_or(reference, |(base, _)| base)
        .trim()
        .to_ascii_lowercase()
        .replace('.', "-")
}

impl ParsedQuota {
    fn parse(value: Option<&Value>) -> Self {
        let Some(object) = value.and_then(Value::as_object) else {
            return Self::default();
        };
        let models = object
            .get("models")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(reference, rule)| {
                        Some((reference.clone(), QuotaRule::parse(rule)?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        Self {
            configured: true,
            reserve_percent: number_i64(
                object
                    .get("reserve_percent")
                    .or_else(|| object.get("reservePercent")),
            )
            // Same clamp as the runtime parser: the echo must not advertise a
            // reserve the loader would refuse or reduce to a different value.
            .map(|percent| percent.clamp(0, 100)),
            window_hours: number_i64(
                object
                    .get("window_hours")
                    .or_else(|| object.get("windowHours")),
            )
            .map(|hours| hours.clamp(1, 720)),
            default: object.get("default").and_then(QuotaRule::parse),
            models,
        }
    }

    pub(super) fn has_budget(&self) -> bool {
        self.default.is_some() || !self.models.is_empty()
    }

    pub(super) fn normalized_rules(&self) -> HashMap<String, QuotaRule> {
        let mut map = HashMap::with_capacity(self.models.len());
        for (key, rule) in &self.models {
            map.entry(normalize_model_ref(key)).or_insert(*rule);
        }
        map
    }

    pub(super) fn rule_with_index(
        &self,
        reference: &str,
        norm: &str,
        index: &HashMap<String, QuotaRule>,
    ) -> Option<QuotaRule> {
        self.models
            .get(reference)
            .copied()
            .or_else(|| index.get(norm).copied())
            .or(self.default)
    }

    #[allow(dead_code)]
    pub(super) fn rule(&self, reference: &str) -> Option<QuotaRule> {
        if let Some(rule) = self.models.get(reference) {
            return Some(*rule);
        }
        let target = normalize_model_ref(reference);
        self.models
            .iter()
            .find(|(key, _)| normalize_model_ref(key) == target)
            .map(|(_, rule)| *rule)
            .or(self.default)
    }

    pub(super) fn effective_reserve_percent(&self) -> i64 {
        self.reserve_percent.unwrap_or(DEFAULT_RESERVE_PERCENT)
    }

    pub(super) fn effective_window_hours(&self) -> i64 {
        self.window_hours.unwrap_or(DEFAULT_QUOTA_WINDOW_HOURS)
    }

    pub(super) fn to_wire(&self) -> Option<QuotaConfig> {
        self.configured.then(|| QuotaConfig {
            reserve_percent: self.reserve_percent,
            window_hours: self.window_hours,
            default: self.default,
            models: self.models.clone(),
        })
    }
}

#[derive(Debug, Default)]
pub(super) struct ParsedModels {
    pub(super) chain: Vec<String>,
    pub(super) chains: BTreeMap<String, Vec<String>>,
    pub(super) fallback: Option<FallbackPolicy>,
    pub(super) notes: BTreeMap<String, String>,
    pub(super) agent_notes: BTreeMap<String, BTreeMap<String, String>>,
    pub(super) hidden: BTreeSet<String>,
    pub(super) favorites: BTreeSet<String>,
    pub(super) pricing: BTreeMap<String, PricingEntry>,
    pub(super) quota: ParsedQuota,
}

impl ParsedModels {
    pub(super) fn parse(value: &Value) -> Self {
        let Some(object) = value.as_object() else {
            return Self::default();
        };
        let chains = object
            .get("chains")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .map(|(agent, chain)| {
                        let mut chain = string_list(Some(chain));
                        chain.truncate(MAX_CHAIN);
                        (agent.clone(), chain)
                    })
                    .collect()
            })
            .unwrap_or_default();
        let fallback = object
            .get("fallback")
            .and_then(Value::as_object)
            .map(|map| FallbackPolicy {
                on: string_list(map.get("on")),
                max_hops: number_u32(map.get("max_hops").or_else(|| map.get("maxHops")))
                    .unwrap_or(DEFAULT_MAX_HOPS),
            });
        let agent_notes = object
            .get("agent_notes")
            .or_else(|| object.get("agentNotes"))
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .map(|(agent, notes)| (agent.clone(), string_map(Some(notes))))
                    .filter(|(_, notes)| !notes.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        let pricing = object
            .get("pricing")
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(reference, entry)| {
                        Some((reference.clone(), PricingEntry::parse(entry)?))
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut chain = string_list(object.get("chain"));
        chain.truncate(MAX_CHAIN);
        Self {
            chain,
            chains,
            fallback,
            notes: string_map(object.get("notes")),
            agent_notes,
            hidden: string_list(object.get("hidden")).into_iter().collect(),
            favorites: string_list(object.get("favorites")).into_iter().collect(),
            pricing,
            quota: ParsedQuota::parse(object.get("quota")),
        }
    }
}

fn string_list(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

fn string_map(value: Option<&Value>) -> BTreeMap<String, String> {
    value
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(key, item)| Some((key.clone(), item.as_str()?.to_owned())))
                .collect()
        })
        .unwrap_or_default()
}

fn number_f64(value: Option<&Value>) -> Option<f64> {
    value
        .and_then(Value::as_f64)
        .filter(|number| number.is_finite())
}

fn number_i64(value: Option<&Value>) -> Option<i64> {
    let value = value?;
    if let Some(number) = value.as_i64() {
        return Some(number);
    }
    // JSON has no int/float distinction: `10.0` is the same quota value as
    // `10`, and a fractional number is rounded so the echo (and the quota math
    // built on it) never silently falls back to the default.
    let number = value.as_f64().filter(|number| number.is_finite())?;
    #[allow(clippy::cast_possible_truncation)]
    let rounded = number.round() as i64;
    Some(rounded)
}

fn number_u32(value: Option<&Value>) -> Option<u32> {
    let value = value?;
    if let Some(number) = value.as_u64() {
        return u32::try_from(number).ok();
    }
    let number = value.as_f64()?;
    if !number.is_finite() || number < 0.0 || number.fract() != 0.0 {
        return None;
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    u32::try_from(number as u64).ok()
}
