//! Runtime-resolved current organizer/foreman model + credential selection
//! for `key_health` (ids/labels only, never key material).

use std::collections::{BTreeMap, HashMap};

use escape_tools::key_health::{
    KeyHealthCurrentSession, KeyHealthSelection, KeyHealthSessionSelection,
    KeyHealthSubagentModelOverrides,
};
use serde_json::Value;

use crate::runtime::Runtime;

use super::env_key_present;

pub(super) struct CoordinatorSelections {
    pub(super) agent_selections: BTreeMap<String, KeyHealthSelection>,
    pub(super) session_selections: Vec<KeyHealthSessionSelection>,
}

fn is_role(agent: &str, role: &str) -> bool {
    escape_config::normalize_agent_id(agent.trim())
        .trim()
        .eq_ignore_ascii_case(role)
}

fn session_model(value: &Value) -> Option<(String, Option<String>)> {
    let provider = value.get("providerID")?.as_str()?.trim();
    let id = value.get("id")?.as_str()?.trim();
    if provider.is_empty() || id.is_empty() {
        return None;
    }
    let mut reference = format!("{provider}/{id}");
    if let Some(variant) = value
        .get("variant")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|variant| !variant.is_empty() && !variant.eq_ignore_ascii_case("default"))
    {
        reference.push('#');
        reference.push_str(variant);
    }
    let credential_id = value
        .get("credentialID")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned);
    Some((reference, credential_id))
}

