
#[async_trait]
impl ExternalAgentDriver for GenericAcpDriver {
    fn id(&self) -> &str {
        &self.descriptor.id
    }

    fn provider_id(&self) -> &str {
        &self.descriptor.provider_id
    }

    fn descriptor(&self) -> &ExternalAgentDescriptor {
        &self.descriptor
    }

    fn provider_info(&self) -> ProviderInfo {
        ProviderInfo {
            id: self.descriptor.provider_id.clone(),
            canonical: self.canonical_vendor_slug(),
            name: self.descriptor.display_name.clone(),
            activation: Activation::Auto,
            package: self.descriptor.provider_id.clone(),
            compatibility: None,
            settings: None,
            headers: None,
            body: None,
            env: Vec::new(),
        }
    }

    fn models(&self) -> Vec<ModelInfo> {
        self.discovered_models
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    fn has_signed_in_profile(&self) -> bool {
        self.verified_ready.load(Ordering::Acquire)
    }

    fn runtime_label(&self) -> &str {
        &self.descriptor.display_name
    }

    fn resolve_catalog_model(
        &self,
        base_catalog: &Catalog,
        reference: &str,
    ) -> Option<ResolvedModel> {
        resolve_provider_catalog_model(
            base_catalog,
            self.provider_info(),
            &self.models(),
            reference,
        )
    }

    fn fallback_resolved_model(&self, reference: &str) -> Option<ResolvedModel> {
        let trimmed = reference.trim();
        let suffix = trimmed
            .strip_prefix(self.provider_id())
            .and_then(|rest| rest.strip_prefix('/'))?;
        let (clean_id, variant) = normalize_provider_model_id(self.provider_id(), suffix);
        if clean_id.is_empty() {
            return None;
        }
        Some(provider_fallback_resolved_model(
            self.provider_info(),
            clean_id,
            variant,
        ))
    }

    fn mcp_bridge_attached(&self) -> bool {
        self.current_mcp_bridge()
            .is_some_and(|target| target.bridge_file.is_some() || target.server_url.is_some())
    }

    fn set_mcp_bridge(&self, target: Option<AcpMcpBridgeTarget>) {
        *self
            .mcp_bridge
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = target;
    }

    fn subscribe(&self) -> broadcast::Receiver<AcpManagerEvent> {
        self.shared.events_tx.subscribe()
    }

    async fn reemit_pending(&self, session_id: Option<&str>) -> usize {
        self.shared.reemit_pending_snapshots(session_id).await
    }

    async fn status(&self) -> ExternalAgentStatus {
        let cached = self
            .cached_binary
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        let managed_now = self
            .config
            .lifecycle
            .as_ref()
            .is_some_and(|lc| lc.has_managed_install(&self.descriptor.id));
        let resolved = match cached {
            Some(entry)
                if entry.program.is_file()
                    && (entry.source == RuntimeSource::Configured
                        || (entry.source == RuntimeSource::Managed) == managed_now) =>
            {
                Some(entry)
            }
            _ => self.resolve_binary().await,
        };
        let Some(binary) = resolved else {
            return ExternalAgentStatus::not_installed(self.descriptor.clone());
        };

        let min_version = self
            .descriptor
            .min_version
            .as_deref()
            .and_then(RuntimeVersion::parse);
        let is_live = self
            .live
            .lock()
            .await
            .as_ref()
            .is_some_and(|l| !l.client.is_closed());
        let signed_in = is_live && self.verified_ready.load(Ordering::Acquire);

        let (availability, message) = match (binary.parsed_version, min_version) {
            (Some(found), Some(min)) if found < min => (
                ExternalAgentAvailability::TooOld,
                Some(format!(
                    "Found version {found}; version {min} or newer is required."
                )),
            ),
            _ if signed_in => (ExternalAgentAvailability::Ready, None),
            _ if self.descriptor.protocol != ExternalAgentProtocol::AcpV1 => (
                ExternalAgentAvailability::Unavailable,
                Some(format!(
                    "`{}` uses {:?}; an ACP v1 adapter is required for in-process driving.",
                    self.descriptor.id, self.descriptor.protocol
                )),
            ),
            _ => (
                ExternalAgentAvailability::AuthRequired,
                self.descriptor.login_command.as_ref().map(|cmd| {
                    format!(
                        "Binary detected; sign in via `{cmd}` to authenticate with the vendor CLI."
                    )
                }),
            ),
        };

        ExternalAgentStatus {
            descriptor: self.descriptor.clone(),
            availability,
            installed: true,
            binary_path: Some(binary.program.display().to_string()),
            installed_version: binary.version_string,
            signed_in,
            active_profile_id: None,
            profile_count: 0,
            can_install: false,
            can_uninstall: false,
            managed_install: binary.source == RuntimeSource::Managed,
            can_manage_profiles: false,
            can_refresh_usage: false,
            message,
            install: None,
            auth_flow: None,
            usage: None,
            profiles: Vec::new(),
        }
    }

    async fn list_sessions(&self, cwd: Option<&Path>) -> Result<Vec<AcpSessionSummary>> {
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client));
        let local = self.shared.sessions.read().await;
        if let Some(client) = client
            && client.capabilities().can_list_sessions()
        {
            let entries = client
                .list_sessions(cwd, None, DEFAULT_REQUEST_TIMEOUT)
                .await?
                .sessions;
            return Ok(entries
                .into_iter()
                .map(|entry| {
                    if let Some(existing) = local.get(&entry.session_id) {
                        existing.summary(&entry.session_id)
                    } else {
                        AcpSessionSummary {
                            session_id: entry.session_id,
                            cwd: PathBuf::from(entry.cwd),
                            mode_id: "default".to_owned(),
                            config_options: Vec::new(),
                            broken: false,
                            system_prompt_appended: false,
                        }
                    }
                })
                .collect());
        }
        Ok(local
            .iter()
            .filter(|(_, entry)| cwd.is_none_or(|dir| entry.cwd == dir))
            .map(|(id, entry)| entry.summary(id))
            .collect())
    }

    async fn new_session(
        &self,
        cwd: &Path,
        mode_id: Option<&str>,
        system_append: Option<&str>,
        policy: AcpSessionPolicy,
    ) -> Result<AcpSessionSummary> {
        let abs_cwd = tokio::fs::canonicalize(cwd)
            .await
            .unwrap_or_else(|_| cwd.to_path_buf());
        let client = self.ensure_connected(&abs_cwd).await?;
        let mcp_servers = self.build_session_mcp_servers(&abs_cwd, &policy);
        let attached_mcp_servers = extract_mcp_server_names(&mcp_servers);
        let normalized_append = system_append
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned);
        let resp = client
            .new_session_with_meta(&abs_cwd, mcp_servers, None, self.config.connect_timeout)
            .await
            .inspect_err(|err| {
                if let AcpError::Agent { code, message, .. } = err
                    && is_sign_in_required_rpc(*code, message)
                {
                    self.verified_ready.store(false, Ordering::Release);
                }
            })?;
        let requested_mode = mode_id.unwrap_or("default");
        let wire_mode = wire_session_mode(requested_mode);
        let _ = client
            .set_mode(&resp.session_id, wire_mode, DEFAULT_REQUEST_TIMEOUT)
            .await;

        let config_options = extract_config_options(resp.config_options.as_ref());
        self.record_discovered_config_options(&config_options);
        self.verified_ready.store(true, Ordering::Release);

        let entry = SessionEntry {
            cwd: abs_cwd,
            mode_id: requested_mode.to_owned(),
            system_prompt_append: normalized_append,
            config_options,
            broken: false,
            policy,
            system_prompt_appended: false,
            attached_mcp_servers,
        };
        let summary = entry.summary(&resp.session_id);
        self.shared
            .sessions
            .write()
            .await
            .insert(resp.session_id, entry);
        Ok(summary)
    }

    async fn prepare_chat_session(
        &self,
        req: &PrepareExternalSessionRequest,
    ) -> Result<(AcpSessionSummary, bool)> {
        let abs_cwd = tokio::fs::canonicalize(&req.cwd)
            .await
            .unwrap_or_else(|_| req.cwd.clone());
        let normalized_append = req
            .system_append
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty());
        let client = self.ensure_connected(&abs_cwd).await?;

        let existing_summary = if let Some(sid) = req
            .existing_session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let entry_opt = self.shared.sessions.read().await.get(sid).cloned();
            if let Some(entry) = entry_opt {
                let policy_matches = entry.system_prompt_append.as_deref() == normalized_append
                    && entry.policy == req.policy;
                if !entry.broken && entry.cwd == abs_cwd && policy_matches {
                    Some(entry.summary(sid))
                } else {
                    let _ = self.close_session(sid).await;
                    None
                }
            } else {
                None
            }
        } else {
            None
        };

        let (mut summary, created_fresh) = if let Some(found) = existing_summary {
            (found, false)
        } else {
            (
                self.new_session(
                    &abs_cwd,
                    req.session_mode.as_deref(),
                    normalized_append,
                    req.policy.clone(),
                )
                .await?,
                true,
            )
        };

        self.record_discovered_config_options(&summary.config_options);

        let (clean_id, inline_var) = normalize_provider_model_id(self.provider_id(), &req.model_id);
        let effective_variant = req
            .variant
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .or(inline_var);
        let changes = select_provider_model_configs(
            self.provider_id(),
            &summary.config_options,
            clean_id,
            effective_variant,
        );
        if changes.is_empty() {
            if !clean_id.is_empty()
                && let Err(err) = client
                    .set_model(&summary.session_id, clean_id, DEFAULT_REQUEST_TIMEOUT)
                    .await
            {
                tracing::debug!(
                    error = %err,
                    provider = %self.provider_id(),
                    model = %clean_id,
                    "session/set_model skipped"
                );
            }
        } else {
            for (config_id, value) in changes {
                match self
                    .set_session_config(&summary.session_id, &config_id, &value)
                    .await
                {
                    Ok(updated) => summary = updated,
                    Err(err) => {
                        tracing::warn!(
                            error = %err,
                            provider = %self.provider_id(),
                            session_id = %summary.session_id,
                            config_id = %config_id,
                            value = %value,
                            "failed to apply ACP session config option"
                        );
                    }
                }
            }
            self.record_discovered_config_options(&summary.config_options);
        }

        Ok((summary, created_fresh))
    }

    async fn send_prompt(
        &self,
        session_id: &str,
        text: &str,
        attachments: &[PromptAttachment],
    ) -> Result<AcpPromptOutcome> {
        let _prompt_guard = if self.config.serialize_prompts {
            Some(self.prompt_lock.lock().await)
        } else {
            None
        };

        let entry = self
            .shared
            .sessions
            .read()
            .await
            .get(session_id)
            .cloned()
            .ok_or_else(|| {
                AcpError::InvalidParams(format!("unknown ACP session '{session_id}'"))
            })?;
        let client = self.ensure_connected(&entry.cwd).await?;
        self.shared
            .read_repair
            .lock()
            .await
            .reset_session(session_id);
        self.shared
            .plan_normalizer
            .lock()
            .await
            .reset_session(session_id);

        let blocks = prepare_prompt_blocks(client.capabilities(), text, attachments)?;
        let active_count = self.shared.enter_active_turn(session_id);
        let active_turn_guard = ActiveTurnGuard::new(&self.shared, session_id.to_owned());
        if active_count == 1 {
            self.shared.clear_pending_for_session(session_id).await;
        }
        let prompt_result = client
            .prompt_with_idle_timeout(session_id, blocks, self.config.prompt_idle_timeout, || {
                self.shared.has_pending_for_session(session_id)
            })
            .await;
        self.pump.flush(self.config.connect_timeout).await;
        drop(active_turn_guard);

        let resp = match prompt_result {
            Ok(resp) => resp,
            Err(err) => return self.handle_prompt_error(session_id, err).await,
        };

        self.verified_ready.store(true, Ordering::Release);
        self.shared.emit(AcpManagerEvent::TurnCompleted {
            session_id: session_id.to_owned(),
            stop_reason: resp.stop_reason.clone(),
        });
        Ok(AcpPromptOutcome {
            session_id: session_id.to_owned(),
            stop_reason: resp.stop_reason,
            recovered_from_broken: false,
            failure: None,
            rotated_to_profile: None,
        })
    }

    async fn cancel_prompt(&self, session_id: &str) -> Result<()> {
        self.shared.clear_pending_for_session(session_id).await;
        let client = self
            .live
            .lock()
            .await
            .as_ref()
            .map(|l| Arc::clone(&l.client))
            .ok_or(AcpError::Closed)?;
        client.cancel(session_id).await?;
        let _ = client
            .connection()
            .wait_for_session_idle(session_id, CANCEL_SETTLE_TIMEOUT)
            .await;
        Ok(())
    }

    async fn close_session(&self, session_id: &str) -> Result<()> {
        self.close_session_inner(session_id).await
    }

    async fn set_session_config(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<AcpSessionSummary> {
        self.set_session_config_inner(session_id, config_id, value).await
    }

    async fn set_session_mode(&self, session_id: &str, mode_id: &str) -> Result<AcpSessionSummary> {
        self.set_session_mode_inner(session_id, mode_id).await
    }

    async fn reply_permission(&self, request_id: &str, option_id: Option<&str>) -> Result<()> {
        self.reply_permission_inner(request_id, option_id).await
    }

    async fn reply_question(
        &self,
        request_id: &str,
        answers: Option<BTreeMap<String, Vec<String>>>,
    ) -> Result<()> {
        self.reply_question_inner(request_id, answers).await
    }

    async fn shutdown(&self) {
        self.shutdown_inner().await;
    }
}
