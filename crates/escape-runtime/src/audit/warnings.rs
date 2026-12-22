//! Deterministic audit warnings derived from thresholds and report sections.

use escape_config::WorkspaceBudgets;
use escape_jobs::{GIB_BYTES, MIB_BYTES};
use escape_store::PolicyPatternCount;
use escape_types::audit::{AuditSeverity, AuditThresholds, AuditWarning, SessionAuditReport};

/// Builds warnings in a stable order:
/// `verify_nudge_loop`, `background_noop`, `observer_cancellations`,
/// `policy_denial_pattern`, `job_lock_wait`, `resources_low`,
/// `unverified_changes`, `step_limit_hits`.
#[allow(clippy::too_many_lines)]
pub(super) fn build_warnings(
    report: &SessionAuditReport,
    patterns: &[PolicyPatternCount],
    budgets: &WorkspaceBudgets,
    thresholds: &AuditThresholds,
) -> Vec<AuditWarning> {
    let mut warnings = Vec::new();
    let loops = report.verify.loops;
    if loops > 0 {
        warnings.push(AuditWarning::new(
            "verify_nudge_loop",
            AuditSeverity::Warn,
            format!(
                "{loops} verification blocker(s) reached the nudge loop threshold ({})",
                thresholds.verify_nudge_loop
            ),
            Some(loops),
        ));
    }
    let noop = report.background.noop_requests;
    if noop > 0 {
        warnings.push(AuditWarning::new(
            "background_noop",
            AuditSeverity::Warn,
            format!("{noop} background request(s) detached nothing (noop)"),
            Some(noop),
        ));
    }
    let cancellations = report.observer.cancellations;
    if cancellations > 0 {
        warnings.push(AuditWarning::new(
            "observer_cancellations",
            AuditSeverity::Warn,
            format!("{cancellations} destructive observer cancellation(s) recorded"),
            Some(cancellations),
        ));
    }
    let mut sorted_patterns: Vec<&PolicyPatternCount> = patterns
        .iter()
        .filter(|pattern| pattern.count >= thresholds.policy_denial_pattern)
        .collect();
    sorted_patterns.sort_by(|left, right| {
        left.reason_code
            .cmp(&right.reason_code)
            .then_with(|| left.tool.cmp(&right.tool))
    });
    for pattern in sorted_patterns {
        let message = match pattern.tool.as_deref() {
            Some(tool) if !tool.is_empty() => format!(
                "{} policy denials share reason `{}` and tool `{tool}`",
                pattern.count, pattern.reason_code
            ),
            _ => format!(
                "{} policy denials share reason `{}`",
                pattern.count, pattern.reason_code
            ),
        };
        warnings.push(AuditWarning::new(
            "policy_denial_pattern",
            AuditSeverity::Warn,
            message,
            Some(pattern.count),
        ));
    }
    let max_wait = report.jobs.lock_wait_ms.max;
    if max_wait > thresholds.job_lock_wait_ms {
        warnings.push(AuditWarning::new(
            "job_lock_wait",
            AuditSeverity::Warn,
            format!(
                "maximum job lock wait {max_wait} ms exceeds threshold {} ms",
                thresholds.job_lock_wait_ms
            ),
            None,
        ));
    }
    if let Some(min_gb) = budgets.disk_min_free_gb {
        let required = min_gb.saturating_mul(GIB_BYTES);
        if let Some(available) = report.resources.disk_free_bytes
            && available < required
        {
            warnings.push(AuditWarning::new(
                "resources_low",
                AuditSeverity::Critical,
                format!(
                    "disk free {available} bytes is below required {required} bytes ({min_gb} GiB)"
                ),
                None,
            ));
        }
    }
    if let Some(min_mb) = budgets.ram_min_free_mb {
        let required = min_mb.saturating_mul(MIB_BYTES);
        if let Some(available) = report.resources.ram_available_bytes
            && available < required
        {
            warnings.push(AuditWarning::new(
                "resources_low",
                AuditSeverity::Critical,
                format!(
                    "ram available {available} bytes is below required {required} bytes ({min_mb} MiB)"
                ),
                None,
            ));
        }
    }
    if !report.verify.unverified.is_empty() {
        let files: u64 = report
            .verify
            .unverified
            .iter()
            .map(|entry| entry.files.len() as u64)
            .sum();
        warnings.push(AuditWarning::new(
            "unverified_changes",
            AuditSeverity::Warn,
            format!(
                "{files} unverified file(s) remain across {} snapshot(s)",
                report.verify.unverified.len()
            ),
            Some(files),
        ));
    }
    let limit_hits = report.usage.steps.limit_hits;
    if limit_hits > 0 {
        warnings.push(AuditWarning::new(
            "step_limit_hits",
            AuditSeverity::Warn,
            format!("{limit_hits} step-limit hard cap hit(s) recorded"),
            Some(limit_hits),
        ));
    }
    warnings
}

/// Builds a non-blocking, best-effort audit warning for observed outbound
/// egress telemetry. This is observational telemetry only and never a sandbox
/// boundary.
#[must_use]
pub fn egress_audit_warning(
    outbound_count: u64,
    sample_destinations: &[String],
) -> Option<AuditWarning> {
    if outbound_count == 0 {
        return None;
    }
    let suffix = if sample_destinations.is_empty() {
        String::new()
    } else {
        let preview = sample_destinations
            .iter()
            .take(3)
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        format!(" (e.g. {preview})")
    };
    Some(AuditWarning::new(
        "egress_outbound_observed",
        AuditSeverity::Warn,
        format!(
            "best-effort telemetry (not a sandbox boundary): {outbound_count} outbound egress \
             command(s)/URL(s) observed{suffix}"
        ),
        Some(outbound_count),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn egress_audit_warning_labels_best_effort_telemetry() {
        assert!(egress_audit_warning(0, &[]).is_none());
        let warning = egress_audit_warning(
            2,
            &["git push origin main".to_owned(), "npm publish".to_owned()],
        )
        .expect("warning");
        assert_eq!(warning.code, "egress_outbound_observed");
        assert_eq!(warning.severity, AuditSeverity::Warn);
        assert_eq!(warning.count, Some(2));
        assert!(warning.message.contains("best-effort telemetry"));
        assert!(warning.message.contains("not a sandbox boundary"));
        assert!(warning.message.contains("git push origin main"));
    }
}
