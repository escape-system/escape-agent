//! Authentication, managed install/uninstall, and explicit usage reporting for [`super::AntigravityAcpManager`].

use super::super::error::{AcpError, Result};
use super::super::install::{InstallState, ReleaseAsset};
use super::super::profile::{
    AntigravityAuthConfig, AntigravityAuthMethod, CodeLoginProcess, LoginRedirectKind,
    parse_authorization_url, validate_callback_url,
};
use super::super::session::DEFAULT_REQUEST_TIMEOUT;
use super::super::usage::{AntigravityUsageReport, probe_usage};
use super::types::{AuthFlowSnapshot, AuthProgressStatus};
use super::{AntigravityAcpManager, CONNECT_TIMEOUT};

impl AntigravityAcpManager {
    pub(super) fn is_signed_in(&self, cfg: &AntigravityAuthConfig) -> bool {
        let profile = self.profile();
        match cfg.auth_method {
            AntigravityAuthMethod::OAuthPersonal | AntigravityAuthMethod::OAuthBusiness => {
                profile.token_path.is_file()
            }
            AntigravityAuthMethod::GeminiApiKey | AntigravityAuthMethod::AgentPlatform => {
                cfg.config_issue().is_none()
            }
        }
    }

    /// Explicitly checks the configured updater manifest for the latest release version.
    pub async fn check_latest_manifest(&self) -> Result<ReleaseAsset> {
        self.installer.check_latest_manifest().await
    }

    /// Explicitly downloads, verifies, validates, and activates the latest `agy` release.
    pub async fn install_runtime(&self) -> Result<InstallState> {
        self.installer.install_from_manifest().await
    }

    /// Explicitly downloads and activates a specific release asset.
    pub async fn install_asset(&self, asset: &ReleaseAsset) -> Result<InstallState> {
        self.installer.install_asset(asset).await
    }

    /// Explicitly uninstalls managed CLI runtimes and closes any managed live child.
    pub async fn uninstall_runtime(&self) -> Result<InstallState> {
        let _prompt_guard = self.prompt_lock.lock().await;
        let _switch_guard = self.switch_lock.lock().await;
        self.guard_no_active_turns("uninstall the Antigravity runtime")?;
        self.shutdown().await;
        self.installer.uninstall().await
    }

    /// Updates authentication settings (OAuth method or in-memory API key).
    pub async fn configure_auth(&self, mut config: AntigravityAuthConfig) -> Result<()> {
        let _prompt_guard = self.prompt_lock.lock().await;
        let _switch_guard = self.switch_lock.lock().await;
        self.guard_no_active_turns("reconfigure Antigravity authentication")?;
        if let Some(msg) = config.config_issue() {
            return Err(AcpError::InvalidParams(msg));
        }
        config.gcp_project = config.gcp_project.trim().to_owned();
        config.gcp_location = config.gcp_location.trim().to_owned();
        if config.auth_method.uses_browser() {
            config.api_key.clear();
        }
        if matches!(
            config.auth_method,
            AntigravityAuthMethod::OAuthPersonal | AntigravityAuthMethod::GeminiApiKey
        ) {
            config.gcp_project.clear();
            config.gcp_location.clear();
        }
        let cred_ready = !config.auth_method.uses_browser() && config.config_issue().is_none();
        self.sync_active_profile_auth(&config, cred_ready);
        *self.auth_config.write().await = config;
        self.shutdown().await;
        Ok(())
    }

