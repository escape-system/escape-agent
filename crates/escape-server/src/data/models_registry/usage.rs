// ---------------------------------------------------------------------------
// Usage scan (bounded, shared with `usage_models`)
// ---------------------------------------------------------------------------

use std::collections::BTreeMap;

use escape_types::ApiError;

use crate::AppState;
use crate::error::ErrorResponse;

use super::MAX_SUBTREE_SESSIONS;

/// Per-(provider, model) usage totals over one window.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct UsageAccum {
    pub(crate) requests: i64,
    pub(crate) tokens_input: i64,
    pub(crate) tokens_output: i64,
    pub(crate) tokens_reasoning: i64,
    pub(crate) cost_usd: f64,
}

impl UsageAccum {
    /// True when the model recorded no request in the window.
    ///
    /// The registry omits `usage` for such a model rather than emitting a
    /// zero-filled object: 689 of 692 catalog models have no rows, and their
    /// usage objects were 75 KB of the 251 KB body (docs/15-performance.md).
    pub(super) fn is_empty(&self) -> bool {
        self.requests == 0
            && self.tokens_input == 0
            && self.tokens_output == 0
            && self.tokens_reasoning == 0
            && self.cost_usd == 0.0
    }
}

/// Roll up assistant-message usage since `since_ms`, optionally limited to the
/// session ids in `scope`.
///
/// Uses SQLite `json_extract` aggregation instead of decoding message JSON trees.
pub(crate) async fn model_usage_since(
    state: &AppState,
    since_ms: i64,
    scope: Option<&[String]>,
) -> Result<BTreeMap<(String, String), UsageAccum>, ErrorResponse> {
    if scope.is_some() {
        return scan_usage(state, since_ms, scope).await;
    }
    let Some(store) = state.store() else {
        return Ok(BTreeMap::new());
    };
    let rows = store.model_usage(since_ms).await?;
    Ok(rows
        .into_iter()
        .map(|row| {
            (
                (row.provider_id, row.model_id),
                UsageAccum {
                    requests: row.requests,
                    tokens_input: row.tokens_in,
                    tokens_output: row.tokens_out,
                    tokens_reasoning: row.tokens_reasoning,
                    cost_usd: row.cost,
                },
            )
        })
        .collect())
}

/// Roll up assistant-message usage since `since_ms`, optionally limited to the
/// session ids in `scope`.
pub(crate) async fn scan_usage(
    state: &AppState,
    since_ms: i64,
    scope: Option<&[String]>,
) -> Result<BTreeMap<(String, String), UsageAccum>, ErrorResponse> {
    let Some(store) = state.store() else {
        return Ok(BTreeMap::new());
    };
    let rows = match scope {
        None => store.model_usage(since_ms).await?,
        Some([]) => return Ok(BTreeMap::new()),
        Some(ids) => {
            let mut combined = Vec::new();
            for chunk in ids.chunks(MAX_SUBTREE_SESSIONS) {
                combined.extend(store.model_usage_for_sessions(chunk, since_ms).await?);
            }
            combined
        }
    };
    let mut usage: BTreeMap<(String, String), UsageAccum> = BTreeMap::new();
    for row in rows {
        let accum = usage.entry((row.provider_id, row.model_id)).or_default();
        accum.requests += row.requests;
        accum.tokens_input += row.tokens_in;
        accum.tokens_output += row.tokens_out;
        accum.tokens_reasoning += row.tokens_reasoning;
        accum.cost_usd += row.cost;
    }
    Ok(usage)
}

/// Ids of `session_id` and its descendants (bounded by [`MAX_SUBTREE_SESSIONS`]).
pub(super) async fn session_scope(
    state: &AppState,
    session_id: &str,
) -> Result<Vec<String>, ErrorResponse> {
    let store = state
        .store()
        .ok_or_else(|| ApiError::service_unavailable("data store not available"))?;
    let node = store
        .session_node(session_id)
        .await?
        .ok_or_else(|| ErrorResponse::from(crate::data::session_not_found(session_id)))?;
    let mut ids = vec![node.id.clone()];
    let mut frontier = vec![node.id];
    while let Some(id) = frontier.pop() {
        for child in store.children(&id).await? {
            if ids.len() >= MAX_SUBTREE_SESSIONS {
                return Ok(ids);
            }
            ids.push(child.id.clone());
            frontier.push(child.id);
        }
    }
    Ok(ids)
}
