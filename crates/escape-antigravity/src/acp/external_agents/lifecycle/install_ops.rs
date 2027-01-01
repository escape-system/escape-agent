//! Managed installation lifecycle actions (`start_install`, `cancel_install`,
//! `uninstall`) on [`ExternalAgentLifecycleManager`].

use std::sync::Arc;

use escape_types::{ExternalAgentDescriptor, ExternalAgentInstallPhase, ExternalAgentInstallState};
use tokio_util::sync::CancellationToken;

use crate::acp::error::Result;

use super::installer;
use super::profiles;
use super::{
    CachedManaged, ExternalAgentLifecycleEvent, ExternalAgentLifecycleManager, is_install_active,
};

impl ExternalAgentLifecycleManager {
    /// Starts an explicit background installation task (idempotent while already active).
    pub fn start_install(
        self: &Arc<Self>,
        descriptor: ExternalAgentDescriptor,
    ) -> Result<ExternalAgentInstallState> {
        profiles::validate_safe_id(&descriptor.id, "agent")?;
        let npm_ok = self.cached_npm_available();
        let active_ver = self
            .cached_active_managed(&descriptor.id)
            .and_then(|info| info.version);
        let slot = self.slot(&descriptor.id);
        let cancel = CancellationToken::new();
        let initial = {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = &guard.install_state
                && is_install_active(existing.phase)
            {
                return Ok(existing.clone());
            }
            let (strategy, supported, unsupported_reason) =
                installer::inspect_support(&descriptor, npm_ok);
            let st = ExternalAgentInstallState {
                phase: ExternalAgentInstallPhase::Checking,
                supported,
                strategy,
                active_version: active_ver,
                active_path: None,
                latest_version: None,
                bytes_downloaded: None,
                bytes_total: None,
                error: None,
                unsupported_reason,
                log_tail: None,
            };
            guard.install_state = Some(st.clone());
            guard.install_cancel = Some(cancel.clone());
            st
        };
        let _ = self
            .events
            .send(ExternalAgentLifecycleEvent::InstallUpdated {
                agent_id: descriptor.id.clone(),
                provider_id: descriptor.provider_id.clone(),
                install: initial.clone(),
            });

        let mgr = Arc::clone(self);
        let managed_root = self.managed_root.clone();
        let registry_url = self.registry_url.clone();
        let npm_override = self.npm_override.clone();
        let min_free = self.min_free_bytes;
        tokio::spawn(async move {
            let desc_id = descriptor.id.clone();
            let prov_id = descriptor.provider_id.clone();
            let mgr_update = Arc::clone(&mgr);
            let slot_update = mgr.slot(&desc_id);
            let _ = installer::run_managed_install(
                managed_root,
                descriptor,
                registry_url,
                npm_override,
                npm_ok,
                min_free,
                cancel,
                move |next| {
                    {
                        let mut guard = slot_update
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.install_state = Some(next.clone());
                        if !is_install_active(next.phase) {
                            guard.install_cancel = None;
                        }
                        if next.phase == ExternalAgentInstallPhase::Installed {
                            guard.active_managed = CachedManaged::Unknown;
                            guard.generation = guard.generation.wrapping_add(1);
                        }
                    }
                    let _ = mgr_update
                        .events
                        .send(ExternalAgentLifecycleEvent::InstallUpdated {
                            agent_id: desc_id.clone(),
                            provider_id: prov_id.clone(),
                            install: next,
                        });
                },
            )
            .await;
        });
        Ok(initial)
    }

    /// Cancels an active managed installation if running.
    pub fn cancel_install(
        &self,
        descriptor: &ExternalAgentDescriptor,
    ) -> Result<ExternalAgentInstallState> {
        let slot = self.slot(&descriptor.id);
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cancel) = guard.install_cancel.take() {
            cancel.cancel();
            if let Some(st) = guard.install_state.as_mut() {
                st.phase = ExternalAgentInstallPhase::Cancelled;
                st.error = None;
                let out = st.clone();
                drop(guard);
                let _ = self
                    .events
                    .send(ExternalAgentLifecycleEvent::InstallUpdated {
                        agent_id: descriptor.id.clone(),
                        provider_id: descriptor.provider_id.clone(),
                        install: out.clone(),
                    });
                return Ok(out);
            }
        }
        drop(guard);
        Ok(self.install_state(descriptor))
    }

    /// Removes the managed runtime directory for `descriptor`.
    pub async fn uninstall(
        &self,
        descriptor: &ExternalAgentDescriptor,
    ) -> Result<ExternalAgentInstallState> {
        let _ = self.cancel_install(descriptor);
        let npm_ok = self.cached_npm_available();
        let next = installer::uninstall_managed(&self.managed_root, descriptor, npm_ok).await?;
        self.invalidate_install_cache(&descriptor.id);
        let slot = self.slot(&descriptor.id);
        {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.install_state = Some(next.clone());
            guard.install_cancel = None;
        }
        let _ = self
            .events
            .send(ExternalAgentLifecycleEvent::InstallUpdated {
                agent_id: descriptor.id.clone(),
                provider_id: descriptor.provider_id.clone(),
                install: next.clone(),
            });
        Ok(next)
    }
}
