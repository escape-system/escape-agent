//! Step-budget policy configuration and its fail-closed defaults.

use serde_json::Value;

/// Tunable step-budget policy, read from `step_budget.*` in merged config.
///
/// Defaults are the historical constants, so an absent section keeps every
/// existing turn byte-identical. All fields are fail-closed: a bad value falls
/// back to its default rather than loosening the budget.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BudgetPolicy {
    pub(crate) extension_steps: usize,
    pub(in crate::turn) max_extensions: usize,
    pub(in crate::turn) min_cap: usize,
    pub(in crate::turn) thrash_limit: usize,
    pub(in crate::turn) window: usize,
    pub(in crate::turn) ceiling_factor: usize,
}

impl Default for BudgetPolicy {
    fn default() -> Self {
        Self {
            extension_steps: EXTENSION_STEPS,
            max_extensions: MAX_EXTENSIONS,
            min_cap: MIN_CAP_FOR_EXTENSION,
            thrash_limit: THRASH_LIMIT,
            window: WINDOW,
            ceiling_factor: CEILING_FACTOR,
        }
    }
}

impl BudgetPolicy {
    /// Read overrides from a merged config value. Unknown keys and malformed
    /// values are ignored so a partial/typo'd section cannot widen the budget.
    pub(crate) fn from_merged(merged: &Value) -> Self {
        let defaults = Self::default();
        let Some(section) = merged.get("step_budget").and_then(Value::as_object) else {
            return defaults;
        };
        let mut policy = defaults;
        for (key, value) in section {
            let Some(number) = value.as_u64().and_then(|n| usize::try_from(n).ok()) else {
                continue;
            };
            let (minimum, field) = match key.as_str() {
                "extension_steps" => (1, &mut policy.extension_steps),
                "max_extensions" => (0, &mut policy.max_extensions),
                "min_cap" => (1, &mut policy.min_cap),
                "thrash_limit" => (1, &mut policy.thrash_limit),
                "window" => (1, &mut policy.window),
                "ceiling_factor" => (1, &mut policy.ceiling_factor),
                _ => continue,
            };
            if number >= minimum {
                *field = number;
            }
        }
        policy
    }
}

/// Extra steps granted per extension.
pub(in crate::turn) const EXTENSION_STEPS: usize = 15;
/// Hard cap on the number of grants per turn.
pub(in crate::turn) const MAX_EXTENSIONS: usize = 2;
/// Caps below this value are never extended.
pub(in crate::turn) const MIN_CAP_FOR_EXTENSION: usize = 10;
/// Identical `(name, message)` failures reaching this count are thrashing.
pub(in crate::turn) const THRASH_LIMIT: usize = 3;
/// How many trailing observations count as "recent".
pub(in crate::turn) const WINDOW: usize = 5;
/// Total granted extension may never exceed `initial_cap * CEILING_FACTOR`.
pub(in crate::turn) const CEILING_FACTOR: usize = 2;
