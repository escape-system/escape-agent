//! Experimental subagent routes: tree view and peer messages.
//!
//! The tree is a bounded pre-order depth-first walk of `Store::children` starting at
//! the requested session's root, capped at [`MAX_NODES`].
//!
//! The peer-message route is addressed to the target session and the HTTP
//! client is trusted; it only enqueues input. Ancestry and write authorization
//! are enforced by the tool layer (`talk` / `session_write`), not here. The
//! item is published as the normal `session.inbox.enqueued` event.

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Path, Query, State};
use escape_store::{NewInbox, SessionNodeRow};
use escape_types::{ApiError, EventEnvelope, EventId, EventLocation, MessageId, now_millis};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::AppState;
use crate::data::session::{notify, publish_enqueued};
use crate::data::{
    delivery_from_wire, query_error, require_session_root, require_store, schema_error,
    session_not_found,
};
use crate::error::ErrorResponse;

/// Hard cap on nodes returned by the tree route.
pub const MAX_NODES: usize = 200;

/// `GET /api/experimental/subagent/tree?sessionID=`
#[derive(Debug, Deserialize)]
pub struct TreeParams {
    #[serde(rename = "sessionID")]
    session_id: Option<String>,
}

/// `POST /api/experimental/subagent/:sid/message`
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MessageBody {
    text: String,
    delivery: Option<String>,
}

/// `GET /api/experimental/subagent/tree?sessionID=`
pub async fn tree(
    State(state): State<AppState>,
    params: Result<Query<TreeParams>, QueryRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let session_id = params
        .session_id
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| ApiError::bad_request("sessionID is required"))?;
    let root = require_session_root(&state, &session_id).await?;
    let store = require_store(&state)?;
    let Some(root_node) = store.session_node(&root).await? else {
        return Err(session_not_found(&session_id).into());
    };

    let tree_snap = if let Some(rt) = state.runtime() {
        Some(rt.tree_runtime_snapshot(&root).await)
    } else {
        None
    };

    let mut nodes = Vec::new();
    let mut stack: Vec<SessionNodeRow> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    seen.insert(root_node.id.clone());
    stack.push(root_node);
    while let Some(node) = stack.pop() {
        if nodes.len() >= MAX_NODES {
            break;
        }
        // Walk logical peer coordinators first so a depth-0 coordinator appears
        // directly beneath the root instead of behind a long worker wave.
        let mut children = store.peers(&node.id).await?;
        children.extend(store.children(&node.id).await?);
        let mut nv = node_value(&node);
        if let Some(ref snap) = tree_snap
            && let Some(obj) = nv.as_object_mut()
            && snap.busy_sessions.iter().any(|s| s == &node.id)
        {
            obj.insert("busy".to_owned(), json!(true));
        }
        nodes.push(nv);
        for child in children.into_iter().rev() {
            if !seen.insert(child.id.clone()) {
                continue;
            }
            if nodes.len() + stack.len() >= MAX_NODES {
                break;
            }
            stack.push(child);
        }
    }
    let mut data = Map::new();
    data.insert("root".to_owned(), Value::String(root));
    data.insert("nodes".to_owned(), Value::Array(nodes));
    if let Some(snap) = tree_snap {
        if !snap.busy_sessions.is_empty() {
            data.insert("treeBusy".to_owned(), json!(true));
        }
        if snap.waiting_user {
            data.insert("waitingUser".to_owned(), json!(true));
        }
        if !snap.retries.is_empty() {
            let retries: Vec<Value> = snap
                .retries
                .into_iter()
                .map(|r| {
                    json!({
                        "sessionID": r.session_id,
                        "attempt": r.attempt,
                        "at": r.at_ms,
                        "message": r.message,
                    })
                })
                .collect();
            data.insert("retries".to_owned(), Value::Array(retries));
        }
        if !snap.jobs.is_empty() {
            data.insert("jobs".to_owned(), json!(snap.jobs));
        }
    }
    Ok(Json(json!({ "data": data })))
}

/// `POST /api/experimental/subagent/:sid/message`
pub async fn message(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<MessageBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    if body.text.trim().is_empty() {
        return Err(ApiError::bad_request("text must not be empty").into());
    }
    let delivery = delivery_from_wire(body.delivery.as_deref())?;
    let store = require_store(&state)?;
    let session = store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;
    let directory = session
        .pointer("/location/directory")
        .and_then(Value::as_str)
        .map_or_else(
            || state.directory().to_string_lossy().into_owned(),
            str::to_owned,
        );

    let id = MessageId::new().into_inner();
    let mut payload = Map::new();
    payload.insert("text".to_owned(), Value::String(body.text.clone()));
    payload.insert("peer".to_owned(), Value::Bool(true));
    payload.insert(
        "metadata".to_owned(),
        json!({
            "source": "peer",
            "from": "user",
            "agent": "user",
            "kind": "note",
            "messageID": &id,
        }),
    );
    let (row, _message_id) = store
        .enqueue_materialized(&NewInbox {
            id: id.clone(),
            session_id: session_id.clone(),
            kind: "synthetic".to_owned(),
            payload: Value::Object(payload),
            delivery,
        })
        .await?;
    let item = row.to_wire();
    let pub_res = publish_enqueued(&state, &session_id, &id, &item).await;
    if pub_res.is_err() {
        tracing::error!(
            session = %session_id,
            inbox_id = %id,
            "failed to publish session.inbox.enqueued after peer message commit; still notifying runtime"
        );
    }
    state.publish(EventEnvelope::from_parts(
        EventId::new(),
        Some(now_millis()),
        "subagent.peer.message",
        None,
        Some(EventLocation { directory }),
        json!({
            "sessionID": &session_id,
            "from": "user",
            "agent": "user",
            "kind": "note",
            "text": body.text,
            "requestReply": false,
            "messageID": &id,
        }),
        None,
    ));
    if let Some(runtime) = state.runtime() {
        runtime.cancel_session_retry(&session_id).await;
    }
    let notify_res = notify(&state, &session_id).await;
    pub_res?;
    notify_res?;
    Ok(Json(json!({ "data": item })))
}

fn node_value(node: &SessionNodeRow) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(node.id.clone()));
    if let Some(parent_id) = &node.parent_id {
        map.insert("parentID".to_owned(), Value::String(parent_id.clone()));
    }
    if let Some(peer_id) = &node.peer_id {
        map.insert("peerID".to_owned(), Value::String(peer_id.clone()));
    }
    map.insert("agent".to_owned(), Value::String(node.agent.clone()));
    if let Some(model) = &node.model {
        map.insert("model".to_owned(), Value::String(model.clone()));
    }
    map.insert("state".to_owned(), Value::String(node.status.clone()));
    map.insert("depth".to_owned(), json!(node.depth));
    map.insert("role".to_owned(), Value::String(node.role.clone()));
    map.insert("spawnAllowed".to_owned(), Value::Bool(node.spawn_allowed));
    map.insert("childCount".to_owned(), json!(node.child_count));
    Value::Object(map)
}
