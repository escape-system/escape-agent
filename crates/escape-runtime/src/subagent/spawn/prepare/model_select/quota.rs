use escape_tools::ToolError;

use crate::subagent::settings::normalize_model_ref;

pub(super) fn find_usage_row<'a>(
    usage: &'a [escape_store::ModelUsageRow],
    reference: &str,
) -> Option<&'a escape_store::ModelUsageRow> {
    let target = normalize_model_ref(reference);
    usage
        .iter()
        .find(|row| target == normalize_model_ref(&format!("{}/{}", row.provider_id, row.model_id)))
}

pub(super) fn collect_quota_denials(
    candidates: &[String],
    models: &crate::subagent::settings::ModelsPolicy,
    quota_usage: Option<&[escape_store::ModelUsageRow]>,
    agent: &str,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut denied: Vec<String> = Vec::new();
    let mut quota_denials: Vec<(String, String)> = Vec::new();
    if let (Some(quota), Some(usage)) = (&models.quota, quota_usage) {
        let fraction = quota.usable_fraction();
        // `(100 - reserve_percent)` as an integer so request counts never go
        // through a lossy float.
        let paid_percent = 100_u128.saturating_sub(u128::from(quota.reserve_percent));
        for reference in candidates {
            let Some(budget) = quota.budget_for(reference) else {
                continue;
            };
            let row = find_usage_row(usage, reference);
            let cost = row.map_or(0.0, |row| row.cost);
            let requests = u64::try_from(row.map_or(0, |row| row.requests)).unwrap_or(0);
            let cost_cap = budget.max_cost_usd.map(|max| max * fraction);
            let over_cost = cost_cap.is_some_and(|cap| cost >= cap);
            let over_requests = budget
                .max_requests
                .is_some_and(|max| u128::from(requests) * 100 >= u128::from(max) * paid_percent);
            if over_cost || over_requests {
                let reason = if over_cost {
                    format!("quota_cost {cost:.2}/{:.2}", cost_cap.unwrap_or_default())
                } else {
                    format!(
                        "quota_requests {requests}/{}",
                        budget.max_requests.unwrap_or_default()
                    )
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
