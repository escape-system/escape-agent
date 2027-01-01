//! Cached status overlay projection, usage storage, and profile store helpers
//! for [`ExternalAgentLifecycleManager`].

use escape_types::{
    ExternalAgentAvailability, ExternalAgentDescriptor, ExternalAgentProfileSummary,
    ExternalAgentStatus, ExternalAgentUsageSnapshot,
};

use super::installer;
use super::profiles;
use super::{ExternalAgentLifecycleEvent, ExternalAgentLifecycleManager};

impl ExternalAgentLifecycleManager {
    /// Enriches a driver's [`ExternalAgentStatus`] using cached state in a
    /// single pass (zero redundant disk I/O per poll).
    pub fn apply_status_overlay(
        &self,
        status: &mut ExternalAgentStatus,
        authoritative_signed_in: Option<bool>,
    ) {
        let descriptor = &status.descriptor;
        let active_managed = self.cached_active_managed(&descriptor.id);
        let managed = active_managed.is_some();
        let install = {
            let slot = self.slot(&descriptor.id);
            slot.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .install_state
                .clone()
        }
        .unwrap_or_else(|| {
            installer::state_from_cached(
                descriptor,
                active_managed.as_ref(),
                self.cached_npm_available(),
            )
        });
        let store = self.cached_profile_store(&descriptor.id);
        let active_id = store_active_id(&store);
        let profile_signed_in = store_active_signed_in(&store);
        let profiles = store_summaries(store);

        status.can_install = install.supported;
        status.can_uninstall = managed;
        status.managed_install = managed;
        status.can_manage_profiles = descriptor.supports_profiles;
        status.profile_count = profiles.len();
        status.active_profile_id = active_id;
        status.profiles = profiles;
        status.auth_flow = self.auth_flow_state(&descriptor.id);
        status.usage = self.cached_usage(&descriptor.id);
        status.install = Some(install);

        let effective_signed_in =
            authoritative_signed_in.unwrap_or(status.signed_in || profile_signed_in);
        if effective_signed_in && status.installed {
            status.signed_in = true;
            status.availability = ExternalAgentAvailability::Ready;
            status.message = None;
        }
    }

    /// Returns the most recently cached usage snapshot for `agent_id`, if any.
    #[must_use]
    pub fn cached_usage(&self, agent_id: &str) -> Option<ExternalAgentUsageSnapshot> {
        let slot = self.slot(agent_id);
        slot.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usage
            .clone()
    }

    /// Stores and broadcasts a refreshed usage snapshot from an official runtime.
    pub fn record_usage(
        &self,
        descriptor: &ExternalAgentDescriptor,
        usage: ExternalAgentUsageSnapshot,
    ) {
        let slot = self.slot(&descriptor.id);
        slot.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .usage = Some(usage.clone());
        let _ = self.events.send(ExternalAgentLifecycleEvent::UsageUpdated {
            agent_id: descriptor.id.clone(),
            provider_id: descriptor.provider_id.clone(),
            usage,
        });
    }

    pub(super) fn emit_profiles(&self, descriptor: &ExternalAgentDescriptor) {
        let store = self.cached_profile_store(&descriptor.id);
        let active_profile_id = store_active_id(&store);
        let profiles = store_summaries(store);
        let _ = self
            .events
            .send(ExternalAgentLifecycleEvent::ProfilesUpdated {
                agent_id: descriptor.id.clone(),
                provider_id: descriptor.provider_id.clone(),
                profiles,
                active_profile_id,
            });
    }
}

pub(super) fn store_summaries(store: profiles::ProfileStore) -> Vec<ExternalAgentProfileSummary> {
    let active = store.active_profile_id.as_deref();
    store
        .profiles
        .into_iter()
        .map(|mut profile| {
            profile.active = active == Some(profile.id.as_str());
            profile
        })
        .collect()
}

pub(super) fn store_active_id(store: &profiles::ProfileStore) -> Option<String> {
    store
        .active_profile_id
        .clone()
        .filter(|id| store.profiles.iter().any(|p| &p.id == id))
        .or_else(|| store.profiles.first().map(|p| p.id.clone()))
}

pub(super) fn store_active_signed_in(store: &profiles::ProfileStore) -> bool {
    let active_id = store
        .active_profile_id
        .as_deref()
        .or_else(|| store.profiles.first().map(|p| p.id.as_str()));
    active_id.is_some_and(|id| store.profiles.iter().any(|p| p.id == id && p.signed_in))
}