    /// Starts Google OAuth headless login (`agy --login`) or completes API key auth.
    pub async fn start_auth(
        &self,
        method: AntigravityAuthMethod,
        api_key: Option<String>,
    ) -> Result<AuthFlowSnapshot> {
        self.cancel_auth().await;
        let mut cfg = self.auth_config.read().await.clone();
        cfg.auth_method = method;
        if let Some(key) = api_key {
            cfg = cfg.with_api_key(key);
        }
        if !method.uses_browser() {
            if let Some(msg) = cfg.config_issue() {
                return Err(AcpError::InvalidParams(msg));
            }
            self.configure_auth(cfg).await?;
            let flow = AuthFlowSnapshot {
                status: AuthProgressStatus::Authenticated,
                method,
                auth_url: None,
                redirect_kind: None,
                error: None,
            };
            let mut st = self.auth_state.lock().await;
            st.flow = flow.clone();
            st.pending = None;
            return Ok(flow);
        }

        let runtime = self.resolve_runtime().await?;
        let profile = self.profile();
        let proc = CodeLoginProcess::start_with_home(
            &runtime,
            &profile,
            &cfg,
            self.config.user_home.as_deref(),
            &self.config.state_dir,
            CONNECT_TIMEOUT,
        )
        .await?;
        // Persist auth method only after `--login` spawned and produced an auth URL.
        *self.auth_config.write().await = cfg.clone();
        self.sync_active_profile_auth(&cfg, false);
        let pending = proc.authorization.clone();
        let flow = AuthFlowSnapshot {
            status: AuthProgressStatus::Pending,
            method,
            auth_url: Some(pending.authorization_url.clone()),
            redirect_kind: Some(pending.kind),
            error: None,
        };
        let mut st = self.auth_state.lock().await;
        st.flow = flow.clone();
        st.login_proc = Some(proc);
        st.pending = Some(pending);
        Ok(flow)
    }

    /// Records a validated loopback authorization URL manually (when intercepted from stdout).
    pub async fn register_pending_url(
        &self,
        raw_url: &str,
        kind: LoginRedirectKind,
    ) -> Result<AuthFlowSnapshot> {
        let pending = parse_authorization_url(raw_url, kind)?;
        let method = self.auth_config.read().await.auth_method;
        let flow = AuthFlowSnapshot {
            status: AuthProgressStatus::Pending,
            method,
            auth_url: Some(pending.authorization_url.clone()),
            redirect_kind: Some(pending.kind),
            error: None,
        };
        let mut st = self.auth_state.lock().await;
        st.flow = flow.clone();
        st.pending = Some(pending);
        Ok(flow)
    }

    /// Returns current auth flow state.
    pub async fn auth_flow_status(&self) -> AuthFlowSnapshot {
        self.auth_state.lock().await.flow.clone()
    }

    /// Completes pending headless login using an authorization code or pasted redirect URL.
    pub async fn submit_auth_code(&self, code: &str) -> Result<AuthFlowSnapshot> {
        let proc = {
            let mut st = self.auth_state.lock().await;
            st.login_proc.take()
        };
        let Some(proc) = proc else {
            return Err(AcpError::InvalidParams(
                "no pending Antigravity ACP login flow".to_owned(),
            ));
        };
        let outcome = proc.complete(code, CONNECT_TIMEOUT).await;
        let method = self.auth_config.read().await.auth_method;
        let flow = match outcome {
            Ok(()) => AuthFlowSnapshot {
                status: AuthProgressStatus::Authenticated,
                method,
                auth_url: None,
                redirect_kind: None,
                error: None,
            },
            Err(err) => AuthFlowSnapshot {
                status: AuthProgressStatus::Failed,
                method,
                auth_url: None,
                redirect_kind: None,
                error: Some(err.to_string()),
            },
        };
        let err_opt = flow.error.clone();
        let mut st = self.auth_state.lock().await;
        st.flow = flow.clone();
        if err_opt.is_none() {
            st.pending = None;
        }
        if let Some(err) = err_opt {
            return Err(AcpError::AuthRequired { message: err });
        }
        Ok(flow)
    }

