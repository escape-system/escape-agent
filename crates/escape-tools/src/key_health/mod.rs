//! `key_health`: the model-facing view of provider credentials and cooldowns.
//!
//! Rotation itself is silent by design (`docs/27-key-pool.md`): a key that ran
//! out of quota is skipped on the *same* model without an event, so without
//! this tool an agent cannot say which key served a request or why the next one
//! was tried. The tool is read-only and reports no key material: neither
//! [`KeyHealthKey`] nor [`KeyHealthProvider`] has a field for a secret.
//!
//! The tool owns no state. The host binds a [`KeyHealthSource`] in task-local
//! storage for the duration of one tool call ([`with_key_health_source`]); when
//! nothing is bound the tool returns a typed [`ToolError`] instead of inventing
//! a healthy pool.

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use serde_json::{Map, Value, json};

use crate::util;
use crate::{Tool, ToolContext, ToolError, ToolResult};

/// Query parameters accepted by [`KeyHealthSource::report_for_session_with_query`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyHealthQuery {
    pub provider: Option<String>,
    pub query: Option<String>,
    pub include_models: bool,
    pub curated_only: bool,
}

/// Active model and credential identity of the calling session itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyHealthCurrentSession {
    pub session_id: String,
    pub agent: String,
    pub model: Option<String>,
    pub credential_id: Option<String>,
    pub credential_label: Option<String>,
    pub credential_source: Option<String>,
}

/// Model-list cardinality and truncation metadata for one provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyHealthProviderModelStats {
    pub total_models: usize,
    pub truncated: bool,
}

/// Configured subagent model override settings surfaced alongside model defaults.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyHealthSubagentModelOverrides {
    pub default_model: Option<String>,
    pub key: Option<String>,
    pub agents: BTreeMap<String, String>,
}

/// One credential of a provider, already joined with its rotation state.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyHealthKey {
    /// Stored credential id (`cred_…`). `None` for a provider's environment
    /// key, which owns no row.
    pub credential_id: Option<String>,
    /// Human label from the credential row.
    pub label: Option<String>,
    /// Whether this is the provider's current primary credential.
    pub active: bool,
    /// Whether the key is out of rotation at `now_ms`.
    pub limited: bool,
    /// Epoch milliseconds at which the cooldown stops applying.
    pub cooldown_until_ms: Option<i64>,
    /// Failure class that started the cooldown (`quota`, `auth`, …).
    pub kind: Option<String>,
    /// Failures recorded for this key in the current cooldown window.
    pub failures: Option<u32>,
    /// `Some("env")` when the key comes from the provider environment.
    pub source: Option<String>,
}

/// Every key of one provider, in rotation order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyHealthProvider {
    /// Provider id as the store and the key pool know it.
    pub provider_id: String,
    /// Active key first, remaining ids ascending, environment key last.
    pub keys: Vec<KeyHealthKey>,
}

/// Verified chat model inventory entry reported when `include_models: true`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyHealthModel {
    pub model_id: String,
    pub reference: String,
    pub name: String,
    pub context_limit: Option<u64>,
    pub output_limit: Option<u64>,
    pub tools: bool,
    pub variants: Vec<String>,
    pub cost_input_usd: Option<f64>,
    pub cost_output_usd: Option<f64>,
    pub favorite: bool,
    pub note: Option<String>,
    pub unavailable_kind: Option<String>,
    pub unavailable_until_ms: Option<i64>,
    pub remaining_percent: Option<f64>,
    pub remaining_requests: Option<u64>,
    pub quota_reserve_percent: Option<u8>,
    pub quota_limited: Option<bool>,
    /// Subagent ids permitted to use this model when per-agent allowlists differ
    /// (omitted when allowed for every subagent role).
    pub allowed_agents: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyHealthSelection {
    /// Live organizer/foreman session id when present in the caller's tree.
    pub session_id: Option<String>,
    /// Current selected model reference (`provider/id[#variant]`).
    pub model: String,
    /// Selected or active credential id (never key material).
    pub credential_id: Option<String>,
    /// Human label of the selected/active credential.
    pub credential_label: Option<String>,
    /// `env` when the provider environment key supplies the credential.
    pub credential_source: Option<String>,
}

