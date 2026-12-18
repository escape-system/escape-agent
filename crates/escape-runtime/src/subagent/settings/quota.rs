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

/// Single-source-of-truth quota evaluation shared by `collect_quota_denials`,
/// `QuotaSnapshot`, and `key_health(include_models: true)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ModelQuotaState {
    pub(crate) spend_usd: Option<f64>,
    pub(crate) requests: u64,
    pub(crate) cost_cap: Option<f64>,
    pub(crate) remaining_percent: Option<f64>,
    pub(crate) remaining_requests: Option<u64>,
    pub(crate) over_cost: bool,
    pub(crate) over_requests: bool,
    pub(crate) limited: bool,
    pub(crate) max_requests: Option<u64>,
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

    /// Evaluate live usage for `reference` using the exact reserve and
    /// request-count arithmetic enforced at spawn time.
    pub(crate) fn evaluate(
        &self,
        reference: &str,
        usage: &[escape_store::ModelUsageRow],
    ) -> Option<ModelQuotaState> {
        let budget = self.budget_for(reference)?;
        let target = normalize_model_ref(reference);
        let mut spend_sum = 0.0_f64;
        let mut requests_sum = 0_u64;
        let mut matched = false;
        for row in usage {
            if target == normalize_model_ref(&format!("{}/{}", row.provider_id, row.model_id)) {
                matched = true;
                spend_sum += row.cost;
                requests_sum =
                    requests_sum.saturating_add(u64::try_from(row.requests.max(0)).unwrap_or(0));
            }
        }
        let spend_usd = matched.then_some(spend_sum);
        let cost = spend_sum;
        let requests = requests_sum;
        let fraction = self.usable_fraction();
        let paid_percent = 100_u128.saturating_sub(u128::from(self.reserve_percent.min(100)));

        let cost_cap = budget.max_cost_usd.map(|max| max * fraction);
        let over_cost = cost_cap.is_some_and(|cap| cost >= cap);
        let over_requests = budget
            .max_requests
            .is_some_and(|max| u128::from(requests) * 100 >= u128::from(max) * paid_percent);
        let remaining_requests = budget.max_requests.map(|max| {
            let usable_cap =
                u64::try_from((u128::from(max) * paid_percent).div_ceil(100)).unwrap_or(u64::MAX);
            usable_cap.saturating_sub(requests)
        });
        let cost_percent = cost_cap.map(|cap| {
            if cap <= 0.0 {
                0.0
            } else {
                (((cap - cost) / cap) * 100.0).clamp(0.0, 100.0)
            }
        });
        let request_percent = budget.max_requests.map(|max| {
            let usable_cap =
                u64::try_from((u128::from(max) * paid_percent).div_ceil(100)).unwrap_or(u64::MAX);
            if usable_cap == 0 {
                0.0
            } else {
                #[allow(clippy::cast_precision_loss)]
                let pct =
                    ((usable_cap.saturating_sub(requests) as f64) / (usable_cap as f64)) * 100.0;
                pct.clamp(0.0, 100.0)
            }
        });
        let remaining_percent = match (cost_percent, request_percent) {
            (Some(c), Some(r)) => Some(c.min(r)),
            (c, r) => c.or(r),
        };

        Some(ModelQuotaState {
            spend_usd,
            requests,
            cost_cap,
            remaining_percent,
            remaining_requests,
            over_cost,
            over_requests,
            limited: over_cost || over_requests,
            max_requests: budget.max_requests,
        })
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
    // Reject finite whole floats at/above 2^64 rather than saturating to `u64::MAX`.
    if !number.is_finite()
        || number < 0.0
        || number.fract() != 0.0
        || number >= 18_446_744_073_709_551_616.0
    {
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