fn session_title(doc: Option<&Value>) -> Option<String> {
    doc.and_then(|row| row.get("title"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(str::to_owned)
}

async fn resolve_credential(
    runtime: &Runtime,
    provider: &str,
    pinned: Option<&str>,
) -> (Option<String>, Option<String>, Option<String>) {
    let now_ms = escape_types::now_millis();
    let has_hook = runtime.inner.config.client.hook().is_some();
    let pool = runtime.key_pool();
    if let Some(pinned) = pinned {
        if pinned.eq_ignore_ascii_case("env") {
            return (None, None, Some("env".to_owned()));
        }
        let rows = runtime
            .inner
            .config
            .store
            .credential_pool(provider)
            .await
            .unwrap_or_default();
        if let Some(row) = rows.iter().find(|row| row.id == pinned) {
            return (Some(row.id.clone()), Some(row.label.clone()), None);
        }
        return (Some(pinned.to_owned()), None, None);
    }
    let rows = runtime
        .inner
        .config
        .store
        .credential_pool(provider)
        .await
        .unwrap_or_default();
    let usable: Vec<_> = rows
        .iter()
        .filter(|row| super::usable_health_row(provider, row, has_hook))
        .collect();
    if let Some(row) = usable
        .iter()
        .find(|row| row.active && !pool.is_cooling(provider, Some(&row.id), now_ms))
        .or_else(|| {
            usable
                .iter()
                .find(|row| !pool.is_cooling(provider, Some(&row.id), now_ms))
        })
    {
        return (Some(row.id.clone()), Some(row.label.clone()), None);
    }
    if !provider.is_empty()
        && env_key_present(runtime, provider)
        && !pool.is_cooling(provider, None, now_ms)
    {
        return (None, None, Some("env".to_owned()));
    }
    if let Some(row) = usable
        .iter()
        .find(|row| row.active)
        .or_else(|| usable.first())
    {
        return (Some(row.id.clone()), Some(row.label.clone()), None);
    }
    if !provider.is_empty() && env_key_present(runtime, provider) {
        return (None, None, Some("env".to_owned()));
    }
    if let Some(harness) = runtime.harness_turn()
        && let Some(entry) = harness
            .pool_health(now_ms)
            .into_iter()
            .find(|p| super::same_provider(&p.provider_id, provider))
        && let Some(key) = entry
            .keys
            .iter()
            .find(|k| k.active && !k.limited)
            .or_else(|| entry.keys.iter().find(|k| !k.limited))
            .or_else(|| entry.keys.iter().find(|k| k.active))
            .or_else(|| entry.keys.first())
    {
        return (
            key.credential_id.clone(),
            key.label.clone(),
            key.source.clone(),
        );
    }
    (None, None, None)
}

fn model_from_session(
    doc: Option<&Value>,
    row_model: Option<&str>,
    fallback: Option<&str>,
) -> (Option<String>, Option<String>) {
    let mut model = None;
    let mut pinned = None;
    if let Some(model_value) = doc.and_then(|row| row.get("model"))
        && let Some((reference, credential_id)) = session_model(model_value)
    {
        model = Some(reference);
        pinned = credential_id;
    }
    if model.is_none() {
        model = row_model.map(str::to_owned);
    }
    if model.is_none() {
        model = fallback.map(str::to_owned);
    }
    (model.filter(|value| !value.trim().is_empty()), pinned)
}

pub(super) async fn collect_current_session_and_overrides(
    runtime: &Runtime,
    session_id: &str,
) -> (
    Option<KeyHealthCurrentSession>,
    Option<KeyHealthSubagentModelOverrides>,
) {
    let store = &runtime.inner.config.store;
    let node = store.session_node(session_id).await.ok().flatten();
    let doc = store.get_session(session_id).await.ok().flatten();
    let root_id = node
        .as_ref()
        .map_or_else(|| session_id.to_owned(), |n| n.root_id.clone());
    let agent = doc
        .as_ref()
        .and_then(|d| d.get("agent"))
        .and_then(Value::as_str)
        .or_else(|| node.as_ref().map(|n| n.agent.as_str()))
        .map_or_else(
            || runtime.inner.config.config.default_agent(),
            |a| escape_config::normalize_agent_id(a).to_owned(),
        );
    let config_fallback = runtime.inner.config.config.model();
    let (model, pinned) = model_from_session(
        doc.as_ref(),
        node.as_ref().and_then(|n| n.model.as_deref()),
        config_fallback.as_deref(),
    );
    let (credential_id, credential_label, credential_source) = match model.as_deref() {
        Some(reference) => {
            let provider = reference
                .split_once('/')
                .map_or("", |(provider, _)| provider);
            resolve_credential(runtime, provider, pinned.as_deref()).await
        }
        None => (None, None, None),
    };
    let current = Some(KeyHealthCurrentSession {
        session_id: session_id.to_owned(),
        agent,
        model,
        credential_id,
        credential_label,
        credential_source,
    });

    let tree_ov =
        crate::subagent::model_control::load_tree_model_overrides(runtime, &root_id).await;
    let overrides = (!tree_ov.is_empty()).then_some(KeyHealthSubagentModelOverrides {
        default_model: tree_ov.default_model,
        key: tree_ov.key,
        agents: tree_ov.agents,
    });
    (current, overrides)
}

pub(super) async fn collect_agent_selections(
    runtime: &Runtime,
    session_id: &str,
    agent_models: &BTreeMap<String, String>,
) -> CoordinatorSelections {
    let store = &runtime.inner.config.store;
    let root_id = store
        .session_node(session_id)
        .await
        .ok()
        .flatten()
        .map_or_else(|| session_id.to_owned(), |node| node.root_id);
    let rows = store.session_tree(&root_id, 4096).await.unwrap_or_default();
    let mut session_docs: HashMap<String, Option<Value>> = HashMap::new();
    let mut session_selections = Vec::new();
    for row in &rows {
        if row.status == "archived" {
            continue;
        }
        let role = if is_role(&row.agent, "organizer") {
            "organizer"
        } else if is_role(&row.agent, "foreman") {
            "foreman"
        } else {
            continue;
        };
        let doc = store.get_session(&row.id).await.ok().flatten();
        let (model, pinned) = model_from_session(
            doc.as_ref(),
            row.model.as_deref(),
            agent_models.get(role).map(String::as_str),
        );
        let title = session_title(doc.as_ref());
        session_docs.insert(row.id.clone(), doc);
        let Some(model) = model else {
            continue;
        };
        let provider = model
            .split_once('/')
            .map_or_else(String::new, |(provider, _)| provider.to_owned());
        let (credential_id, credential_label, credential_source) =
            resolve_credential(runtime, &provider, pinned.as_deref()).await;
        session_selections.push(KeyHealthSessionSelection {
            session_id: row.id.clone(),
            agent: role.to_owned(),
            title,
            peer_id: row.peer_id.clone(),
            coordinator_id: row.coordinator_id.clone(),
            model,
            credential_id,
            credential_label,
            credential_source,
        });
    }

    let mut agent_selections = BTreeMap::new();
    for role in ["organizer", "foreman"] {
        let live = rows
            .iter()
            .find(|row| {
                row.status != "archived" && row.id == session_id && is_role(&row.agent, role)
            })
            .or_else(|| {
                rows.iter()
                    .rev()
                    .find(|row| row.status != "archived" && is_role(&row.agent, role))
            });
        let live_session = live.map(|row| row.id.clone());
        let doc = live_session
            .as_deref()
            .and_then(|id| session_docs.get(id))
            .and_then(Option::as_ref);
        let (model, pinned) = model_from_session(
            doc,
            live.and_then(|row| row.model.as_deref()),
            agent_models.get(role).map(String::as_str),
        );
        let Some(model) = model else {
            continue;
        };
        let provider = model
            .split_once('/')
            .map_or_else(String::new, |(provider, _)| provider.to_owned());
        let (credential_id, credential_label, credential_source) =
            resolve_credential(runtime, &provider, pinned.as_deref()).await;
        agent_selections.insert(
            role.to_owned(),
            KeyHealthSelection {
                session_id: live_session,
                model,
                credential_id,
                credential_label,
                credential_source,
            },
        );
    }
    CoordinatorSelections {
        agent_selections,
        session_selections,
    }
}