/// One live `organizer` or `foreman` session's resolved model/credential choice
/// (supports multi-instance coordinators alongside legacy `agentSelections`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeyHealthSessionSelection {
    pub session_id: String,
    pub agent: String,
    pub title: Option<String>,
    pub peer_id: Option<String>,
    pub coordinator_id: Option<String>,
    pub model: String,
    pub credential_id: Option<String>,
    pub credential_label: Option<String>,
    pub credential_source: Option<String>,
}

/// Combined provider-key, verified-model, and configured preference snapshot.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct KeyHealthReport {
    pub providers: Vec<KeyHealthProvider>,
    pub provider_models: BTreeMap<String, Vec<KeyHealthModel>>,
    pub provider_model_stats: BTreeMap<String, KeyHealthProviderModelStats>,
    pub agent_models: BTreeMap<String, String>,
    pub chain: Vec<String>,
    pub chains: BTreeMap<String, Vec<String>>,
    pub favorites: Vec<String>,
    /// Runtime-resolved latest selection per coordinator role (`organizer`, `foreman`).
    pub agent_selections: BTreeMap<String, KeyHealthSelection>,
    /// All non-archived `organizer`/`foreman` sessions in the caller's tree.
    pub session_selections: Vec<KeyHealthSessionSelection>,
    /// Calling session's active model and credential identity when available.
    pub current_session: Option<KeyHealthCurrentSession>,
    /// Configured `subagents` model/key override defaults when non-empty.
    pub subagent_model_overrides: Option<KeyHealthSubagentModelOverrides>,
}

/// Host-supplied credential state for `key_health`.
///
/// Implemented by the runtime (`escape_runtime::key_health`), which owns the store
/// and the [`escape_llm::KeyPool`](https://docs.rs) equivalent; `escape-tools` stays
/// free of both dependencies.
#[async_trait]
pub trait KeyHealthSource: Send + Sync {
    /// Providers that own at least one key, or exactly the filtered provider.
    ///
    /// `provider` is an exact provider id; `now_ms` is epoch milliseconds and
    /// decides which cooldowns are still live. Implementations must not return
    /// key material.
    async fn providers(
        &self,
        provider: Option<&str>,
        now_ms: i64,
    ) -> Result<Vec<KeyHealthProvider>, String>;

    /// Full provider key + optional model/quota report (`include_models: true`).
    async fn report(
        &self,
        provider: Option<&str>,
        include_models: bool,
        now_ms: i64,
    ) -> Result<KeyHealthReport, String> {
        let _ = include_models;
        let providers = self.providers(provider, now_ms).await?;
        Ok(KeyHealthReport {
            providers,
            ..KeyHealthReport::default()
        })
    }

    /// Full report enriched for the calling session (organizer/foreman model
    /// and active credential visibility). Defaults to [`KeyHealthSource::report`].
    async fn report_for_session(
        &self,
        session_id: Option<&str>,
        provider: Option<&str>,
        include_models: bool,
        now_ms: i64,
    ) -> Result<KeyHealthReport, String> {
        let _ = session_id;
        self.report(provider, include_models, now_ms).await
    }

    /// Full report enriched for the calling session honoring [`KeyHealthQuery`]
    /// (`provider`, substring `query`, `include_models`, and `curated_only`).
    async fn report_for_session_with_query(
        &self,
        session_id: Option<&str>,
        query: &KeyHealthQuery,
        now_ms: i64,
    ) -> Result<KeyHealthReport, String> {
        self.report_for_session(
            session_id,
            query.provider.as_deref(),
            query.include_models,
            now_ms,
        )
        .await
    }
}

tokio::task_local! {
    static ACTIVE_SOURCE: Arc<dyn KeyHealthSource>;
}

