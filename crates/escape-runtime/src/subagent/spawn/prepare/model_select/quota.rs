use escape_tools::ToolError;

pub(super) fn collect_quota_denials(
    candidates: &[String],
    models: &crate::subagent::settings::ModelsPolicy,
    quota_usage: Option<&[escape_store::ModelUsageRow]>,
    agent: &str,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut denied: Vec<String> = Vec::new();
    let mut quota_denials: Vec<(String, String)> = Vec::new();
    if let (Some(quota), Some(usage)) = (&models.quota, quota_usage) {
        for reference in candidates {
            let Some(state) = quota.evaluate(reference, usage) else {
                continue;
            };
            if state.limited {
                let reason = if state.over_cost {
                    format!(
                        "quota_cost {:.2}/{:.2}",
                        state.spend_usd.unwrap_or(0.0),
                        state.cost_cap.unwrap_or_default()
                    )
                } else {
                    let max = state.max_requests.unwrap_or_default();
                    let paid_percent =
                        100_u128.saturating_sub(u128::from(quota.reserve_percent.min(100)));
                    let usable_cap = u64::try_from((u128::from(max) * paid_percent).div_ceil(100))
                        .unwrap_or(u64::MAX);
                    if quota.reserve_percent > 0 && usable_cap != max {
                        format!(
                            "quota_requests {}/{max} (usable {usable_cap}, reserve {}%)",
                            state.requests, quota.reserve_percent
                        )
                    } else {
                        format!("quota_requests {}/{max}", state.requests)
                    }
                };
                denied.push(reference.clone());
                quota_denials.push((reference.clone(), reason));
            }
        }
        if !quota_denials.is_empty() {
            tracing::debug!(
                ?quota_denials,
                agent,
                "models.quota denied spawn candidates"
            );
        }
    }
    (denied, quota_denials)
}

pub(super) fn format_model_unavailable_error(
    error: impl std::fmt::Display,
    quota_denials: &[(String, String)],
) -> ToolError {
    let denials = quota_denials
        .iter()
        .map(|(model, reason)| format!("{model} ({reason})"))
        .collect::<Vec<_>>()
        .join(", ");
    if denials.is_empty() {
        ToolError::new(format!("ModelUnavailableError: {error}"))
    } else {
        ToolError::new(format!(
            "ModelUnavailableError: {error}; quota-denied: {denials}"
        ))
    }
}
