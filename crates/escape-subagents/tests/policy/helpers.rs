use escape_subagents::{NodeState, Role, SessionNode, SessionTree};

pub(super) fn node(
    id: &str,
    parent: Option<&str>,
    root: &str,
    depth: u32,
    role: Role,
    spawn_allowed: bool,
) -> SessionNode {
    SessionNode {
        id: id.to_owned(),
        parent_id: parent.map(str::to_owned),
        root_id: root.to_owned(),
        depth,
        role,
        spawn_allowed,
        child_count: 0,
        agent: "general".to_owned(),
        model: None,
        state: NodeState::Idle,
        allow_peers: Vec::new(),
        coordinator_id: None,
        peer_id: None,
        group: None,
    }
}

pub(super) fn root() -> SessionNode {
    node("root", None, "root", 0, Role::Primary, true)
}

pub(super) fn child(id: &str, parent: &SessionNode, role: Role) -> SessionNode {
    node(
        id,
        Some(&parent.id),
        &parent.root_id,
        parent.depth + 1,
        role,
        parent.spawn_allowed,
    )
}

pub(super) fn tree(nodes: &[SessionNode]) -> SessionTree {
    SessionTree::from_nodes(nodes)
}

pub(super) fn agents() -> Vec<String> {
    ["general", "explore", "engineer"]
        .iter()
        .map(|agent| (*agent).to_owned())
        .collect()
}

pub(super) fn available_models() -> Vec<String> {
    [
        "call/model",
        "chain/model",
        "agent/model",
        "policy/model",
        "default/model",
        "parent/model",
    ]
    .iter()
    .map(|model| (*model).to_owned())
    .collect()
}
