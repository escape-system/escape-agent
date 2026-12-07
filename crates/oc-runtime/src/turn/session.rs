use std::collections::BTreeSet;
use std::sync::Arc;

use oc_config::Effect as ConfigEffect;
use oc_config::PermissionRule;
use oc_llm::ToolDef;
use oc_tools::ToolRegistry;
use oc_types::{Effect as WireEffect, ModelRef, SessionInfo};
use serde_json::Value;

use crate::expectation::{self};
use crate::instructions::InstructionSet;
use crate::prompt::{self};
use crate::runtime::{ActorHandle, Runtime, RuntimeError};

use super::permissions::tool_action;
use super::types::{
    ResolvedTurn, SessionInstructionsUpdated, apply_model_body_overlay,
    parse_agent_request_overrides, parse_tool_output_limits,
};

const DEFAULT_STEPS: u64 = 50;

pub(super) enum CredentialPoolStatus {
    Ready(Vec<oc_llm::PoolKey>),
    AllCooling {
        kind: oc_llm::FailureKind,
        retry_after_ms: u64,
    },
    Empty,
}

impl Runtime {
    /// Distinguish a provider with zero configured credentials (`Empty`, e.g.
    /// keyless local endpoints or fake test clients) from a provider whose
    /// configured keys all happen to be cooling down (`AllCooling`), so
    /// callers never fall back to sending an unauthenticated request when
    /// credentials exist.
    ///
    /// Store failures are logged and treated as "no stored key"; the client
    /// additionally falls back to the provider's environment variables. Key
    /// material never leaves [`oc_llm::PoolKey`].
    pub(super) async fn credential_pool_status_for(
        &self,
        provider: &str,
        preferred_credential_id: Option<&str>,
        now_ms: i64,
    ) -> CredentialPoolStatus {
        let mut keys: Vec<oc_llm::PoolKey> = Vec::new();
        match self.inner.config.store.credential_pool(provider).await {
            Ok(rows) => {
                for row in rows {
                    if let Some(entry) = pool_key_from_row(provider, row) {
                        keys.push(entry);
                    }
                }
            }
            Err(error) => {
                tracing::warn!(%error, provider, "could not read the stored credential pool");
            }
        }

        // The environment key is a credential too, just without a stored row:
        // it gets `credential_id: None` and its own cooldown slot. It is only
        // appended when it carries material no stored row already provides, so
        // a rotation never retries the same secret under a second identity.
        if let Some(key) = self.env_credential_key(provider)
            && !keys.iter().any(|entry| entry.secret() == key)
        {
            keys.push(oc_llm::PoolKey::new(None, key));
        }

        if keys.is_empty() {
            return CredentialPoolStatus::Empty;
        }

        let candidate_ids: Vec<Option<String>> = keys
            .iter()
            .map(|entry| entry.credential_id.clone())
            .collect();
        let mut ordered = self.key_pool().select(provider, keys, now_ms);
        if ordered.is_empty() {
            let entries = self.key_pool().entries(now_ms);
            let soonest = entries
                .into_iter()
                .filter(|entry| {
                    entry.provider.eq_ignore_ascii_case(provider)
                        && candidate_ids
                            .iter()
                            .any(|cid| cid.as_deref() == entry.credential_id.as_deref())
                })
                .min_by_key(|entry| entry.until_ms);
            let (kind, retry_after_ms) = match soonest {
                Some(entry) => (
                    entry.kind,
                    u64::try_from(entry.until_ms.saturating_sub(now_ms).max(1_000))
                        .unwrap_or(1_000),
                ),
                None => (oc_llm::FailureKind::RateLimit, 1_000),
            };
            return CredentialPoolStatus::AllCooling {
                kind,
                retry_after_ms,
            };
        }

        let Some(pref) = preferred_credential_id
            .map(str::trim)
            .filter(|id| !id.is_empty())
        else {
            return CredentialPoolStatus::Ready(ordered);
        };
        let pos = if pref == "env" {
            ordered
                .iter()
                .position(|entry| entry.credential_id.is_none())
        } else {
            ordered
                .iter()
                .position(|entry| entry.credential_id.as_deref() == Some(pref))
        };
        if let Some(idx) = pos
            && idx > 0
        {
            let chosen = ordered.remove(idx);
            ordered.insert(0, chosen);
        }
        CredentialPoolStatus::Ready(ordered)
    }

