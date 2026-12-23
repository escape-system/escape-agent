//! Key health: the `key_health` tool source and the `<key-health>` prompt line.
//!
//! Rotation is silent by design (`docs/27-key-pool.md`): a key that ran out of
//! quota is skipped on the *same* model without publishing
//! `session.model.fallback`. This module gives the model two ways to see that
//! state — the read-only `key_health` tool on demand, and a `<key-health>`
//! system-prompt line that is appended only while at least one key is cooling
//! down. With every key healthy neither surface invents an entry: the tool
//! still reports the layout, and the prompt block is absent so the cached
//! prefix is not churned.

use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::sync::Arc;

use async_trait::async_trait;
use escape_llm::KeyHealthEntry;
use escape_llm::KeyPool;
use escape_store::{CredentialRow, Store, StoreError};
mod inventory;
mod selections;
#[cfg(test)]
mod tests;

use escape_tools::key_health::{
    KeyHealthKey, KeyHealthProvider, KeyHealthQuery, KeyHealthReport, KeyHealthSource,
};

use crate::runtime::Runtime;

/// Longest `<key-health>` line that is injected; an aggregate that would exceed
/// it falls back to the short form so the system prompt stays compact.
pub(crate) const MAX_BLOCK_CHARS: usize = 300;

/// Credential state of one runtime, bound to `key_health` for a single call.
#[derive(Debug)]
struct RuntimeKeyHealth {
    runtime: Runtime,
}

#[async_trait]
impl KeyHealthSource for RuntimeKeyHealth {
    async fn providers(
        &self,
        provider: Option<&str>,
        now_ms: i64,
    ) -> Result<Vec<KeyHealthProvider>, String> {
        let runtime = &self.runtime;
        let env = |id: &str| env_key_present(runtime, id);
        let has_hook = runtime.inner.config.client.hook().is_some();
        let mut providers = collect_key_health_with_hook(
            &runtime.inner.config.store,
            runtime.key_pool(),
            &env,
            provider,
            now_ms,
            has_hook,
        )
        .await
        .map_err(|error| format!("could not read the credential pool: {error}"))?;
        if let Some(harness) = runtime.harness_turn() {
            for extra in harness.pool_health(now_ms) {
                if let Some(requested) = provider
                    && !same_provider(&extra.provider_id, requested)
                {
                    continue;
                }
                providers.retain(|p| !same_provider(&p.provider_id, &extra.provider_id));
                providers.push(extra);
            }
            providers.sort_by(|left, right| left.provider_id.cmp(&right.provider_id));
        }
        Ok(providers)
    }

    async fn report(
        &self,
        provider: Option<&str>,
        include_models: bool,
        now_ms: i64,
    ) -> Result<KeyHealthReport, String> {
        let query = KeyHealthQuery {
            provider: provider.map(str::to_owned),
            query: None,
            include_models,
            curated_only: false,
        };
        self.report_for_session_with_query(None, &query, now_ms)
            .await
    }

    async fn report_for_session(
        &self,
        session_id: Option<&str>,
        provider: Option<&str>,
        include_models: bool,
        now_ms: i64,
    ) -> Result<KeyHealthReport, String> {
        let query = KeyHealthQuery {
            provider: provider.map(str::to_owned),
            query: None,
            include_models,
            curated_only: false,
        };
        self.report_for_session_with_query(session_id, &query, now_ms)
            .await
    }

    async fn report_for_session_with_query(
        &self,
        session_id: Option<&str>,
        query: &KeyHealthQuery,
        now_ms: i64,
    ) -> Result<KeyHealthReport, String> {
        let providers = self.providers(query.provider.as_deref(), now_ms).await?;
        let (current_session, subagent_model_overrides) = match session_id {
            Some(sid) => {
                selections::collect_current_session_and_overrides(&self.runtime, sid).await
            }
            None => (None, None),
        };
        if !query.include_models {
            return Ok(KeyHealthReport {
                providers,
                current_session,
                subagent_model_overrides,
                ..KeyHealthReport::default()
            });
        }
        let active_model_ref = current_session
            .as_ref()
            .and_then(|curr| curr.model.as_deref());
        let inventory = inventory::collect_model_inventory(
            &self.runtime,
            &providers,
            query,
            active_model_ref,
            subagent_model_overrides.as_ref(),
            now_ms,
        )
        .await;
        let mut report = KeyHealthReport {
            providers,
            provider_models: inventory.by_provider,
            provider_model_stats: inventory.provider_stats,
            agent_models: inventory.agent_models,
            chain: inventory.chain,
            chains: inventory.chains,
            favorites: inventory.favorites,
            current_session,
            subagent_model_overrides,
            ..KeyHealthReport::default()
        };
        if let Some(session_id) = session_id {
            let collected = selections::collect_agent_selections(
                &self.runtime,
                session_id,
                &report.agent_models,
            )
            .await;
            report.agent_selections = collected.agent_selections;
            report.session_selections = collected.session_selections;
        }
        Ok(report)
    }
}

