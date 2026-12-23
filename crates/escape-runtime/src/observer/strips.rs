use std::collections::{HashMap, VecDeque};

use escape_observer::{FlightStrip, StripState, TreeRow};
use escape_types::now_millis;

use super::MAX_TREE_ROWS;

/// Breadth-first tree rows, root first, capped at [`MAX_TREE_ROWS`].
pub(super) async fn build_tree(
    runtime: &crate::runtime::Runtime,
    root: &str,
) -> Result<Vec<TreeRow>, escape_store::StoreError> {
    let store = &runtime.inner.config.store;
    // Fetch a generous recursive window in a single read and preserve exact BFS
    // order/truncation in memory.
    let nodes = store.session_tree(root, MAX_TREE_ROWS * 4).await?;
    Ok(build_tree_rows(nodes, root, |id| {
        runtime.is_waiting_permission(id)
    }))
}

fn logical_parent(node: &escape_store::SessionNodeRow) -> Option<String> {
    node.coordinator_id
        .clone()
        .or_else(|| node.peer_id.clone())
        .or_else(|| node.parent_id.clone())
}

fn build_tree_rows(
    nodes: Vec<escape_store::SessionNodeRow>,
    root: &str,
    is_waiting_permission: impl Fn(&str) -> bool,
) -> Vec<TreeRow> {
    let mut root_node = None;
    let mut by_parent: HashMap<String, Vec<escape_store::SessionNodeRow>> = HashMap::new();
    for node in nodes {
        if node.id == root {
            root_node = Some(node);
        } else if let Some(parent) = logical_parent(&node) {
            by_parent.entry(parent).or_default().push(node);
        }
    }
    let Some(root_node) = root_node else {
        return Vec::new();
    };

    let row_of = |node: escape_store::SessionNodeRow, parent: Option<String>| {
        let state = if node.status == "busy" && is_waiting_permission(&node.id) {
            "waiting_permission".to_owned()
        } else if node.status == "interrupted" && node.idle_reason.as_deref() == Some("retry") {
            "retrying".to_owned()
        } else {
            node.status
        };
        TreeRow {
            sid: node.id,
            parent,
            agent: node.agent,
            state,
            idle_reason: node.idle_reason,
            depth: node.depth,
        }
    };

    let mut rows = Vec::new();
    let mut queue = VecDeque::new();
    let root_id = root_node.id.clone();
    rows.push(row_of(root_node, None));
    queue.push_back(root_id);

    while let Some(parent) = queue.pop_front() {
        if rows.len() >= MAX_TREE_ROWS {
            break;
        }
        let Some(children) = by_parent.remove(&parent) else {
            continue;
        };
        for child in children {
            if rows.len() >= MAX_TREE_ROWS {
                break;
            }
            let id = child.id.clone();
            let parent_id = logical_parent(&child);
            rows.push(row_of(child, parent_id));
            queue.push_back(id);
        }
    }
    rows
}

/// Map one tool outcome to the settle state and one-line outcome.
pub(crate) fn strip_result(outcome: &crate::turn::ToolOutcome) -> (StripState, Option<String>) {
    match outcome {
        crate::turn::ToolOutcome::Completed { .. } => (StripState::Ok, Some("ok".to_owned())),
        crate::turn::ToolOutcome::Failed { error, .. } => {
            (StripState::Error, Some(error.message.clone()))
        }
        crate::turn::ToolOutcome::Cancelled => {
            (StripState::Cancelled, Some("cancelled".to_owned()))
        }
    }
}

/// Build the flight strip for one dispatched tool call.
pub(crate) fn flight_strip(
    root_id: &str,
    session_id: &str,
    agent: &str,
    depth: u32,
    call: &crate::turn::PendingToolCall,
) -> Option<FlightStrip> {
    let expectation = call.expectation.as_ref()?;
    Some(FlightStrip {
        id: escape_types::ObservationId::new().into_inner(),
        root_id: root_id.to_owned(),
        session_id: session_id.to_owned(),
        agent: agent.to_owned(),
        tool_call_id: call.id.clone(),
        tool: call.name.clone(),
        why: expectation.why.clone(),
        expect_s: expectation.expect_seconds,
        intervene_s: expectation.intervene_after_seconds,
        started_ms: now_millis(),
        settled_ms: None,
        started_mono_ms: Some(escape_observer::clock::process_mono_ms()),
        last_progress_ms: None,
        settled_mono_ms: None,
        state: StripState::Running,
        outcome: None,
        parent_call: None,
        depth,
        retryable: retryable_tool(&call.name),
        retry_of: None,
    })
}

/// Tools the observer may re-run without side effects.
pub(crate) fn retryable_tool(tool: &str) -> bool {
    matches!(
        tool,
        "read"
            | "glob"
            | "grep"
            | "code_intel"
            | "code_map"
            | "lsp"
            | "digest"
            | "roster"
            | "box_list"
            | "box_read"
            | "box_search"
    )
}

#[cfg(test)]
mod tests {
    use super::build_tree_rows;
    use escape_store::SessionNodeRow;

    fn node(
        id: &str,
        parent_id: Option<&str>,
        peer_id: Option<&str>,
        coordinator_id: Option<&str>,
        agent: &str,
        status: &str,
    ) -> SessionNodeRow {
        SessionNodeRow {
            id: id.to_owned(),
            parent_id: parent_id.map(str::to_owned),
            root_id: "ses_root".to_owned(),
            depth: 0,
            role: if agent == "organizer" {
                "coordinator".to_owned()
            } else {
                "primary".to_owned()
            },
            spawn_allowed: true,
            child_count: 0,
            agent: agent.to_owned(),
            model: None,
            status: status.to_owned(),
            idle_reason: None,
            peer_id: peer_id.map(str::to_owned),
            coordinator_id: coordinator_id.map(str::to_owned),
        }
    }

    #[test]
    fn build_tree_rows_parents_coordinated_workers_under_organizer_for_roster_wait() {
        let rows = build_tree_rows(
            vec![
                node("ses_root", None, None, None, "engineer", "idle"),
                node("ses_org", None, Some("ses_root"), None, "organizer", "busy"),
                node(
                    "ses_worker",
                    Some("ses_root"),
                    None,
                    Some("ses_org"),
                    "general",
                    "busy",
                ),
            ],
            "ses_root",
            |_| false,
        );
        let worker = rows.iter().find(|r| r.sid == "ses_worker").expect("worker");
        assert_eq!(worker.parent.as_deref(), Some("ses_org"));
        assert_eq!(worker.state, "busy");
        let org = rows.iter().find(|r| r.sid == "ses_org").expect("organizer");
        assert_eq!(org.parent.as_deref(), Some("ses_root"));
    }
}
