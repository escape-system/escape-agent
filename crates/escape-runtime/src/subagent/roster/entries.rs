use std::collections::HashSet;

use escape_store::SessionNodeRow;
use escape_tools::ToolError;
use serde_json::{Map, Value, json};

use crate::runtime::Runtime;
use crate::subagent::rules::{is_foreman_agent, is_organizer_agent};
use crate::subagent::tree::{load_node, store_error};

use super::inbox::caller_inbox_summary;
use super::scope::{active_watcher_children, direct_and_peer_children, siblings_of};
use super::wait::{RosterArgs, WaitOutcome};

pub(super) async fn build_roster_body(
    runtime: &Runtime,
    caller: &str,
    args: &RosterArgs,
    wait_outcome: WaitOutcome,
    harness_serialized_notice: bool,
) -> Result<Value, ToolError> {
    let store = &runtime.inner.config.store;
    let node = load_node(runtime, caller).await?;
    let children = direct_and_peer_children(store, caller).await?;
    let parent = match &node.parent_id {
        Some(parent) => store
            .session_node(parent)
            .await
            .map_err(|error| store_error(&error))?,
        None => None,
    };
    let siblings = match &node.parent_id {
        Some(parent) => siblings_of(store, parent, caller).await?,
        None => Vec::new(),
    };

    // Optional JSON fields are omitted, never null (AGENTS.md). A root
    // caller has no parent, so the key is absent rather than `null`;
    // `docs/05-subagents.md` documents `parent` as an object.
    let mut body = Map::new();
    if let Some(parent) = &parent {
        body.insert("parent".to_owned(), roster_entry(runtime, parent).await?);
    }
    let (sibling_entries, child_values, counts_entries) = collect_roster_entries(
        runtime,
        node.role,
        &children,
        &siblings,
        args,
        &wait_outcome.settled_ids,
    )
    .await?;
    body.insert("siblings".to_owned(), Value::Array(sibling_entries));
    body.insert("children".to_owned(), Value::Array(child_values));
    body.insert(
        "counts".to_owned(),
        roster_summary_counts(
            runtime,
            caller,
            node.role,
            &children,
            &siblings,
            &counts_entries,
        ),
    );
    body.insert(
        "wakeReason".to_owned(),
        Value::String(wait_outcome.reason.as_str().to_owned()),
    );
    if !wait_outcome.settled_ids.is_empty() {
        body.insert(
            "settledIDs".to_owned(),
            Value::Array(
                wait_outcome
                    .settled_ids
                    .into_iter()
                    .map(Value::String)
                    .collect(),
            ),
        );
    }
    if let Ok(caller_inbox) = store.list_inbox(caller).await {
        let summary = caller_inbox_summary(&caller_inbox);
        if !summary.is_empty() {
            body.insert("callerInbox".to_owned(), Value::Array(summary));
        }
    }
    if harness_serialized_notice {
        body.insert(
            "harnessSerializedNotice".to_owned(),
            Value::String(
                "Active child sessions run on a serialized external harness; finish your current turn so queued children can run and wake you automatically.".to_owned(),
            ),
        );
    }
    Ok(Value::Object(body))
}

async fn collect_roster_entries(
    runtime: &Runtime,
    role: escape_subagents::Role,
    children: &[SessionNodeRow],
    siblings: &[SessionNodeRow],
    args: &RosterArgs,
    settled_ids: &[String],
) -> Result<(Vec<Value>, Vec<Value>, Vec<(String, Value)>), ToolError> {
    let settled_set: HashSet<&str> = settled_ids.iter().map(String::as_str).collect();
    let should_keep = |id: &str, status: &str| {
        args.include_completed
            || !matches!(status, "completed" | "archived")
            || settled_set.contains(id)
            || args
                .target_ids
                .as_ref()
                .is_some_and(|wanted| wanted.contains(id))
    };
    let mut sibling_entries = Vec::new();
    let mut counts_entries = Vec::new();
    for sibling in siblings {
        let keep = should_keep(&sibling.id, &sibling.status);
        if keep || role == escape_subagents::Role::Coordinator {
            let entry = roster_entry(runtime, sibling).await?;
            if keep {
                sibling_entries.push(entry.clone());
            }
            if role == escape_subagents::Role::Coordinator {
                counts_entries.push((sibling.id.clone(), entry));
            }
        }
    }
    let mut child_values = Vec::new();
    for child in children {
        if should_keep(&child.id, &child.status) {
            child_values.push(roster_entry(runtime, child).await?);
        }
    }
    Ok((sibling_entries, child_values, counts_entries))
}

fn roster_summary_counts(
    runtime: &Runtime,
    caller: &str,
    role: escape_subagents::Role,
    children: &[SessionNodeRow],
    siblings: &[SessionNodeRow],
    sibling_entries: &[(String, Value)],
) -> Value {
    if role != escape_subagents::Role::Coordinator {
        return children_counts(children);
    }
    let watched = active_watcher_children(runtime, caller);
    let managed_siblings: Vec<&SessionNodeRow> = siblings
        .iter()
        .filter(|row| {
            watched.contains(&row.id)
                || sibling_entries
                    .iter()
                    .find(|(id, _)| id == &row.id)
                    .and_then(|(_, entry)| entry.get("coordinatorID").and_then(Value::as_str))
                    == Some(caller)
        })
        .collect();
    let mut combined: Vec<&SessionNodeRow> = children.iter().collect();
    combined.extend(managed_siblings);
    row_refs_counts(&combined)
}