/// Run one tool call with a [`KeyHealthSource`] bound in task-local storage.
///
/// Mirrors [`crate::code_map::with_semantic_oracle`]: the runtime binds the
/// source around `Tool::execute` so [`ToolContext`] keeps its shape.
pub async fn with_key_health_source<F, T>(source: Option<Arc<dyn KeyHealthSource>>, fut: F) -> T
where
    F: Future<Output = T>,
{
    match source {
        Some(source) => ACTIVE_SOURCE.scope(source, fut).await,
        None => fut.await,
    }
}

fn current_source() -> Option<Arc<dyn KeyHealthSource>> {
    ACTIVE_SOURCE.try_with(Arc::clone).ok()
}

/// `key_health`: list provider keys and their cooldowns.
#[derive(Debug, Default, Clone, Copy)]
pub struct KeyHealthTool;

#[async_trait]
impl Tool for KeyHealthTool {
    fn name(&self) -> &str {
        "key_health"
    }

    fn description(&self) -> &str {
        "Show the provider credentials this runtime holds and which of them are cooling down after a quota, rate-limit or auth failure. Read-only: returns credential ids, labels and cooldown deadlines, never key material. Pass `include_models: true` (used by `organizer`) to also list selectable tool-capable chat models (scoped only when every subagent role has an operator allowlist; per-role differences appear in `allowedAgents`), cooldowns, quotas (`remainingPercent`, `remainingRequests`, `reservePercent`, `limited`), favorites/notes, configured agent model defaults, and live coordinator `agentSelections`/`sessionSelections` for connected providers."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "provider": {
                    "type": "string",
                    "description": "Exact provider id to filter by, for example `opencode-go`."
                },
                "query": {
                    "type": "string",
                    "description": "Optional substring filter across provider id, model id, model ref, model name, or note; implies `include_models: true`."
                },
                "include_models": {
                    "type": "boolean",
                    "description": "Include selectable chat models (excluding hidden, deprecated, non-tool, and unconfigured direct entries), limits, costs, unavailability windows, quotas (`remainingPercent`, `remainingRequests`, `reservePercent`, `limited`), favorites/notes, `allowedAgents` when per-role allowlists differ, configured agent model defaults, and live coordinator `agentSelections`/`sessionSelections`."
                },
                "curated_only": {
                    "type": "boolean",
                    "description": "Restrict returned models to favorites, chain entries, and configured defaults only (default: false)."
                }
            },
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let provider = util::optional_nonempty_string(&input, "provider")?.map(str::to_owned);
        let query = util::optional_nonempty_string(&input, "query")?.map(str::to_owned);
        let curated_only = util::optional_bool(&input, "curated_only")?.unwrap_or(false);
        let include_models =
            util::optional_bool(&input, "include_models")?.unwrap_or(false) || query.is_some();

        let Some(source) = current_source() else {
            return Err(ToolError::new(
                "key_health is unavailable: no runtime key pool is attached to this session, so no credential state can be reported",
            ));
        };
        let kh_query = KeyHealthQuery {
            provider: provider.clone(),
            query,
            include_models,
            curated_only,
        };
        let now = now_ms();
        let mut report = source
            .report_for_session_with_query(Some(&ctx.session_id), &kh_query, now)
            .await
            .map_err(ToolError::new)?;
        report
            .providers
            .sort_by(|left, right| left.provider_id.cmp(&right.provider_id));
        let summary = summarize(&report.providers, provider.as_deref());
        let providers_json: Vec<Value> = report
            .providers
            .iter()
            .map(|entry| {
                let models = if include_models {
                    report
                        .provider_models
                        .get(&entry.provider_id)
                        .or_else(|| {
                            report
                                .provider_models
                                .get(&entry.provider_id.to_ascii_lowercase())
                        })
                        .map(Vec::as_slice)
                } else {
                    None
                };
                let stats = if include_models {
                    report
                        .provider_model_stats
                        .get(&entry.provider_id)
                        .or_else(|| {
                            report
                                .provider_model_stats
                                .get(&entry.provider_id.to_ascii_lowercase())
                        })
                } else {
                    None
                };
                provider_json(entry, models, stats)
            })
            .collect();
        let mut payload = Map::new();
        payload.insert("summary".to_owned(), Value::String(summary));
        payload.insert("providers".to_owned(), Value::Array(providers_json));
        if let Some(current) = &report.current_session {
            payload.insert("currentSession".to_owned(), current_session_json(current));
        }
        if let Some(overrides) = &report.subagent_model_overrides
            && let Some(overrides_val) = subagent_model_overrides_json(overrides)
        {
            payload.insert("subagentModelOverrides".to_owned(), overrides_val);
        }
        if include_models {
            insert_model_report(&mut payload, &report);
        }
        let payload = Value::Object(payload);
        let text = payload.to_string();
        Ok(ToolResult::text(text).with_metadata(payload))
    }
}

