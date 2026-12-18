use crate::runtime::Runtime;

#[allow(unused_imports)]
pub(in crate::turn) use crate::capability::job_permission_plan;

/// Whether any resource-scoped `allow` rule keeps `action` visible for the
/// computed tool list (for example organizer `job status`/`job wait`).
pub(in crate::turn) fn has_resource_scoped_allow(
    runtime: &Runtime,
    agent_id: &str,
    session_rules: &[escape_config::PermissionRule],
    action: &str,
) -> bool {
    crate::capability::has_resource_scoped_allow(
        &runtime.inner.config.config,
        agent_id,
        session_rules,
        action,
    )
}