    /// The provider's environment credential, resolved through the catalog's
    /// `env` list exactly like [`oc_llm::ResolvedModel::api_key_from_env`].
    fn env_credential_key(&self, provider: &str) -> Option<String> {
        self.inner
            .config
            .catalog
            .provider(provider)?
            .env
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
    }
}

fn normalize_key_token(value: &str) -> String {
    value
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn match_credential_key(
    provider: &str,
    raw: &str,
    rows: &[oc_store::CredentialRow],
    has_env: bool,
) -> Result<Option<String>, String> {
    if raw.eq_ignore_ascii_case("env") {
        return if has_env {
            Ok(Some("env".to_owned()))
        } else {
            Err(format!(
                "InvalidKeyError: provider `{provider}` has no environment key set"
            ))
        };
    }
    if let Some(exact) = rows.iter().find(|r| r.id == raw) {
        return Ok(Some(exact.id.clone()));
    }
    let exact_labels: Vec<&oc_store::CredentialRow> = rows
        .iter()
        .filter(|r| {
            let trimmed = r.label.trim();
            !trimmed.is_empty() && trimmed.eq_ignore_ascii_case(raw)
        })
        .collect();
    if exact_labels.len() == 1 {
        return Ok(Some(exact_labels[0].id.clone()));
    }
    if exact_labels.len() > 1 {
        let ids: Vec<&str> = exact_labels.iter().map(|r| r.id.as_str()).collect();
        return Err(format!(
            "AmbiguousKeyError: multiple credentials for `{provider}` match label `{raw}` ({}); pass the credentialID instead",
            ids.join(", ")
        ));
    }
    let raw_norm = normalize_key_token(raw);
    if !raw_norm.is_empty() {
        let norm_labels: Vec<&oc_store::CredentialRow> = rows
            .iter()
            .filter(|r| {
                let label_norm = normalize_key_token(&r.label);
                !label_norm.is_empty() && label_norm == raw_norm
            })
            .collect();
        if norm_labels.len() == 1 {
            return Ok(Some(norm_labels[0].id.clone()));
        }
        if norm_labels.len() > 1 {
            let ids: Vec<&str> = norm_labels.iter().map(|r| r.id.as_str()).collect();
            return Err(format!(
                "AmbiguousKeyError: multiple credentials for `{provider}` match label `{raw}` ({}); pass the credentialID instead",
                ids.join(", ")
            ));
        }
    }
    let is_default_alias = matches!(
        raw_norm.as_str(),
        "default" | "primary" | "active" | "inherit" | "parent" | "none" | "null"
    ) || (!raw_norm.is_empty() && raw_norm == normalize_key_token(provider));
    if is_default_alias && (!rows.is_empty() || has_env) {
        return Ok(None);
    }
    let mut available: Vec<String> = rows
        .iter()
        .map(|r| {
            let trimmed = r.label.trim();
            if trimmed.is_empty() {
                r.id.clone()
            } else {
                format!("{} ({trimmed})", r.id)
            }
        })
        .collect();
    if has_env {
        available.push("env".to_owned());
    }
    Err(format!(
        "InvalidKeyError: unknown key `{raw}` for provider `{provider}`; available: [{}]",
        available.join(", ")
    ))
}

fn balanced_healthy_key(
    key_pool: &oc_llm::KeyPool,
    provider: &str,
    rows: &[oc_store::CredentialRow],
    has_env: bool,
    now_ms: i64,
) -> Option<String> {
    let mut candidates: Vec<Option<String>> = rows.iter().map(|r| Some(r.id.clone())).collect();
    if has_env {
        candidates.push(None);
    }
    key_pool
        .pick_balanced_credential(provider, &candidates, now_ms)
        .map(|picked| picked.unwrap_or_else(|| "env".to_owned()))
}

fn usable_credential_row(
    provider: &str,
    row: &oc_store::CredentialRow,
    has_transport_hook: bool,
) -> bool {
    // Consumer Antigravity OAuth tokens must never be sent as direct Gemini
    // Developer API keys when Antigravity OAuth attachment is disabled.
    has_transport_hook
        || !provider.eq_ignore_ascii_case("google")
        || row.value.get("type").and_then(Value::as_str) != Some("oauth")
}

impl Runtime {
    /// Resolve a child spawn's credential selection from an explicit `key`
    /// argument (credential id, label, normalized label, `"auto"`/`"rotate"`,
    /// provider alias, or `"env"`), or automatically balance healthy non-cooling
    /// keys across parallel spawns when no sticky healthy parent key applies.
    pub(crate) async fn resolve_spawn_credential(
        &self,
        provider: &str,
        requested_key: Option<&str>,
        parent_model: Option<&ModelRef>,
        inherit_parent: bool,
    ) -> Result<Option<String>, String> {
        let now_ms = oc_types::now_millis();
        let has_hook = self.inner.config.client.hook().is_some();
        let raw_rows = self
            .inner
            .config
            .store
            .credential_pool(provider)
            .await
            .unwrap_or_default();
        let pool_rows: Vec<oc_store::CredentialRow> = raw_rows
            .iter()
            .filter(|row| usable_credential_row(provider, row, has_hook))
            .cloned()
            .collect();
        let has_env = self.env_credential_key(provider).is_some();

        if pool_rows.is_empty() && !has_env && !raw_rows.is_empty() {
            let has_provider_config = self
                .inner
                .config
                .config
                .merged()
                .get("providers")
                .and_then(Value::as_object)
                .is_some_and(|p| p.contains_key(provider));
            if !has_provider_config {
                return Err(format!(
                    "NoUsableCredentialError: provider `{provider}` has no usable active API credential (consumer OAuth is disabled without Antigravity attachment); choose another connected provider or configure an API key"
                ));
            }
        }

        if let Some(raw) = requested_key.map(str::trim).filter(|s| !s.is_empty()) {
            let norm = normalize_key_token(raw);
            if matches!(norm.as_str(), "auto" | "rotate" | "pool" | "balanced") {
                if !pool_rows.is_empty() || has_env {
                    let picked = balanced_healthy_key(
                        self.key_pool(),
                        provider,
                        &pool_rows,
                        has_env,
                        now_ms,
                    )
                    .ok_or_else(|| {
                        format!(
                            "KeyCooldownError: all credentials for provider `{provider}` are currently cooling down; pick a different provider or retry later"
                        )
                    })?;
                    return Ok(Some(picked));
                }
                return Ok(None);
            }
            if let Some(matched) = match_credential_key(provider, raw, &pool_rows, has_env)? {
                return Ok(Some(matched));
            }
        }

        if inherit_parent
            && let Some(pm) = parent_model
            && pm.provider_id == provider
            && let Some(cid) = pm.credential_id.as_deref().filter(|s| !s.is_empty())
        {
            let pool_id = (cid != "env").then_some(cid);
            if !self.key_pool().is_cooling(provider, pool_id, now_ms) {
                return Ok(Some(cid.to_owned()));
            }
            if let Some(alt) =
                balanced_healthy_key(self.key_pool(), provider, &pool_rows, has_env, now_ms)
            {
                return Ok(Some(alt));
            }
            return Err(format!(
                "KeyCooldownError: all credentials for provider `{provider}` are currently cooling down; pick a different provider or retry later"
            ));
        }

        let total_candidates = pool_rows.len() + usize::from(has_env);
        if total_candidates > 0 {
            let picked =
                balanced_healthy_key(self.key_pool(), provider, &pool_rows, has_env, now_ms)
                    .ok_or_else(|| {
                        format!(
                            "KeyCooldownError: all credentials for provider `{provider}` are currently cooling down; pick a different provider or retry later"
                        )
                    })?;
            return Ok(Some(picked));
        }
        Ok(None)
    }

    pub(super) fn all_cooling_llm_error(
        provider: &str,
        kind: oc_llm::FailureKind,
        retry_after_ms: u64,
    ) -> oc_llm::LlmError {
        let secs = retry_after_ms.div_ceil(1_000).max(1);
        oc_llm::LlmError::Failure {
            kind,
            message: format!(
                "provider failure ({}): all configured credentials for `{provider}` are currently cooling down (retry in {secs}s)",
                kind.as_str()
            ),
        }
    }

    /// Resolve the turn's agent id and its config entry.
    ///
    /// A stored session may carry a pre-rename agent id (`build`, `plan`,
    /// `reviewer`); resolving it through [`oc_config::normalize_agent_id`] keeps
    /// a legacy row working instead of failing with `AgentNotFound`.
    fn resolve_agent(&self, info: &SessionInfo) -> Result<(String, Value), RuntimeError> {
        let config = &self.inner.config;
        let agent_id = info.agent.as_deref().map_or_else(
            || config.config.default_agent().to_owned(),
            |id| oc_config::normalize_agent_id(id).to_owned(),
        );
        let agent = config
            .config
            .agent(&agent_id)
            .ok_or_else(|| RuntimeError::AgentNotFound(agent_id.clone()))?;
        Ok((agent_id, agent))
    }

    pub(super) fn resolve_turn(
        &self,
        info: &SessionInfo,
        directory: &str,
    ) -> Result<ResolvedTurn, RuntimeError> {
        let config = &self.inner.config;
        let (agent_id, agent) = self.resolve_agent(info)?;

        let mut model_ref = info
            .model
            .clone()
            .or_else(|| agent.get("model").and_then(prompt::model_ref))
            .or_else(|| {
                config
                    .config
                    .model()
                    .and_then(|model| prompt::model_ref(&Value::String(model)))
            })
            .or_else(|| {
                config
                    .catalog
                    .models()
                    .into_iter()
                    .next()
                    .map(|model| ModelRef {
                        id: model.id,
                        provider_id: model.provider_id,
                        variant: None,
                        credential_id: None,
                    })
            })
            .ok_or_else(|| RuntimeError::ModelUnavailable("no model configured".to_owned()))?;
        model_ref.variant = model_ref
            .variant
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
            .map(str::to_owned);
        let mut resolved = config
            .client
            .resolve_model(&config.catalog.current(), &model_ref.to_reference())?;
        let agent_request = parse_agent_request_overrides(&agent);
        apply_model_body_overlay(&mut resolved, &agent_request.body);
        let tool_output = parse_tool_output_limits(config.config.merged());
        let context_window = resolved.model.limit.context;
        let session_rules = session_rules(info);
        let (registry, tools, tool_names) =
            self.build_session_tools(info, &agent_id, &session_rules);

        let agent_system = agent
            .get("system")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let max_steps = agent
            .get("steps")
            .and_then(Value::as_u64)
            .unwrap_or(DEFAULT_STEPS)
            .max(1);
        let max_steps = usize::try_from(max_steps).unwrap_or(usize::MAX);

        Ok(ResolvedTurn {
            info: info.clone(),
            directory: directory.to_owned(),
            agent_id,
            model_ref,
            model: resolved,
            agent_system,
            agent_request,
            tool_output,
            tool_names,
            registry,
            system: Vec::new(),
            tools,
            epoch_supplement: None,
            max_steps,
            session_rules,
            context_window,
        })
    }

    fn build_session_tools(
        &self,
        info: &SessionInfo,
        agent_id: &str,
        session_rules: &[PermissionRule],
    ) -> (Arc<ToolRegistry>, Vec<ToolDef>, Vec<String>) {
        let mut merged = ToolRegistry::new();
        merged.extend(&self.inner.config.tools);
        for tool in self.provider_tools(info, agent_id) {
            merged.register(tool);
        }
        merged.extend(&crate::subagent::SubagentTools::new(self.clone()).registry());
        merged.extend(&crate::goal::GoalTools::new(self.clone()).registry());
        merged.extend(&crate::context_box::BoxTools::new(self.clone()).registry());
        merged.extend(&crate::skill::SkillTools::new(self.clone()).registry());
        // Read-only credential health (`docs/27-key-pool.md`): the tool owns
        // no state, `turn/tools/run.rs` binds the runtime as its source.
        merged.register(Arc::new(oc_tools::KeyHealthTool));
        // LaneTools replaces the built-in `shell` with the lane-aware one.
        merged.extend(&crate::lane::LaneTools::new(self.clone()).registry());
        let registry = Arc::new(merged);

        let mut tools = Vec::new();
        let mut tool_names = Vec::new();
        for definition in registry.definitions() {
            let action = tool_action(&definition.name);
            if self.effect(agent_id, session_rules, action, "*") == ConfigEffect::Deny {
                continue;
            }
            let mut schema = definition.parameters;
            expectation::inject(&mut schema);
            tool_names.push(definition.name.clone());
            tools.push(ToolDef::new(
                definition.name,
                definition.description,
                schema,
            ));
        }
        (registry, tools, tool_names)
    }

    /// Re-run [`Self::refresh_instructions`] mid-turn when a step or compaction
    /// mutates boxes or goals, so `turn.system` and `turn.epoch_supplement`
    /// never re-send deleted/stale entries on subsequent steps of the same turn.
    pub(super) async fn refresh_turn_instructions(
        &self,
        session: &str,
        turn: &mut ResolvedTurn,
    ) -> Result<(), RuntimeError> {
        let handle = self
            .inner
            .actors
            .lock()
            .expect("actors")
            .get(session)
            .cloned();
        if let Some(handle) = handle {
            let info = turn.info.clone();
            self.refresh_instructions(session, turn, &info, &handle)
                .await?;
        }
        Ok(())
    }

    /// Resolve the cache-stable instruction prefix and publish a delta when it
    /// changed. Runs at turn admission and after mid-turn box/goal mutations.
    #[allow(clippy::too_many_lines)] // One assembly pass: boxes, project boxes, goal and pinned prefix.
    pub(super) async fn refresh_instructions(
        &self,
        session: &str,
        turn: &mut ResolvedTurn,
        info: &SessionInfo,
        handle: &Arc<ActorHandle>,
    ) -> Result<(), RuntimeError> {
        let node = self.inner.config.store.session_node(session).await?;
        let depth = node.as_ref().map_or(0, |node| node.depth);
        let root = node
            .as_ref()
            .map_or_else(|| session.to_owned(), |node| node.root_id.clone());
        let goal_value = self.inner.config.store.get_goal(&root).await?;
        let fresh_epoch = handle
            .instructions
            .lock()
            .expect("instruction set")
            .is_none();
        let goal = goal_value
            .as_ref()
            .map(crate::goal_store::snapshot)
            .filter(|snapshot| !fresh_epoch || !snapshot.status.is_terminal());
        let mut box_rows = self
            .inner
            .config
            .store
            .list_boxes(oc_store::BoxQuery {
                root_id: root.clone(),
                session_id: Some(session.to_owned()),
                limit: crate::context_box::BOX_INDEX_QUERY_MAX,
                ..oc_store::BoxQuery::default()
            })
            .await
            .map_or_else(
                |error| {
                    tracing::warn!(
                        session = %session,
                        error = %error,
                        "could not read context boxes for the prompt index"
                    );
                    Vec::new()
                },
                |page| page.items,
            );
        box_rows.retain(|item| {
            let key = item.get("key").and_then(Value::as_str).unwrap_or_default();
            self.effect(&turn.agent_id, &turn.session_rules, "box:read", key) != ConfigEffect::Deny
        });

        let project_box_rows = if depth == 0 {
            let mut rows = self
                .project_box_index_rows(info.project_id.as_ref())
                .await
                .unwrap_or_else(|error| {
                    tracing::warn!(
                        session = %session,
                        error = %error.message,
                        "could not read project boxes for the prompt index"
                    );
                    Vec::new()
                });
            rows.retain(|item| {
                let key = item.get("key").and_then(Value::as_str).unwrap_or_default();
                self.effect(&turn.agent_id, &turn.session_rules, "box:read", key)
                    != ConfigEffect::Deny
            });
            Some(rows)
        } else {
            None
        };

        let live_project_keys: BTreeSet<String> = if depth == 0 {
            let keys = self
                .inner
                .config
                .store
                .project_box_keys(info.project_id.as_ref())
                .await
                .unwrap_or_default();
            keys.into_iter()
                .filter(|key| {
                    self.effect(&turn.agent_id, &turn.session_rules, "box:read", key)
                        != ConfigEffect::Deny
                })
                .collect()
        } else {
            BTreeSet::new()
        };

        let assembly = prompt::assemble_instructions(&prompt::InstructionContext {
            config: &self.inner.config.config,
            agent_id: &turn.agent_id,
            project_id: info.project_id.as_ref(),
            session_id: session,
            root_id: &root,
            depth,
            directory: &turn.directory,
            goal: goal.as_ref(),
            boxes: Some(&box_rows),
            project_boxes: project_box_rows.as_deref(),
        })
        .await;

        let (initial, delta, has_project_boxes, supplement) = {
            let mut guard = handle.instructions.lock().expect("instruction set");
            if let Some(set) = guard.as_mut() {
                let pin_project =
                    set.project_box_pin_holds_with_live_keys(&assembly.sources, &live_project_keys);
                let supplement = set.epoch_supplement(&assembly.sources);
                let stabilized = set.stabilize_epoch_sources_with(&assembly.sources, pin_project);
                let delta = set.commit(&stabilized);
                let has_project_boxes = set.source("oc/project-boxes").is_some();
                (
                    set.initial().to_owned(),
                    Some(delta),
                    has_project_boxes,
                    supplement,
                )
            } else {
                let set = InstructionSet::new(&assembly.sources);
                let initial = set.initial().to_owned();
                let has_project_boxes = set.source("oc/project-boxes").is_some();
                *guard = Some(set);
                (initial, None, has_project_boxes, None)
            }
        };
        if let Some(delta) = delta
            && !delta.delta.is_empty()
        {
            self.emit(
                session,
                &turn.directory,
                SessionInstructionsUpdated {
                    session_id: session.to_owned(),
                    delta: delta.delta,
                    text: delta.text,
                },
            )
            .await?;
        }

        turn.epoch_supplement = supplement;
        let subagent_mode = crate::subagent::session_subagent_mode(self, session).await;
        let is_primary_root = depth == 0
            && node
                .as_ref()
                .is_none_or(|n| n.role == "primary" && n.peer_id.is_none());
        if subagent_mode.as_deref() == Some("complex") && is_primary_root {
            turn.tools
                .retain(|tool| !is_complex_root_restricted_tool(&tool.name));
            turn.tool_names
                .retain(|name| !is_complex_root_restricted_tool(name));
        }
        turn.system = prompt::system_prefix(
            turn.agent_system.as_deref(),
            &turn.tool_names,
            &turn.directory,
            has_project_boxes,
            &initial,
        );
        if let Some(mode_block) =
            subagent_mode_instructions(subagent_mode.as_deref(), depth, is_primary_root)
        {
            turn.system.push(mode_block);
        }
        if let Some(coord_block) = team_role_instructions(node.as_ref(), info) {
            turn.system.push(coord_block);
        }
        // `<key-health>` is appended only while a key is cooling down, so a
        // healthy pool leaves the cached prefix untouched
        // (`docs/27-key-pool.md`).
        if let Some(key_health) = crate::key_health::key_health_block(self).await {
            turn.system.push(key_health);
        }
        Ok(())
    }

    /// Evaluate one resource for a stored session exactly like dispatch-time
    /// authorization does: the agent's composed rules first, then the
    /// session's own rows (last match wins).
    ///
    /// Tools that must enforce a per-resource rule *inside* one call (the
    /// `box_list` per-key `box:read` filter) use this instead of duplicating
    /// the evaluation order.
    pub(crate) fn stored_session_effect(
        &self,
        info: &SessionInfo,
        action: &str,
        resource: &str,
    ) -> ConfigEffect {
        let agent_id = info
            .agent
            .clone()
            .unwrap_or_else(|| self.inner.config.config.default_agent().to_owned());
        self.effect(&agent_id, &session_rules(info), action, resource)
    }

    pub(super) fn effect(
        &self,
        agent: &str,
        session_rules: &[PermissionRule],
        action: &str,
        resource: &str,
    ) -> ConfigEffect {
        let mut effect = self
            .inner
            .config
            .config
            .evaluate(Some(agent), action, resource);
        for rule in session_rules {
            if oc_config::wildcard_match(action, &rule.action)
                && oc_config::wildcard_match(resource, &rule.resource)
            {
                effect = rule.effect;
            }
        }
        effect
    }
}

/// Extract the usable secret from a stored credential's tagged value.
///
/// OAuth rows carry a token under `access`/`access_token` (the `key` field is a
/// last-resort compatibility read); plain API keys live under `key`. Empty
/// strings are treated as absent so a blank row never shadows a usable one.
pub(super) fn credential_value_key(value: &Value) -> Option<String> {
    let field = match value.get("type").and_then(Value::as_str) {
        Some("oauth") => value
            .get("access")
            .or_else(|| value.get("access_token"))
            .or_else(|| value.get("key")),
        _ => value
            .get("key")
            .or_else(|| value.get("access"))
            .or_else(|| value.get("access_token")),
    };
    field
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty())
        .map(str::to_owned)
}