fn insert_model_report(payload: &mut Map<String, Value>, report: &KeyHealthReport) {
    if !report.favorites.is_empty() {
        payload.insert("favorites".to_owned(), json!(report.favorites));
    }
    if !report.chain.is_empty() {
        payload.insert("chain".to_owned(), json!(report.chain));
    }
    if !report.chains.is_empty() {
        payload.insert("chains".to_owned(), json!(report.chains));
    }
    if !report.agent_models.is_empty() {
        let mut agent_map = Map::new();
        for (agent, reference) in &report.agent_models {
            agent_map.insert(agent.clone(), Value::String(reference.clone()));
        }
        payload.insert("agentModels".to_owned(), Value::Object(agent_map));
    }
    if !report.agent_selections.is_empty() {
        let mut selections = Map::new();
        for (agent, selection) in &report.agent_selections {
            let mut entry = Map::new();
            entry.insert("model".to_owned(), Value::String(selection.model.clone()));
            if let Some(session_id) = &selection.session_id {
                entry.insert("sessionID".to_owned(), Value::String(session_id.clone()));
            }
            if let Some(credential_id) = &selection.credential_id {
                entry.insert(
                    "credentialID".to_owned(),
                    Value::String(credential_id.clone()),
                );
            }
            if let Some(label) = &selection.credential_label {
                entry.insert("credentialLabel".to_owned(), Value::String(label.clone()));
            }
            if let Some(source) = &selection.credential_source {
                entry.insert("credentialSource".to_owned(), Value::String(source.clone()));
            }
            selections.insert(agent.clone(), Value::Object(entry));
        }
        payload.insert("agentSelections".to_owned(), Value::Object(selections));
    }
    if !report.session_selections.is_empty() {
        let items: Vec<Value> = report
            .session_selections
            .iter()
            .map(session_selection_json)
            .collect();
        payload.insert("sessionSelections".to_owned(), Value::Array(items));
    }
}

fn current_session_json(current: &KeyHealthCurrentSession) -> Value {
    let mut map = Map::new();
    map.insert(
        "sessionID".to_owned(),
        Value::String(current.session_id.clone()),
    );
    map.insert("agent".to_owned(), Value::String(current.agent.clone()));
    if let Some(model) = current
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("model".to_owned(), Value::String(model.to_owned()));
    }
    if let Some(credential_id) = current
        .credential_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert(
            "credentialID".to_owned(),
            Value::String(credential_id.to_owned()),
        );
    }
    if let Some(label) = current
        .credential_label
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert(
            "credentialLabel".to_owned(),
            Value::String(label.to_owned()),
        );
    }
    if let Some(source) = current
        .credential_source
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert(
            "credentialSource".to_owned(),
            Value::String(source.to_owned()),
        );
    }
    Value::Object(map)
}

