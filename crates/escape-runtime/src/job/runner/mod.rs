//! Process runner executing command jobs under `<temp>/escape-agent-jobs`.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use escape_config::ConfigService;
use escape_jobs::{CancellationTokens, JobService};
use escape_store::Store;
use escape_tools::sandbox::ShellSandboxMode;
use serde_json::Value;

mod cleanup;
mod execute;
mod process;
mod shell;

#[cfg(all(test, unix))]
mod tests;

pub use cleanup::{cleanup_stale_job_logs, cleanup_stale_lane_logs};

type TokenSlot = Arc<Mutex<Option<CancellationTokens>>>;
type JobServiceSlot = Arc<Mutex<Option<JobService>>>;
type ConfigSlot = Arc<Mutex<Option<Arc<ConfigService>>>>;
type StoreSlot = Arc<Mutex<Option<Arc<Store>>>>;

/// [`escape_jobs::JobRunner`] that executes command jobs in `job.cwd` with captured output logs.
#[derive(Debug, Clone, Default)]
pub struct ProcessJobRunner {
    tokens: TokenSlot,
    jobs: JobServiceSlot,
    config: ConfigSlot,
    store: StoreSlot,
}

/// Compat alias.
pub type ProcessLaneRunner = ProcessJobRunner;

impl ProcessJobRunner {
    /// Builds a runner with a cancellation table.
    #[must_use]
    pub fn new(tokens: CancellationTokens) -> Self {
        Self {
            tokens: Arc::new(Mutex::new(Some(tokens))),
            jobs: Arc::default(),
            config: Arc::default(),
            store: Arc::default(),
        }
    }

    /// Builds an unbound runner; attach via [`Self::bind`].
    #[must_use]
    pub fn unbound() -> Self {
        Self::default()
    }

    /// Builds a runner bound to an existing `JobService`.
    #[must_use]
    pub fn for_service(service: &JobService) -> Self {
        let runner = Self::new(service.tokens());
        runner.bind(service);
        runner
    }

    /// Attaches the cancellation table and handle of `service`.
    pub fn bind(&self, service: &JobService) {
        *self.tokens.lock().unwrap_or_else(PoisonError::into_inner) = Some(service.tokens());
        *self.jobs.lock().unwrap_or_else(PoisonError::into_inner) = Some(service.clone());
    }

    /// Attaches configuration and store handles so command jobs inherit
    /// `tools.sandbox`, `tools.writable_paths`, `tools.scrub_secrets`, and
    /// `session.metadata.environment`.
    pub fn bind_context(&self, config: Arc<ConfigService>, store: Arc<Store>) {
        *self.config.lock().unwrap_or_else(PoisonError::into_inner) = Some(config);
        *self.store.lock().unwrap_or_else(PoisonError::into_inner) = Some(store);
    }

    fn token_table(&self) -> CancellationTokens {
        self.tokens
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .unwrap_or_default()
    }

    fn jobs_handle(&self) -> Option<JobService> {
        self.jobs
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn store_handle(&self) -> Option<Arc<Store>> {
        self.store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    async fn resolve_execution_policy(
        &self,
        owner_session: Option<&str>,
    ) -> (
        ShellSandboxMode,
        Vec<PathBuf>,
        bool,
        BTreeMap<String, String>,
    ) {
        let cfg = self
            .config
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        let (sandbox, writable_paths, scrub_secrets) = if let Some(cfg) = cfg {
            let merged = cfg.merged();
            let sandbox = merged
                .pointer("/tools/sandbox")
                .and_then(Value::as_str)
                .and_then(ShellSandboxMode::from_config_str)
                .unwrap_or(ShellSandboxMode::Off);
            let writable = merged
                .pointer("/tools/writable_paths")
                .and_then(Value::as_array)
                .map(|items| {
                    items
                        .iter()
                        .filter_map(Value::as_str)
                        .map(PathBuf::from)
                        .collect()
                })
                .unwrap_or_default();
            let scrub = merged
                .pointer("/tools/scrub_secrets")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            (sandbox, writable, scrub)
        } else {
            (ShellSandboxMode::Off, Vec::new(), true)
        };

        let mut env_vars = BTreeMap::new();
        let store = self
            .store
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let (Some(store), Some(session_id)) = (store, owner_session)
            && let Ok(Some(session)) = store.get_session(session_id).await
            && let Some(env_obj) = session
                .pointer("/metadata/environment")
                .and_then(Value::as_object)
        {
            for (k, v) in env_obj {
                if let Some(val) = v.as_str() {
                    env_vars.insert(k.clone(), val.to_owned());
                }
            }
        }
        (sandbox, writable_paths, scrub_secrets, env_vars)
    }
}