pub(crate) fn is_complex_root_restricted_tool(name: &str) -> bool {
    matches!(
        name,
        "read" | "write" | "edit" | "patch" | "glob" | "grep" | "shell" | "lane"
    )
}

fn subagent_mode_instructions(
    mode: Option<&str>,
    depth: u32,
    is_primary_root: bool,
) -> Option<String> {
    match mode {
        Some("complex") if is_primary_root => Some(
            "[Subagent Mode: /complex — 3-Level Multi-Agent Orchestrator]\n\
             - Hierarchy depth limit: max_depth = 3 (Root = depth 0; Level 1 = depth 1; Level 2 = depth 2; Level 3 = depth 3).\n\
             - You are the Root Primary Orchestrator (depth = 0). Do NOT call direct file or shell tools (`read`, `write`, `edit`, `patch`, `glob`, `grep`, `shell`) yourself.\n\
             - Preferred pattern for multi-step or multi-worker requests: delegate cleanly to persistent coordinator `agent: \"organizer\"` (defaults to `role: \"coordinator\"`, placed as a `peerID` peer at your level; reuse its `sessionID` across waves if one already exists in your `roster`). State what you want achieved cleanly without calling `key_health` yourself; `organizer` inspects `key_health(include_models=true)`, selects selectable models & healthy keys, attaches worker subagents (`general`, `explore`, `ui`, `docs`, `builder`) onto your main session while managing retries/`roster`, and wakes you once with ONE consolidated synthesis.\n\
             - Once `organizer` (or background workers) is running, FINISH YOUR STEP cleanly so completion wakes you automatically — do NOT sit in repeated `roster` polling loops from root.\n\
             - For small single-focus tasks you may spawn a worker directly (`background: false` or up to 16 parallel calls in one step, using `builder` for build/test gates).\n\
             - Strict file ownership: Assign disjoint file paths to concurrent subagents. Never spawn a second writer for a file while an earlier writer is still `busy`.\n\
             - Context boxes (`box_write`) are for concise shared architecture specs, API contracts, and status notes — do NOT write full source code files into context boxes only to spawn subagents to copy them to disk."
                .to_owned(),
        ),
        Some("complex") => Some(format!(
            "[Subagent Mode: /complex — 3-Level Hierarchy (current depth = {depth}/3)]\n\
             - This session tree runs in `/complex` mode (`max_depth = 3`).\n\
             - {}Use `talk`, `roster(wait_seconds=..., wait_all=true)`, `session_write`, and `digest` quietly without polling loops.\n\
             - Respect strict file ownership: only modify files assigned to your task, and never spawn `sleep` polling subagents.",
            if depth < 3 {
                format!(
                    "You may spawn child subagents (up to depth 3; next child depth = {}) to parallelize subtasks. ",
                    depth + 1
                )
            } else {
                "You are at the leaf depth (depth 3/3); execute your assigned task directly using your tools. ".to_owned()
            }
        )),
        Some("basic") => Some(
            "[Subagent Mode: /basic — Single-Level Hierarchy]\n\
             - Hierarchy depth limit: max_depth = 1 (only root depth 0, or a peer coordinator attaching workers onto root, may spawn depth-1 workers; workers cannot spawn depth-2 children)."
                .to_owned(),
        ),
        _ => None,
    }
}