    /// Completes pending OAuth using a validated loopback callback URL.
    pub async fn complete_auth_callback(&self, raw_url: &str) -> Result<AuthFlowSnapshot> {
        let pending = {
            let st = self.auth_state.lock().await;
            st.pending.clone()
        }
        .ok_or_else(|| {
            AcpError::InvalidParams("no pending OAuth authorization URL to validate".to_owned())
        })?;
        let validated = validate_callback_url(&pending, raw_url)?;
        let oauth_error = validated
            .query_pairs()
            .find(|(k, _)| k == "error")
            .map(|(_, v)| v.into_owned());
        let forward_res = super::super::profile::forward_loopback_callback(&validated).await;

        let proc = {
            let mut st = self.auth_state.lock().await;
            st.pending = None;
            st.login_proc.take()
        };
        let method = self.auth_config.read().await.auth_method;

        if let Some(err_code) = oauth_error {
            if let Some(proc) = proc {
                proc.cancel().await;
            }
            let message = format!("Google sign-in failed: {err_code}");
            let flow = AuthFlowSnapshot {
                status: AuthProgressStatus::Failed,
                method,
                auth_url: None,
                redirect_kind: None,
                error: Some(message.clone()),
            };
            self.auth_state.lock().await.flow = flow;
            return Err(AcpError::AuthRequired { message });
        }

        if let Err(err) = forward_res {
            if let Some(proc) = proc {
                proc.cancel().await;
            }
            let flow = AuthFlowSnapshot {
                status: AuthProgressStatus::Failed,
                method,
                auth_url: None,
                redirect_kind: None,
                error: Some(err.to_string()),
            };
            self.auth_state.lock().await.flow = flow;
            return Err(err);
        }

        if let Some(proc) = proc
            && let Err(err) = proc.wait_loopback_complete(CONNECT_TIMEOUT).await
        {
            let flow = AuthFlowSnapshot {
                status: AuthProgressStatus::Failed,
                method,
                auth_url: None,
                redirect_kind: None,
                error: Some(err.to_string()),
            };
            self.auth_state.lock().await.flow = flow;
            return Err(err);
        }

        let flow = AuthFlowSnapshot {
            status: AuthProgressStatus::Authenticated,
            method,
            auth_url: None,
            redirect_kind: None,
            error: None,
        };
        self.auth_state.lock().await.flow = flow.clone();
        Ok(flow)
    }

    /// Cancels any active headless login process cleanly.
    pub async fn cancel_auth(&self) {
        let proc = {
            let mut st = self.auth_state.lock().await;
            st.flow.status = AuthProgressStatus::Cancelled;
            st.pending = None;
            st.login_proc.take()
        };
        if let Some(proc) = proc {
            proc.cancel().await;
        }
    }

    /// Signs out of the isolated ACP profile and clears usage tokens.
    pub async fn logout(&self) -> Result<()> {
        let _prompt_guard = self.prompt_lock.lock().await;
        let _switch_guard = self.switch_lock.lock().await;
        self.guard_no_active_turns("sign out of Antigravity")?;
        self.cancel_auth().await;
        let client_opt = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| std::sync::Arc::clone(&l.client));
        if let Some(client) = client_opt {
            let _ = client.logout(DEFAULT_REQUEST_TIMEOUT).await;
        }
        self.shutdown().await;
        let profile = self.profile();
        if tokio::fs::try_exists(&profile.token_path)
            .await
            .unwrap_or(false)
        {
            let _ = tokio::fs::remove_file(&profile.token_path).await;
        }
        profile.clear_usage_token();
        let cfg_after = {
            let mut cfg = self.auth_config.write().await;
            cfg.api_key.clear();
            cfg.clone()
        };
        self.sync_active_profile_auth(&cfg_after, false);
        self.clear_active_profile_usage();
        *self.latest_usage.write().await = None;
        let method = cfg_after.auth_method;
        self.auth_state.lock().await.flow = AuthFlowSnapshot {
            status: AuthProgressStatus::Idle,
            method,
            auth_url: None,
            redirect_kind: None,
            error: None,
        };
        Ok(())
    }

    /// Explicitly refreshes account quota limits via `agy usage --json`.
    pub async fn refresh_usage(&self) -> Result<AntigravityUsageReport> {
        let runtime = self.resolve_runtime().await?;
        let auth = self.auth_config.read().await.clone();
        let profile = self.profile();
        let report =
            probe_usage(&runtime, &profile, auth.auth_method, &self.config.extra_env).await;
        *self.latest_usage.write().await = Some(report.clone());
        self.record_active_profile_usage(&report);
        self.shared
            .emit(super::types::AcpManagerEvent::UsageUpdated {
                profile_id: self.active_profile_id(),
                report: report.clone(),
            });
        Ok(report)
    }
}