fn subagent_model_overrides_json(overrides: &KeyHealthSubagentModelOverrides) -> Option<Value> {
    let mut map = Map::new();
    if let Some(default_model) = overrides
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert(
            "defaultModel".to_owned(),
            Value::String(default_model.to_owned()),
        );
    }
    if let Some(key) = overrides
        .key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("key".to_owned(), Value::String(key.to_owned()));
    }
    if !overrides.agents.is_empty() {
        let mut agents = Map::new();
        for (agent, model_ref) in &overrides.agents {
            agents.insert(agent.clone(), Value::String(model_ref.clone()));
        }
        map.insert("agents".to_owned(), Value::Object(agents));
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

fn provider_json(
    provider: &KeyHealthProvider,
    models: Option<&[KeyHealthModel]>,
    stats: Option<&KeyHealthProviderModelStats>,
) -> Value {
    let mut map = Map::new();
    map.insert(
        "providerID".to_owned(),
        Value::String(provider.provider_id.clone()),
    );
    map.insert(
        "keys".to_owned(),
        Value::Array(provider.keys.iter().map(key_json).collect()),
    );
    if let Some(models) = models
        && !models.is_empty()
    {
        map.insert(
            "models".to_owned(),
            Value::Array(models.iter().map(model_json).collect()),
        );
    }
    if let Some(stats) = stats
        && stats.truncated
    {
        map.insert("totalModels".to_owned(), json!(stats.total_models));
        map.insert("truncated".to_owned(), Value::Bool(true));
    }
    Value::Object(map)
}

fn model_json(model: &KeyHealthModel) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(model.model_id.clone()));
    map.insert("ref".to_owned(), Value::String(model.reference.clone()));
    map.insert("name".to_owned(), Value::String(model.name.clone()));
    if let Some(limit) = model.context_limit {
        map.insert("contextLimit".to_owned(), json!(limit));
    }
    if let Some(limit) = model.output_limit {
        map.insert("outputLimit".to_owned(), json!(limit));
    }
    map.insert("tools".to_owned(), Value::Bool(model.tools));
    if !model.variants.is_empty() {
        map.insert("variants".to_owned(), json!(model.variants));
    }
    if let (Some(input), Some(output)) = (model.cost_input_usd, model.cost_output_usd) {
        map.insert(
            "costUsdPer1M".to_owned(),
            json!({ "input": input, "output": output }),
        );
    }
    if model.favorite {
        map.insert("favorite".to_owned(), Value::Bool(true));
    }
    if let Some(note) = model
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("note".to_owned(), Value::String(note.to_owned()));
    }
    if let Some(kind) = &model.unavailable_kind {
        let mut unavail = Map::new();
        unavail.insert("kind".to_owned(), Value::String(kind.clone()));
        if let Some(until) = model.unavailable_until_ms {
            unavail.insert("untilMs".to_owned(), json!(until));
        }
        map.insert("unavailable".to_owned(), Value::Object(unavail));
    }
    if model.remaining_percent.is_some()
        || model.remaining_requests.is_some()
        || model.quota_limited.is_some()
    {
        let mut quota = Map::new();
        if let Some(pct) = model.remaining_percent {
            quota.insert("remainingPercent".to_owned(), json!(pct));
        }
        if let Some(reqs) = model.remaining_requests {
            quota.insert("remainingRequests".to_owned(), json!(reqs));
        }
        if let Some(reserve) = model.quota_reserve_percent.filter(|pct| *pct > 0) {
            quota.insert("reservePercent".to_owned(), json!(reserve));
        }
        if let Some(limited) = model.quota_limited {
            quota.insert("limited".to_owned(), json!(limited));
        }
        map.insert("quota".to_owned(), Value::Object(quota));
    }
    if !model.allowed_agents.is_empty() {
        map.insert("allowedAgents".to_owned(), json!(model.allowed_agents));
    }
    Value::Object(map)
}

fn session_selection_json(selection: &KeyHealthSessionSelection) -> Value {
    let mut entry = Map::new();
    entry.insert(
        "sessionID".to_owned(),
        Value::String(selection.session_id.clone()),
    );
    entry.insert("agent".to_owned(), Value::String(selection.agent.clone()));
    if let Some(title) = selection
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        entry.insert("title".to_owned(), Value::String(title.to_owned()));
    }
    if let Some(peer_id) = &selection.peer_id {
        entry.insert("peerID".to_owned(), Value::String(peer_id.clone()));
    }
    if let Some(coordinator_id) = &selection.coordinator_id {
        entry.insert(
            "coordinatorID".to_owned(),
            Value::String(coordinator_id.clone()),
        );
    }
    entry.insert("model".to_owned(), Value::String(selection.model.clone()));
    if let Some(credential_id) = &selection.credential_id {
        entry.insert(
            "credentialID".to_owned(),
            Value::String(credential_id.clone()),
        );
    }
    if let Some(label) = &selection.credential_label {
        entry.insert("credentialLabel".to_owned(), Value::String(label.clone()));
    }
    if let Some(source) = &selection.credential_source {
        entry.insert("credentialSource".to_owned(), Value::String(source.clone()));
    }
    Value::Object(entry)
}

