//! Authentication flow actions (`start_auth`, `send_auth_input`, `cancel_auth`,
//! `logout`) on [`ExternalAgentLifecycleManager`].

use std::sync::Arc;

use escape_types::{
    EXTERNAL_AGENT_MAX_AUTH_INPUT_BYTES, ExternalAgentAuthFlowState, ExternalAgentAuthFlowStatus,
    ExternalAgentDescriptor,
};
use tokio_util::sync::CancellationToken;

use crate::acp::error::{AcpError, Result};

use super::auth_runner;
use super::profiles;
use super::{ExternalAgentLifecycleEvent, ExternalAgentLifecycleManager, is_auth_active};

impl ExternalAgentLifecycleManager {
    /// Launches the vendor's official CLI login inside an isolated PTY profile directory.
    pub fn start_auth(
        self: &Arc<Self>,
        descriptor: ExternalAgentDescriptor,
        profile_id: Option<String>,
        device_code: bool,
    ) -> Result<ExternalAgentAuthFlowState> {
        let inv = auth_runner::login_invocation(&descriptor, device_code)
            .ok_or(AcpError::Unsupported("in-app CLI sign-in"))?;
        let managed_bin_dir = self.managed_bin_dir(&descriptor.id);
        let binary =
            auth_runner::resolve_login_binary(managed_bin_dir.as_deref(), &inv.binary_candidates)
                .ok_or_else(|| {
                    let cmd = descriptor
                        .login_command
                        .as_deref()
                        .unwrap_or("the official vendor login command");
                    AcpError::RuntimeNotFound(format!(
                        "Could not find '{}' to run sign-in. Install the official CLI first, then run `{cmd}`.",
                        inv.binary_candidates.join(" / ")
                    ))
                })?;

        let profile = if let Some(pid) = profile_id {
            profiles::select_profile(&self.managed_root, &descriptor.id, &pid)?
        } else {
            profiles::ensure_default_profile(&self.managed_root, &descriptor.id)?
        };
        self.emit_profiles(&descriptor);

        let profile_dir =
            profiles::profile_home_dir(&self.managed_root, &descriptor.id, &profile.id);
        let title = format!("{} sign-in", descriptor.display_name);
        let (pty_handle, rx) = auth_runner::spawn_login_pty(
            &self.login_ptys,
            &binary,
            inv.args,
            &profile_dir,
            &title,
        )?;

        let slot = self.slot(&descriptor.id);
        let cancel = CancellationToken::new();
        let initial = {
            let mut guard = slot
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(prev) = guard.auth_cancel.take() {
                prev.cancel();
            }
            if let Some(prev_pty) = guard.auth_pty.take() {
                prev_pty.terminate();
            }
            let now = profiles::now_epoch_ms();
            let st = ExternalAgentAuthFlowState {
                status: ExternalAgentAuthFlowStatus::Pending,
                profile_id: Some(profile.id.clone()),
                auth_url: None,
                user_code: None,
                interactive: true,
                output_lines: Vec::new(),
                message: Some("Starting official CLI sign-in…".to_owned()),
                error: None,
                started_at: Some(now),
                updated_at: Some(now),
            };
            guard.auth_state = Some(st.clone());
            guard.auth_cancel = Some(cancel.clone());
            guard.auth_pty = Some(pty_handle.clone());
            st
        };
        let _ = self.events.send(ExternalAgentLifecycleEvent::AuthUpdated {
            agent_id: descriptor.id.clone(),
            provider_id: descriptor.provider_id.clone(),
            auth_flow: initial.clone(),
        });

        let mgr = Arc::clone(self);
        let profile_id = profile.id;
        tokio::spawn(async move {
            let desc_id = descriptor.id.clone();
            let prov_id = descriptor.provider_id.clone();
            let mgr_update = Arc::clone(&mgr);
            let slot_update = mgr.slot(&desc_id);
            let result = auth_runner::monitor_login_pty(
                pty_handle,
                rx,
                profile_id.clone(),
                cancel,
                move |next| {
                    {
                        let mut guard = slot_update
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        guard.auth_state = Some(next.clone());
                        if !is_auth_active(next.status) {
                            guard.auth_cancel = None;
                            guard.auth_pty = None;
                        }
                    }
                    let _ = mgr_update
                        .events
                        .send(ExternalAgentLifecycleEvent::AuthUpdated {
                            agent_id: desc_id.clone(),
                            provider_id: prov_id.clone(),
                            auth_flow: next,
                        });
                },
            )
            .await;
            if let Ok(final_state) = result
                && final_state.status == ExternalAgentAuthFlowStatus::Succeeded
            {
                let _ = profiles::set_profile_signed_in(
                    &mgr.managed_root,
                    &descriptor.id,
                    &profile_id,
                    true,
                );
                mgr.invalidate_profile_cache(&descriptor.id);
                mgr.emit_profiles(&descriptor);
            }
        });
        Ok(initial)
    }

