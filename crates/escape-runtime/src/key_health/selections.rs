//! Runtime-resolved current organizer/foreman model + credential selection
//! for `key_health` (ids/labels only, never key material).

use std::collections::BTreeMap;

use escape_tools::key_health::KeyHealthSelection;
use serde_json::Value;

use crate::runtime::Runtime;

use super::env_key_present;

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

async fn resolve_credential(
    runtime: &Runtime,
    provider: &str,
    pinned: Option<&str>,
) -> (Option<String>, Option<String>, Option<String>) {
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
    if let Some(row) = rows.iter().find(|row| row.active).or_else(|| rows.first()) {
        return (Some(row.id.clone()), Some(row.label.clone()), None);
    }
    if !provider.is_empty() && env_key_present(runtime, provider) {
        return (None, None, Some("env".to_owned()));
    }
    (None, None, None)
}

pub(super) async fn collect_agent_selections(
    runtime: &Runtime,
    session_id: &str,
    agent_models: &BTreeMap<String, String>,
) -> BTreeMap<String, KeyHealthSelection> {
    let store = &runtime.inner.config.store;
    let root_id = store
        .session_node(session_id)
        .await
        .ok()
        .flatten()
        .map_or_else(|| session_id.to_owned(), |node| node.root_id);
    let rows = store.session_tree(&root_id, 1000).await.unwrap_or_default();
    let mut selections = BTreeMap::new();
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
        let mut model: Option<String> = None;
        let mut pinned: Option<String> = None;
        if let Some(id) = live_session.as_deref() {
            if let Ok(Some(row)) = store.get_session(id).await
                && let Some(model_value) = row.get("model")
                && let Some((reference, credential_id)) = session_model(model_value)
            {
                model = Some(reference);
                pinned = credential_id;
            }
            if model.is_none() {
                model = live.and_then(|row| row.model.clone());
            }
        }
        if model.is_none() {
            model = agent_models.get(role).cloned();
        }
        let Some(model) = model.filter(|value| !value.trim().is_empty()) else {
            continue;
        };
        let provider = model
            .split_once('/')
            .map_or_else(String::new, |(provider, _)| provider.to_owned());
        let (credential_id, credential_label, credential_source) =
            resolve_credential(runtime, &provider, pinned.as_deref()).await;
        selections.insert(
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
    selections
}