impl Runtime {
    /// The `key_health` data source for this runtime.
    ///
    /// The tool lives in `escape-tools` and owns no state; `turn/run.rs` binds this
    /// source in task-local storage around `Tool::execute`, so every session of
    /// one process reports the same process-wide pool.
    #[must_use]
    pub(crate) fn key_health_source(&self) -> Arc<dyn KeyHealthSource> {
        Arc::new(RuntimeKeyHealth {
            runtime: self.clone(),
        })
    }
}

/// Join the stored credential pool with the in-memory cooldowns.
///
/// `env` reports whether a provider's environment variable is set; that key is
/// listed with `source: "env"` and no `credentialID` because it owns no row.
/// Providers are the union of the stored integrations and the providers holding
/// a cooldown, sorted by id; an explicit filter replaces that union with the
/// requested id. Keys keep the store's rotation order (active first, ids
/// ascending) with the environment slot last. A provider with no key at all is
/// dropped, so an unknown filter yields an empty list rather than a fake entry.
#[cfg(test)]
pub(crate) async fn collect_key_health(
    store: &Store,
    pool: &KeyPool,
    env: &(dyn Fn(&str) -> bool + Sync),
    filter: Option<&str>,
    now_ms: i64,
) -> Result<Vec<KeyHealthProvider>, StoreError> {
    collect_key_health_with_hook(store, pool, env, filter, now_ms, false).await
}

fn usable_health_row(provider: &str, row: &CredentialRow, has_hook: bool) -> bool {
    has_hook
        || !same_provider(provider, "google")
        || row.value.get("type").and_then(serde_json::Value::as_str) != Some("oauth")
}

pub(crate) async fn collect_key_health_with_hook(
    store: &Store,
    pool: &KeyPool,
    env: &(dyn Fn(&str) -> bool + Sync),
    filter: Option<&str>,
    now_ms: i64,
    has_hook: bool,
) -> Result<Vec<KeyHealthProvider>, StoreError> {
    let cooling = pool.entries(now_ms);
    let mut providers: Vec<String> = Vec::new();
    if let Some(id) = filter {
        providers.push(id.trim().to_owned());
    } else {
        for entry in store.list_credentials().await? {
            let Some(id) = entry
                .get("integrationID")
                .and_then(serde_json::Value::as_str)
            else {
                continue;
            };
            if !has_hook
                && same_provider(id, "google")
                && entry
                    .pointer("/value/type")
                    .and_then(serde_json::Value::as_str)
                    == Some("oauth")
            {
                continue;
            }
            if !providers.iter().any(|known| same_provider(known, id)) {
                providers.push(id.to_owned());
            }
        }
        for entry in &cooling {
            if !providers
                .iter()
                .any(|known| same_provider(known, &entry.provider))
            {
                providers.push(entry.provider.clone());
            }
        }
    }

    let mut result = Vec::new();
    for requested in providers {
        let mut keys = Vec::new();
        for row in store.credential_pool(&requested).await? {
            if !usable_health_row(&requested, &row, has_hook) {
                continue;
            }
            keys.push(stored_key(&row, &cooling, &requested));
        }
        if env(&requested) {
            keys.push(env_key(&cooling, &requested));
        }
        if keys.is_empty() {
            continue;
        }
        result.push(KeyHealthProvider {
            provider_id: requested,
            keys,
        });
    }
    result.sort_by(|left, right| left.provider_id.cmp(&right.provider_id));
    Ok(result)
}

fn stored_key(row: &CredentialRow, cooling: &[KeyHealthEntry], provider: &str) -> KeyHealthKey {
    let entry = cooling.iter().find(|entry| {
        same_provider(&entry.provider, provider)
            && entry.credential_id.as_deref() == Some(row.id.as_str())
    });
    KeyHealthKey {
        credential_id: Some(row.id.clone()),
        label: Some(row.label.clone()),
        active: row.active,
        limited: entry.is_some(),
        cooldown_until_ms: entry.map(|entry| entry.until_ms),
        kind: entry.map(|entry| entry.kind.as_str().to_owned()),
        failures: entry.map(|entry| entry.failures),
        source: None,
    }
}

fn env_key(cooling: &[KeyHealthEntry], provider: &str) -> KeyHealthKey {
    let entry = cooling
        .iter()
        .find(|entry| same_provider(&entry.provider, provider) && entry.credential_id.is_none());
    KeyHealthKey {
        credential_id: None,
        label: None,
        active: false,
        limited: entry.is_some(),
        cooldown_until_ms: entry.map(|entry| entry.until_ms),
        kind: entry.map(|entry| entry.kind.as_str().to_owned()),
        failures: entry.map(|entry| entry.failures),
        source: Some("env".to_owned()),
    }
}

pub(super) fn same_provider(left: &str, right: &str) -> bool {
    left.trim().eq_ignore_ascii_case(right.trim())
}