/// One key, with every optional field omitted rather than `null`.
fn key_json(key: &KeyHealthKey) -> Value {
    let mut map = Map::new();
    if let Some(credential_id) = &key.credential_id {
        map.insert(
            "credentialID".to_owned(),
            Value::String(credential_id.clone()),
        );
    }
    if let Some(label) = &key.label {
        map.insert("label".to_owned(), Value::String(label.clone()));
    }
    map.insert("active".to_owned(), Value::Bool(key.active));
    map.insert("limited".to_owned(), Value::Bool(key.limited));
    if key.limited {
        if let Some(until) = key.cooldown_until_ms {
            map.insert("cooldownUntilMs".to_owned(), json!(until));
        }
        if let Some(kind) = &key.kind {
            map.insert("kind".to_owned(), Value::String(kind.clone()));
        }
        if let Some(failures) = key.failures {
            map.insert("failures".to_owned(), json!(failures));
        }
    }
    if let Some(source) = &key.source {
        map.insert("source".to_owned(), Value::String(source.clone()));
    }
    Value::Object(map)
}

/// One-line paraphrase target for the model.
fn summarize(providers: &[KeyHealthProvider], filter: Option<&str>) -> String {
    if providers.is_empty() {
        return match filter {
            Some(id) => format!("no stored keys or cooldowns for provider `{id}`"),
            None => "no provider keys are configured".to_owned(),
        };
    }
    let mut parts = Vec::with_capacity(providers.len());
    for provider in providers {
        let total = provider.keys.len();
        let cooling: Vec<&KeyHealthKey> = provider.keys.iter().filter(|key| key.limited).collect();
        let usable = total.saturating_sub(cooling.len());
        if cooling.is_empty() {
            parts.push(format!(
                "{total} {} for {}, all healthy",
                key_word(total),
                provider.provider_id
            ));
            continue;
        }
        let mut kinds: Vec<&str> = cooling
            .iter()
            .filter_map(|key| key.kind.as_deref())
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        let kind = if kinds.is_empty() {
            String::new()
        } else {
            format!(" ({})", kinds.join("/"))
        };
        let until = cooling
            .iter()
            .filter_map(|key| key.cooldown_until_ms)
            .min()
            .map_or_else(String::new, |until| format!(" until {}", clock(until)));
        parts.push(format!(
            "{usable} usable {} for {}; {} {} cooling down{kind}{until}",
            key_word(usable),
            provider.provider_id,
            cooling.len(),
            key_word(cooling.len()),
        ));
    }
    parts.join("; ")
}

fn key_word(count: usize) -> &'static str {
    if count == 1 { "key" } else { "keys" }
}

/// `YYYY-MM-DD HH:MM UTC` for cooldowns on another UTC day, or `HH:MM UTC` on the current day.
fn clock(ms: i64) -> String {
    let target_day = ms.div_euclid(86_400_000);
    let today_day = now_ms().div_euclid(86_400_000);
    let minutes = ms.div_euclid(60_000).rem_euclid(1_440);
    if target_day == today_day {
        format!("{:02}:{:02} UTC", minutes / 60, minutes % 60)
    } else {
        let (y, m, d) = civil_from_days(target_day);
        format!(
            "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
            minutes / 60,
            minutes % 60
        )
    }
}

/// Howard Hinnant's civil-from-days conversion (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let shifted = z + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let doe = u64::try_from(shifted - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (
        year,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}