    /// Writes user input (codes, menu choices, Enter, arrow keys) to an active login PTY.
    pub fn send_auth_input(&self, descriptor: &ExternalAgentDescriptor, data: &str) -> Result<()> {
        if data.len() > EXTERNAL_AGENT_MAX_AUTH_INPUT_BYTES {
            return Err(AcpError::InvalidParams(format!(
                "input exceeds {EXTERNAL_AGENT_MAX_AUTH_INPUT_BYTES} byte limit"
            )));
        }
        let slot = self.slot(&descriptor.id);
        let handle = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .auth_pty
            .clone()
            .ok_or_else(|| {
                AcpError::InvalidParams(format!(
                    "no active interactive sign-in terminal for '{}'",
                    descriptor.id
                ))
            })?;
        handle.write_input(data)
    }

    /// Cancels an active in-app sign-in flow if running.
    pub fn cancel_auth(
        &self,
        descriptor: &ExternalAgentDescriptor,
    ) -> Result<ExternalAgentAuthFlowState> {
        let slot = self.slot(&descriptor.id);
        let mut guard = slot
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(cancel) = guard.auth_cancel.take() {
            cancel.cancel();
        }
        if let Some(pty) = guard.auth_pty.take() {
            pty.terminate();
        }
        let next = ExternalAgentAuthFlowState {
            status: ExternalAgentAuthFlowStatus::Cancelled,
            profile_id: guard.auth_state.as_ref().and_then(|s| s.profile_id.clone()),
            auth_url: None,
            user_code: None,
            interactive: false,
            output_lines: Vec::new(),
            message: Some("Sign-in cancelled.".to_owned()),
            error: None,
            started_at: guard.auth_state.as_ref().and_then(|s| s.started_at),
            updated_at: Some(profiles::now_epoch_ms()),
        };
        guard.auth_state = Some(next.clone());
        drop(guard);
        let _ = self.events.send(ExternalAgentLifecycleEvent::AuthUpdated {
            agent_id: descriptor.id.clone(),
            provider_id: descriptor.provider_id.clone(),
            auth_flow: next.clone(),
        });
        Ok(next)
    }

    /// Signs out of an isolated profile by wiping ONLY that isolated profile dir.
    pub fn logout(
        &self,
        descriptor: &ExternalAgentDescriptor,
        profile_id: Option<String>,
    ) -> Result<()> {
        let _ = self.cancel_auth(descriptor);
        let target = profile_id.or_else(|| self.active_profile_id(&descriptor.id));
        if let Some(pid) = target {
            profiles::wipe_profile_dir(&self.managed_root, &descriptor.id, &pid)?;
            let _ =
                profiles::set_profile_signed_in(&self.managed_root, &descriptor.id, &pid, false);
            self.invalidate_profile_cache(&descriptor.id);
            self.emit_profiles(descriptor);
        }
        let slot = self.slot(&descriptor.id);
        let idle = ExternalAgentAuthFlowState::idle();
        slot.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .auth_state = Some(idle.clone());
        let _ = self.events.send(ExternalAgentLifecycleEvent::AuthUpdated {
            agent_id: descriptor.id.clone(),
            provider_id: descriptor.provider_id.clone(),
            auth_flow: idle,
        });
        Ok(())
    }
}
