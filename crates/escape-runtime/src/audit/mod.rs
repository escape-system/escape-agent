//! On-demand Session Audit report builder (`docs/34-mission-runtime.md` §6.3).
//!
//! The builder resolves the requested scope to a bounded session-id set,
//! queries the durable store through the bounded `escape-store` audit queries,
//! loads the workspace manifest for budgets/target directories, samples OS
//! resources through an injectable [`ResourceProbe`], and derives diagnostic
//! warnings from [`AuditThresholds`].

mod resources;
mod warnings;

use escape_jobs::SystemResourceProbe;
use escape_store::Store;
use escape_types::audit::{AuditThresholds, SessionAuditReport};
use escape_types::now_millis;

use crate::Runtime;
use crate::runtime::RuntimeError;

pub use escape_jobs::{ResourceAvailability, ResourceProbe};
pub use warnings::egress_audit_warning;

/// Maximum sessions included in a `scope=tree` report.
pub const AUDIT_TREE_SESSION_LIMIT: usize = 200;

/// Audit scope selector (`tree` default or single `session`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AuditScope {
    /// Root-resolved subtree including peers and children.
    #[default]
    Tree,
    /// Only the requested session id.
    Session,
}

impl AuditScope {
    /// Wire string (`"tree"` or `"session"`).
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tree => "tree",
            Self::Session => "session",
        }
    }

    /// Parses the query value (`"tree"` or `"session"`).
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "tree" => Some(Self::Tree),
            "session" => Some(Self::Session),
            _ => None,
        }
    }
}

/// Options for building one audit report; defaults are production behavior.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionAuditOptions {
    /// Tree or single-session scope.
    pub scope: AuditScope,
    /// Optional epoch-ms lower bound applied to dated rows/events.
    pub since: Option<i64>,
    /// Warning thresholds.
    pub thresholds: AuditThresholds,
    /// Fixed generation time (tests); defaults to the current time.
    pub generated: Option<i64>,
}

impl Default for SessionAuditOptions {
    fn default() -> Self {
        Self {
            scope: AuditScope::Tree,
            since: None,
            thresholds: AuditThresholds::default(),
            generated: None,
        }
    }
}

impl Runtime {
    /// Builds the Session Audit report with default thresholds and OS probe.
    pub async fn session_audit_report(
        &self,
        session_id: &str,
        scope: AuditScope,
        since: Option<i64>,
    ) -> Result<SessionAuditReport, RuntimeError> {
        let options = SessionAuditOptions {
            scope,
            since,
            ..Default::default()
        };
        self.session_audit_report_with(session_id, &options, &SystemResourceProbe)
            .await
    }

    /// Builds the Session Audit report with injectable options and probe.
    pub async fn session_audit_report_with(
        &self,
        session_id: &str,
        options: &SessionAuditOptions,
        probe: &dyn ResourceProbe,
    ) -> Result<SessionAuditReport, RuntimeError> {
        let directory = self.resolve_session_directory(session_id).await;
        let store = self.inner.config.store.as_ref();
        Ok(build_session_audit_report(store, &directory, session_id, options, probe).await?)
    }
}

/// Builds one Session Audit report for `session_id`.
pub async fn build_session_audit_report(
    store: &Store,
    session_directory: &str,
    session_id: &str,
    options: &SessionAuditOptions,
    probe: &dyn ResourceProbe,
) -> Result<SessionAuditReport, escape_store::StoreError> {
    let session_ids = scoped_session_ids(store, session_id, options.scope).await?;
    let policy_data = store.audit_policy(&session_ids, options.since).await?;
    let verify = store
        .audit_verify(
            &session_ids,
            options.since,
            options.thresholds.verify_nudge_loop,
        )
        .await?;
    let background = store.audit_background(&session_ids, options.since).await?;
    let observer = store.audit_observer(&session_ids, options.since).await?;
    let jobs = store.audit_jobs(&session_ids, options.since).await?;
    let usage = store.audit_usage(&session_ids, options.since).await?;
    let manifest = resources::load_manifest(session_directory, session_id);
    let resources_section = resources::sample(probe, session_directory, &manifest);
    let mut report = SessionAuditReport {
        session_id: session_id.to_owned(),
        scope: options.scope.as_str().to_owned(),
        generated: options.generated.unwrap_or_else(now_millis),
        policy: policy_data.policy.clone(),
        verify,
        background,
        observer,
        jobs,
        usage,
        resources: resources_section,
        warnings: Vec::new(),
    };
    report.warnings = warnings::build_warnings(
        &report,
        &policy_data.patterns,
        &manifest.budgets,
        &options.thresholds,
    );
    Ok(report)
}

async fn scoped_session_ids(
    store: &Store,
    session_id: &str,
    scope: AuditScope,
) -> Result<Vec<String>, escape_store::StoreError> {
    match scope {
        AuditScope::Session => Ok(vec![session_id.to_owned()]),
        AuditScope::Tree => {
            let root = store
                .session_node(session_id)
                .await?
                .map(|node| node.root_id)
                .filter(|id| !id.is_empty())
                .unwrap_or_else(|| session_id.to_owned());
            let ids: Vec<String> = store
                .session_tree(&root, AUDIT_TREE_SESSION_LIMIT)
                .await?
                .into_iter()
                .map(|node| node.id)
                .collect();
            if ids.is_empty() {
                Ok(vec![session_id.to_owned()])
            } else {
                Ok(ids)
            }
        }
    }
}
