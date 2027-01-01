//! Lazy, cooldown-cached, single-flight probe helper for `codex app-server`.

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use escape_llm::ModelInfo;

use super::CodexAppServerDriver;
use crate::acp::error::{AcpError, Result};

/// Minimum interval between automatic background/status probes.
pub(super) const PROBE_TTL: Duration = Duration::from_secs(30);
/// Short timeout for pre-session `initialize` / `account/read` / `model/list` probes.
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub(super) struct ProbeState {
    pub(super) last_attempt: Option<Instant>,
    pub(super) last_error: Option<String>,
    pub(super) generation: u64,
}

impl CodexAppServerDriver {
    /// Probes the Codex CLI on demand when `status()` or `probe_models()` is queried.
    ///
    /// Never runs at server boot. Serializes concurrent probes with `probe_state`,
    /// skips respawning while a live connection is healthy, and caches probe results
    /// for [`PROBE_TTL`].
    pub(super) async fn probe_if_stale(&self) -> Result<()> {
        let current_gen = self
            .lifecycle
            .as_ref()
            .map_or(0, |lc| lc.runtime_generation(&self.descriptor.id));
        let mut state = self.probe_state.lock().await;
        if self.resolve_binary().is_none() {
            self.clear_discovered_state();
            state.last_attempt = None;
            state.last_error = None;
            state.generation = current_gen;
            return Err(self.not_installed_error());
        }
        let gen_changed = state.generation != current_gen;
        if !gen_changed && self.is_live_connected().await {
            state.last_attempt = Some(Instant::now());
            state.last_error = None;
            return Ok(());
        }
        if !gen_changed
            && state
                .last_attempt
                .is_some_and(|at| at.elapsed() < PROBE_TTL)
        {
            if self.signed_in.load(Ordering::Acquire) {
                return Ok(());
            }
            if let Some(ref message) = state.last_error {
                return Err(AcpError::Protocol(message.clone()));
            }
            return Err(AcpError::AuthRequired {
                message: "Codex is installed; sign in with `codex login`.".to_owned(),
            });
        }

        state.last_attempt = Some(Instant::now());
        state.generation = current_gen;
        let probe_cwd = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
        match self
            .ensure_live_with_timeout(&probe_cwd, PROBE_TIMEOUT)
            .await
        {
            Ok(()) => {
                state.last_error = None;
                Ok(())
            }
            Err(err @ AcpError::AuthRequired { .. }) => {
                state.last_error = None;
                Err(err)
            }
            Err(err) => {
                state.last_error = Some(err.to_string());
                Err(err)
            }
        }
    }

    /// Refreshes and returns discovered Codex models without spawning when missing.
    pub async fn probe_models(&self) -> Result<Vec<ModelInfo>> {
        if self.resolve_binary().is_none() {
            self.clear_discovered_state();
            let mut state = self.probe_state.lock().await;
            state.last_attempt = None;
            state.last_error = None;
            return Err(self.not_installed_error());
        }
        self.probe_if_stale().await?;
        Ok(self
            .models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone())
    }

    pub(super) fn clear_discovered_state(&self) {
        self.signed_in.store(false, Ordering::Release);
        self.models
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clear();
    }

    pub(super) fn not_installed_error(&self) -> AcpError {
        AcpError::RuntimeNotFound(
            self.descriptor
                .install_hint
                .clone()
                .unwrap_or_else(|| "codex binary not found".to_owned()),
        )
    }
}