async fn roster_entry(runtime: &Runtime, node: &SessionNodeRow) -> Result<Value, ToolError> {
    let mut value = Map::new();
    value.insert("id".to_owned(), Value::String(node.id.clone()));
    if let Some(parent_id) = &node.parent_id {
        value.insert("parentID".to_owned(), Value::String(parent_id.clone()));
    }
    if let Some(peer_id) = &node.peer_id {
        value.insert("peerID".to_owned(), Value::String(peer_id.clone()));
    }
    value.insert("depth".to_owned(), Value::from(node.depth));
    value.insert("role".to_owned(), Value::String(node.role.clone()));
    value.insert("agent".to_owned(), Value::String(node.agent.clone()));
    value.insert("status".to_owned(), Value::String(node.status.clone()));
    value.insert("childCount".to_owned(), Value::from(node.child_count));
    if let Some(model) = &node.model {
        value.insert("model".to_owned(), Value::String(model.clone()));
    }
    if let Some(idle_reason) = &node.idle_reason {
        value.insert("idleReason".to_owned(), Value::String(idle_reason.clone()));
    }
    if node.status != "busy" && runtime.has_pending_retry(&node.id).await {
        value.insert("retrying".to_owned(), Value::Bool(true));
    }
    let store = &runtime.inner.config.store;
    let session = store
        .get_session(&node.id)
        .await
        .map_err(|error| store_error(&error))?;
    if let Some(session_obj) = session.as_ref() {
        if let Some(title) = session_obj
            .get("title")
            .and_then(Value::as_str)
            .filter(|title| !title.is_empty())
        {
            value.insert("title".to_owned(), Value::String(title.to_owned()));
        }
        if !value.contains_key("model")
            && let Some(model_obj) = session_obj.get("model")
            && let (Some(pid), Some(mid)) = (
                model_obj.get("providerID").and_then(Value::as_str),
                model_obj.get("id").and_then(Value::as_str),
            )
        {
            value.insert("model".to_owned(), Value::String(format!("{pid}/{mid}")));
        }
        if let Some(outcome) = session_obj
            .get("outcome")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            value.insert("idleOutcome".to_owned(), Value::String(outcome.to_owned()));
        }
        if let Some(coord) = session_obj
            .pointer("/metadata/coordinatorID")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            value.insert("coordinatorID".to_owned(), Value::String(coord.to_owned()));
        }
        if let Some(time) = session_obj.get("time").filter(|v| v.is_object()) {
            value.insert("time".to_owned(), time.clone());
        }
        if is_organizer_agent(&node.agent) || is_foreman_agent(&node.agent) {
            add_credential_visibility(runtime, session_obj, &mut value).await;
        }
    }
    if let Ok(inbox) = store.list_inbox(&node.id).await
        && !inbox.is_empty()
    {
        value.insert("pendingInbox".to_owned(), Value::from(inbox.len()));
    }
    if node.status == "failed"
        && let Ok(page) = store
            .list_messages(escape_store::MessageQuery {
                session_id: node.id.clone(),
                limit: 3,
                order: escape_store::Order::Desc,
                cursor: None,
                kind: Some("assistant".to_owned()),
            })
            .await
        && let Some(err_msg) = page.items.into_iter().find_map(|msg| {
            msg.pointer("/error/data/message")
                .or_else(|| msg.pointer("/error/message"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
    {
        value.insert("lastError".to_owned(), Value::String(err_msg));
    }
    Ok(Value::Object(value))
}

async fn add_credential_visibility(
    runtime: &Runtime,
    session_obj: &Value,
    value: &mut Map<String, Value>,
) {
    let store = &runtime.inner.config.store;
    let Some(model_obj) = session_obj.get("model") else {
        return;
    };
    let Some(provider) = model_obj
        .get("providerID")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|provider| !provider.is_empty())
    else {
        return;
    };
    let pinned = model_obj
        .get("credentialID")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty());
    let rows = store.credential_pool(provider).await.unwrap_or_default();
    let credential_row = pinned
        .and_then(|id| rows.iter().find(|row| row.id == id))
        .or_else(|| rows.iter().find(|row| row.active))
        .or_else(|| rows.first());
    if let Some(row) = credential_row {
        value.insert("credentialID".to_owned(), Value::String(row.id.clone()));
        value.insert(
            "credentialLabel".to_owned(),
            Value::String(row.label.clone()),
        );
    } else if pinned.is_some_and(|id| id.eq_ignore_ascii_case("env")) {
        value.insert(
            "credentialSource".to_owned(),
            Value::String("env".to_owned()),
        );
    }
}

fn children_counts(children: &[SessionNodeRow]) -> Value {
    let refs: Vec<&SessionNodeRow> = children.iter().collect();
    row_refs_counts(&refs)
}

fn row_refs_counts(children: &[&SessionNodeRow]) -> Value {
    let mut busy = 0_u64;
    let mut completed = 0_u64;
    let mut failed = 0_u64;
    let mut interrupted = 0_u64;
    let mut idle = 0_u64;
    let mut suspended = 0_u64;
    let mut archived = 0_u64;
    for child in children {
        match child.status.as_str() {
            "busy" => busy += 1,
            "completed" => completed += 1,
            "failed" => failed += 1,
            "interrupted" => interrupted += 1,
            "suspended" => suspended += 1,
            "archived" => archived += 1,
            _ => idle += 1,
        }
    }
    json!({
        "total": children.len(),
        "busy": busy,
        "completed": completed,
        "failed": failed,
        "interrupted": interrupted,
        "idle": idle,
        "suspended": suspended,
        "archived": archived,
    })
}