/// Whether the provider's environment credential is present, resolved exactly
/// like the rotation pool: the catalog's `env` list, first non-empty variable.
pub(super) fn env_key_present(runtime: &Runtime, provider: &str) -> bool {
    runtime
        .inner
        .config
        .catalog
        .provider(provider)
        .is_some_and(|info| {
            info.env
                .iter()
                .any(|name| std::env::var_os(name).is_some_and(|value| !value.is_empty()))
        })
}

/// The `<key-health>` system-prompt part for this runtime.
///
/// `None` while every key is healthy: a healthy pool needs no prompt line, and
/// an always-present block would churn the prompt-cache prefix on every
/// rotation. While a key is cooling, the line names the provider, the class,
/// the deadline and how many keys remain usable, and asks the model to say
/// which key it switched to.
pub(crate) async fn key_health_block(runtime: &Runtime) -> Option<String> {
    let now_ms = escape_types::now_millis();
    let mut cooling = runtime.key_pool().entries(now_ms);
    let mut totals: BTreeMap<String, usize> = BTreeMap::new();
    if let Some(harness) = runtime.harness_turn() {
        for provider in harness.pool_health(now_ms) {
            let pid = provider.provider_id.trim().to_ascii_lowercase();
            let count = provider.keys.len();
            totals.insert(pid.clone(), count);
            for key in provider.keys {
                if !key.limited {
                    continue;
                }
                let kind = match key.kind.as_deref() {
                    Some("quota") => escape_llm::FailureKind::Quota,
                    Some("auth") => escape_llm::FailureKind::Auth,
                    Some("transport") => escape_llm::FailureKind::Transport,
                    Some("empty_response") => escape_llm::FailureKind::EmptyResponse,
                    Some("model_unavailable") => escape_llm::FailureKind::ModelUnavailable,
                    _ => escape_llm::FailureKind::RateLimit,
                };
                cooling.push(KeyHealthEntry {
                    provider: pid.clone(),
                    credential_id: key.credential_id,
                    until_ms: key.cooldown_until_ms.unwrap_or(now_ms),
                    kind,
                    failures: key.failures.unwrap_or(1),
                });
            }
        }
    }
    if cooling.is_empty() {
        return None;
    }
    let has_hook = runtime.inner.config.client.hook().is_some();
    for entry in &cooling {
        let provider = entry.provider.trim().to_ascii_lowercase();
        if totals.contains_key(&provider) {
            continue;
        }
        let stored = runtime
            .inner
            .config
            .store
            .credential_pool(&provider)
            .await
            .map_or(0, |rows| {
                rows.iter()
                    .filter(|row| usable_health_row(&provider, row, has_hook))
                    .count()
            });
        let env = usize::from(env_key_present(runtime, &provider));
        totals.insert(provider, stored + env);
    }
    block_from(&cooling, &totals)
}

/// Build the injected line from a cooldown snapshot and the per-provider key
/// totals. Pure, so the wording and the absence case are testable without a
/// runtime.
pub(crate) fn block_from(
    cooling: &[KeyHealthEntry],
    totals: &BTreeMap<String, usize>,
) -> Option<String> {
    let mut grouped: BTreeMap<String, Vec<&KeyHealthEntry>> = BTreeMap::new();
    for entry in cooling {
        grouped
            .entry(entry.provider.trim().to_ascii_lowercase())
            .or_default()
            .push(entry);
    }
    let mut iter = grouped.iter();
    let (provider, entries) = iter.next()?;
    let count = entries.len();
    let total = totals.get(provider).copied().unwrap_or(count);
    let usable = total.saturating_sub(count);
    let earliest = entries.iter().min_by_key(|entry| entry.until_ms)?;
    let until = earliest.until_ms;
    let kind = earliest.kind.as_str();
    let mut text = format!(
        "<key-health>{count} {keys} for {provider} {verb} cooling down ({kind}) until {clock}; \
         {usable} {usable_keys} {usable_verb} usable. Say which key you switched to when it happens.",
        keys = key_word(count),
        verb = if count == 1 { "is" } else { "are" },
        clock = clock(until),
        usable_keys = key_word(usable),
        usable_verb = if usable == 1 { "remains" } else { "remain" },
    );
    if grouped.len() > 1 {
        let _ = write!(
            text,
            " {} other provider(s) also have cooling keys.",
            grouped.len() - 1
        );
    }
    text.push_str("</key-health>");
    if text.chars().count() > MAX_BLOCK_CHARS {
        text = format!(
            "<key-health>{count} {keys} for {provider} cooling down ({kind}) until {clock}</key-health>",
            keys = key_word(count),
            clock = clock(until),
        );
    }
    Some(text)
}

fn key_word(count: usize) -> &'static str {
    if count == 1 { "key" } else { "keys" }
}

/// `HH:MM UTC` from epoch milliseconds.
fn clock(ms: i64) -> String {
    let minutes = ms.div_euclid(60_000).rem_euclid(1_440);
    format!("{:02}:{:02} UTC", minutes / 60, minutes % 60)
}