fn team_role_instructions(
    node: Option<&oc_store::SessionNodeRow>,
    info: &SessionInfo,
) -> Option<String> {
    if let Some(coord) = info
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("coordinatorID"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(format!(
            "[Team Coordinator: {coord}]\n\
             - You were dispatched by team coordinator `{coord}` onto the main session's tree.\n\
             - Route all progress updates, blocker questions, and escalations via `talk(to=\"{coord}\", ...)` and do NOT message the root session directly unless `{coord}` is unavailable."
        ));
    }
    let node = node?;
    if node.role == "coordinator"
        && let Some(logical_parent) = node.peer_id.as_deref().or(node.parent_id.as_deref())
    {
        let placement = if node.peer_id.is_some() {
            format!(
                "You are placed at the same level as main session `{logical_parent}` (`peerID: \"{logical_parent}\"`)"
            )
        } else {
            format!("Your parent session is `{logical_parent}`")
        };
        return Some(format!(
            "[Coordinator Placement]\n\
             - {placement}. Worker subagents you spawn (`general`, `explore`, `ui`, `docs`, `builder`) automatically attach onto `{logical_parent}` (`coordinatorID: \"{}\"`) while completion notifications, `roster` barriers, `digest`, and `talk` updates route back to you until you send one consolidated synthesis to `{logical_parent}`.",
            node.id
        ));
    }
    None
}

