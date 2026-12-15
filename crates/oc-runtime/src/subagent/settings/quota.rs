use std::collections::BTreeMap;

use serde_json::Value;

use super::policy::{ModelsConfigError, model_key, normalize_model_ref};

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct QuotaPolicy {
    /// Share of a model's window kept in reserve (`models.quota.reserve_percent`).
    pub(crate) reserve_percent: u8,
    /// Rolling window the usage rollup is compared against.
    pub(crate) window_hours: u32,
    /// Applied to every model without an explicit entry.
    pub(crate) default: ModelBudget,
    /// Per-model budgets, keyed by variant-insensitive `provider/id`.
    pub(crate) models: BTreeMap<String, ModelBudget>,
}

impl QuotaPolicy {
    /// Effective budget for `reference`: the per-model entry wins over
    /// `models.quota.default`.
    pub(crate) fn budget_for(&self, reference: &str) -> Option<&ModelBudget> {
        if let Some(budget) = self
            .models
            .get(&normalize_model_ref(reference))
            .or_else(|| self.models.get(&model_key(reference)))
        {
            return Some(budget);
        }
        self.default.is_limited().then_some(&self.default)
    }

    /// Fraction of the budget that may be spent before the model is treated as
    /// exhausted: `(100 - reserve_percent) / 100`.
    pub(crate) fn usable_fraction(&self) -> f64 {
        f64::from(100_u8.saturating_sub(self.reserve_percent.min(100))) / 100.0
    }
}

/// One `{max_cost_usd?, max_requests?}` budget.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ModelBudget {
    pub(crate) max_cost_usd: Option<f64>,
    pub(crate) max_requests: Option<u64>,
}

impl ModelBudget {
    pub(crate) fn is_limited(&self) -> bool {
        self.max_cost_usd.is_some() || self.max_requests.is_some()
    }
}

// `fract() == 0.0` and the sign check make the cast exact for every value these
// fields can hold; an out-of-range float saturates instead of wrapping.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn as_count(value: &Value) -> Option<u64> {
    if let Some(number) = value.as_u64() {
        return Some(number);
    }
    let number = value.as_f64()?;
    if !number.is_finite() || number < 0.0 || number.fract() != 0.0 {
        return None;
    }
    Some(number as u64)
}

/// `models.quota` — reserve share, rolling window and per-model budgets.
pub(super) fn parse_quota(value: &Value) -> Result<QuotaPolicy, ModelsConfigError> {
    let object = value
        .as_object()
        .cloned()
        .ok_or_else(|| ModelsConfigError::BudgetShape {
            scope: "quota".to_owned(),
        })?;
    let reserve_percent = match object
        .get("reserve_percent")
        .filter(|value| !value.is_null())
    {
        Some(raw) => {
            let number = as_count(raw).ok_or_else(|| ModelsConfigError::ReservePercent {
                value: raw.to_string(),
            })?;
            // Clamp instead of rejecting: 100 is "spend nothing", 0 is "no reserve".
            u8::try_from(number.min(100)).unwrap_or(100)
        }
        None => 0,
    };
    let window_hours = match object.get("window_hours").filter(|value| !value.is_null()) {
        Some(raw) => {
            let number = as_count(raw).ok_or_else(|| ModelsConfigError::WindowHours {
                value: raw.to_string(),
            })?;
            // Clamp the documented 1..=720 range rather than refusing a config
            // that only overshoots it.
            u32::try_from(number.clamp(1, 720)).unwrap_or(720)
        }
        None => 5,
    };
    let default = match object.get("default").filter(|value| !value.is_null()) {
        Some(raw) => parse_budget(raw, "default")?,
        None => ModelBudget::default(),
    };
    let mut models = BTreeMap::new();
    if let Some(entries) = object.get("models").filter(|value| !value.is_null()) {
        let entries = entries
            .as_object()
            .ok_or_else(|| ModelsConfigError::BudgetShape {
                scope: "models".to_owned(),
            })?;
        for (reference, raw) in entries {
            let key = normalize_model_ref(reference);
            let scope = format!("models.{reference}");
            models.insert(key, parse_budget(raw, &scope)?);
        }
    }
    Ok(QuotaPolicy {
        reserve_percent,
        window_hours,
        default,
        models,
    })
}

fn parse_budget(value: &Value, scope: &str) -> Result<ModelBudget, ModelsConfigError> {
    let object = value
        .as_object()
        .ok_or_else(|| ModelsConfigError::BudgetShape {
            scope: scope.to_owned(),
        })?;
    let max_cost_usd = match object.get("max_cost_usd").filter(|value| !value.is_null()) {
        Some(raw) => {
            let number = raw.as_f64().ok_or_else(|| ModelsConfigError::MaxCost {
                scope: scope.to_owned(),
                value: raw.to_string(),
            })?;
            if !number.is_finite() || number < 0.0 {
                return Err(ModelsConfigError::MaxCost {
                    scope: scope.to_owned(),
                    value: raw.to_string(),
                });
            }
            Some(number)
        }
        None => None,
    };
    let max_requests = match object.get("max_requests").filter(|value| !value.is_null()) {
        Some(raw) => Some(as_count(raw).ok_or_else(|| ModelsConfigError::MaxRequests {
            scope: scope.to_owned(),
            value: raw.to_string(),
        })?),
        None => None,
    };
    Ok(ModelBudget {
        max_cost_usd,
        max_requests,
    })
}
