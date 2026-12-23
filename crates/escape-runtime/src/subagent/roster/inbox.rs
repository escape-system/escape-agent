use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::runtime::Runtime;

fn is_actionable_inbox_item(item: &Value) -> bool {
    matches!(
        item.get("delivery").and_then(Value::as_str),
        Some("steer" | "queue") | None
    ) && matches!(
        item.get("type").and_then(Value::as_str),
        Some("user" | "synthetic" | "peer" | "observer")
    )
}

pub(super) fn caller_inbox_summary(inbox: &[Value]) -> Vec<Value> {
    inbox
        .iter()
        .filter(|item| is_actionable_inbox_item(item))
        .map(|item| {
            let mut row = Map::new();
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                row.insert("id".to_owned(), Value::String(id.to_owned()));
            }
            if let Some(delivery) = item.get("delivery").and_then(Value::as_str) {
                row.insert("delivery".to_owned(), Value::String(delivery.to_owned()));
            }
            if let Some(kind) = item.get("type").and_then(Value::as_str) {
                row.insert("type".to_owned(), Value::String(kind.to_owned()));
            }
            if let Some(from) = item
                .pointer("/payload/metadata/from")
                .or_else(|| item.pointer("/payload/from"))
                .and_then(Value::as_str)
            {
                row.insert("from".to_owned(), Value::String(from.to_owned()));
            }
            if let Some(agent) = item
                .pointer("/payload/metadata/agent")
                .or_else(|| item.pointer("/payload/agent"))
                .and_then(Value::as_str)
            {
                row.insert("agent".to_owned(), Value::String(agent.to_owned()));
            }
            Value::Object(row)
        })
        .collect()
}

fn is_suppressed_during_wait(
    item: &Value,
    wait_all: bool,
    watched_busy: &HashSet<String>,
    all_active: &HashSet<String>,
) -> bool {
    let source = item
        .pointer("/payload/metadata/source")
        .and_then(Value::as_str);
    let child_id = item
        .pointer("/payload/metadata/childID")
        .and_then(Value::as_str);
    if source == Some("subagent") {
        let matches_watched = child_id.is_some_and(|id| watched_busy.contains(id));
        let wait_all_busy = wait_all && (!all_active.is_empty() || !watched_busy.is_empty());
        return matches_watched || wait_all_busy;
    }
    if wait_all && source == Some("peer") {
        let request_reply = item
            .pointer("/payload/metadata/requestReply")
            .or_else(|| item.pointer("/payload/request_reply"))
            .and_then(Value::as_bool)
            == Some(true);
        if request_reply {
            return false;
        }
        let kind = item
            .pointer("/payload/metadata/kind")
            .or_else(|| item.pointer("/payload/kind"))
            .and_then(Value::as_str)
            .unwrap_or("note");
        if kind == "question" {
            return false;
        }
        let routine_kind = matches!(kind, "note" | "report" | "progress");
        let from_active = item
            .pointer("/payload/metadata/from")
            .or_else(|| item.pointer("/payload/from"))
            .and_then(Value::as_str)
            .is_some_and(|id| watched_busy.contains(id) || all_active.contains(id));
        return routine_kind && from_active;
    }
    false
}

pub(super) fn check_inbox_wake(
    runtime: &Runtime,
    caller: &str,
    inbox: &[Value],
    wait_all: bool,
    suppress_watched: Option<&HashSet<String>>,
    all_active: &HashSet<String>,
) -> bool {
    let mut has_steer = false;
    let mut queue_ids: Vec<String> = Vec::new();
    for item in inbox {
        if !is_actionable_inbox_item(item) {
            continue;
        }
        if let Some(watched) = suppress_watched
            && is_suppressed_during_wait(item, wait_all, watched, all_active)
        {
            continue;
        }
        if item.get("delivery").and_then(Value::as_str) == Some("queue") {
            if let Some(id) = item.get("id").and_then(Value::as_str) {
                queue_ids.push(id.to_owned());
            } else {
                has_steer = true;
            }
        } else {
            has_steer = true;
        }
    }
    if has_steer {
        return true;
    }
    if queue_ids.is_empty() {
        return false;
    }
    let mut state = runtime.inner.subagents.lock().expect("subagent state");
    if state.has_unseen_queue_ids(caller, &queue_ids) {
        state.mark_queue_ids_seen(caller, &queue_ids);
        return true;
    }
    false
}