fn session_rules(info: &SessionInfo) -> Vec<PermissionRule> {
    info.permissions
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|rule| {
            let effect = match rule.effect {
                WireEffect::Allow => ConfigEffect::Allow,
                WireEffect::Deny => ConfigEffect::Deny,
                WireEffect::Ask => ConfigEffect::Ask,
            };
            PermissionRule::new(rule.action, rule.resource, effect)
        })
        .collect()
}

fn pool_key_from_row(provider: &str, row: oc_store::CredentialRow) -> Option<oc_llm::PoolKey> {
    if provider.eq_ignore_ascii_case("google")
        && row.value.get("type").and_then(Value::as_str) == Some("oauth")
    {
        // Consumer Antigravity OAuth tokens must never be sent
        // as `x-goog-api-key` to direct Gemini Developer API.
        return None;
    }
    let key = credential_value_key(&row.value)?;
    Some(oc_llm::PoolKey::new(Some(row.id), key))
}

#[cfg(test)]
mod tests {
    use super::pool_key_from_row;
    use serde_json::json;

    #[test]
    fn google_credential_pool_skips_consumer_oauth_rows_and_keeps_api_keys() {
        let oauth_row = oc_store::CredentialRow {
            id: "cred_oauth".to_owned(),
            integration_id: "google".to_owned(),
            label: "default".to_owned(),
            value: json!({"type": "oauth", "access": "ya29.consumer-token"}),
            active: true,
        };
        assert!(pool_key_from_row("google", oauth_row).is_none());

        let api_row = oc_store::CredentialRow {
            id: "cred_api".to_owned(),
            integration_id: "google".to_owned(),
            label: "paid".to_owned(),
            value: json!({"type": "api", "key": "AIzaPaidApiKey123"}),
            active: true,
        };
        let accepted = pool_key_from_row("google", api_row).expect("paid key accepted");
        assert_eq!(accepted.credential_id.as_deref(), Some("cred_api"));
        assert_eq!(accepted.secret(), "AIzaPaidApiKey123");
    }
}
