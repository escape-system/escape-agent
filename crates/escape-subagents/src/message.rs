//! Session-tree messaging and write authorization.
//!
//! The caller supplies the tree through [`TreeLookup`]; production code backs
//! it with `Store` session rows (parent links), tests with [`SessionTree`].

use std::collections::{BTreeMap, HashMap};

use crate::node::{Role, SessionNode};
use crate::{Limits, MessageError, WriteError};

/// Guards the ancestor walks below against corrupt trees (cycles).
const MAX_ANCESTOR_STEPS: usize = 1024;

/// Parent and coordinator ownership relationships for policy checks.
pub trait TreeLookup {
    /// Whether the session exists in the tree.
    fn contains(&self, id: &str) -> bool;

    /// The parent of `id`, or `None` for a root or an unknown id (combine with
    /// [`TreeLookup::contains`] to distinguish).
    fn parent_id(&self, id: &str) -> Option<&str>;

    /// The coordinator owning `id`, when attached onto a parent session via
    /// `metadata.coordinatorID`.
    fn coordinator_id(&self, _id: &str) -> Option<&str> {
        None
    }

    /// Policy role of `id`, when available.
    fn role(&self, _id: &str) -> Option<Role> {
        None
    }
}

/// Simple in-memory tree, used by tests and by the server for tree endpoints.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SessionTree {
    parents: HashMap<String, Option<String>>,
    coordinators: HashMap<String, Option<String>>,
    roles: HashMap<String, Role>,
}

impl SessionTree {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, node: &SessionNode) {
        self.parents.insert(node.id.clone(), node.parent_id.clone());
        self.coordinators
            .insert(node.id.clone(), node.coordinator_id.clone());
        self.roles.insert(node.id.clone(), node.role);
    }

    pub fn from_nodes<'a>(nodes: impl IntoIterator<Item = &'a SessionNode>) -> Self {
        let mut tree = Self::new();
        for node in nodes {
            tree.insert(node);
        }
        tree
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.parents.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.parents.is_empty()
    }
}

impl TreeLookup for SessionTree {
    fn contains(&self, id: &str) -> bool {
        self.parents.contains_key(id)
    }

    fn parent_id(&self, id: &str) -> Option<&str> {
        self.parents.get(id).and_then(Option::as_deref)
    }

    fn coordinator_id(&self, id: &str) -> Option<&str> {
        self.coordinators.get(id).and_then(Option::as_deref)
    }

    fn role(&self, id: &str) -> Option<Role> {
        self.roles.get(id).copied()
    }
}

impl<S: std::hash::BuildHasher> TreeLookup for HashMap<String, SessionNode, S> {
    fn contains(&self, id: &str) -> bool {
        self.contains_key(id)
    }

    fn parent_id(&self, id: &str) -> Option<&str> {
        self.get(id).and_then(|node| node.parent_id.as_deref())
    }

    fn coordinator_id(&self, id: &str) -> Option<&str> {
        self.get(id).and_then(|node| node.coordinator_id.as_deref())
    }

    fn role(&self, id: &str) -> Option<Role> {
        self.get(id).map(|node| node.role)
    }
}

impl TreeLookup for BTreeMap<String, SessionNode> {
    fn contains(&self, id: &str) -> bool {
        self.contains_key(id)
    }

    fn parent_id(&self, id: &str) -> Option<&str> {
        self.get(id).and_then(|node| node.parent_id.as_deref())
    }

    fn coordinator_id(&self, id: &str) -> Option<&str> {
        self.get(id).and_then(|node| node.coordinator_id.as_deref())
    }

    fn role(&self, id: &str) -> Option<Role> {
        self.get(id).map(|node| node.role)
    }
}

/// True when `ancestor` appears strictly above `start` in the tree.
fn has_ancestor(tree: &dyn TreeLookup, start: &str, ancestor: &str) -> bool {
    let mut cursor = start;
    for _ in 0..MAX_ANCESTOR_STEPS {
        match tree.parent_id(cursor) {
            Some(parent) if parent == ancestor => return true,
            Some(parent) => cursor = parent,
            None => return false,
        }
    }
    false
}

/// Returns the first non-empty `coordinator_id` on `start` or its ancestors
/// strictly below `stop_before`.
fn owning_coordinator_below<'a>(
    tree: &'a dyn TreeLookup,
    start: &'a str,
    stop_before: &str,
) -> Option<&'a str> {
    let mut cursor = start;
    for _ in 0..MAX_ANCESTOR_STEPS {
        if cursor == stop_before {
            return None;
        }
        if let Some(owner) = tree.coordinator_id(cursor) {
            return Some(owner);
        }
        cursor = tree.parent_id(cursor)?;
    }
    None
}

/// Resolves the effective owning coordinator for `node`, preferring the node's
/// own field (which may carry a metadata fallback) over the tree row.
fn effective_coordinator_id<'a>(
    node: &'a SessionNode,
    tree: &'a dyn TreeLookup,
) -> Option<&'a str> {
    node.coordinator_id
        .as_deref()
        .or_else(|| tree.coordinator_id(&node.id))
}

/// The coordinator scope isolates multiple coordinators sharing a root
/// (`docs/05-subagents.md`):
/// - Direct descendants of `coordinator` are always in scope.
/// - Sessions managed by a *different* coordinator (`coordinator_id != coordinator`)
///   are never in scope (prevents Organizer A from writing/messaging Organizer B's
///   workers or foreman).
/// - A managed sub-coordinator (e.g. a class `foreman` with `coordinator_id = Some(org)`)
///   may message its owning coordinator and parent root when `include_parent` is true,
///   but may only write/manage its own descendants or sessions explicitly owned by it.
/// - For writes (`!include_parent`), a top-level coordinator may not write to another
///   sibling `Role::Coordinator` that it does not own.
fn in_coordinator_scope<'a>(
    tree: &'a dyn TreeLookup,
    coordinator: &str,
    coordinator_owner: Option<&str>,
    target: &'a str,
    target_owner: Option<&'a str>,
    include_parent: bool,
) -> bool {
    if has_ancestor(tree, target, coordinator) {
        return true;
    }
    let Some(root) = tree.parent_id(coordinator) else {
        return false;
    };
    if target == root {
        return include_parent;
    }
    let effective_target_owner =
        target_owner.or_else(|| owning_coordinator_below(tree, target, root));
    if let Some(my_owner) = coordinator_owner {
        if target == my_owner {
            return include_parent;
        }
        return has_ancestor(tree, target, root) && effective_target_owner == Some(coordinator);
    }
    if !has_ancestor(tree, target, root) {
        return false;
    }
    if let Some(owner) = effective_target_owner
        && owner != coordinator
    {
        return false;
    }
    include_parent
        || tree.role(target) != Some(Role::Coordinator)
        || effective_target_owner == Some(coordinator)
}

/// Canonical agent id for grant matching (`builder` is the legacy alias of
/// `foreman`; the other aliases mirror `escape-config::normalize_agent_id` without
/// adding a config dependency to this pure policy crate).
fn canonical_agent(agent: &str) -> String {
    let trimmed = agent.trim();
    match trimmed.to_ascii_lowercase().as_str() {
        "build" => "engineer".to_owned(),
        "plan" => "architect".to_owned(),
        "reviewer" => "review".to_owned(),
        "builder" => "foreman".to_owned(),
        other => other.to_owned(),
    }
}

/// Whether the sender's explicit `allow_peers` grants authorize messaging `to`.
fn peer_grant_matches(from: &SessionNode, to: &SessionNode) -> bool {
    let target_agent = canonical_agent(&to.agent);
    from.allow_peers.iter().any(|grant| {
        let grant = grant.trim();
        if grant == "*" {
            return true;
        }
        if grant.eq_ignore_ascii_case(&to.id) {
            return true;
        }
        if let Some(agent) = grant.strip_prefix("agent:")
            && canonical_agent(agent) == target_agent
        {
            return true;
        }
        if let Some(group) = grant.strip_prefix("group:") {
            let wanted = group.trim();
            if !wanted.is_empty()
                && to
                    .group
                    .as_deref()
                    .is_some_and(|g| g.trim().eq_ignore_ascii_case(wanted))
            {
                return true;
            }
        }
        false
    })
}

pub(crate) fn message_decision(
    limits: &Limits,
    from: &SessionNode,
    to: &SessionNode,
    tree: &dyn TreeLookup,
) -> Result<(), MessageError> {
    message_decision_for_kind(limits, from, to, "note", tree)
}

pub(crate) fn message_decision_for_kind(
    limits: &Limits,
    from: &SessionNode,
    to: &SessionNode,
    kind: &str,
    tree: &dyn TreeLookup,
) -> Result<(), MessageError> {
    if !tree.contains(&from.id) {
        return Err(MessageError::UnknownSender {
            id: from.id.clone(),
        });
    }
    if !tree.contains(&to.id) {
        return Err(MessageError::UnknownTarget { id: to.id.clone() });
    }
    if from.id == to.id {
        return Err(MessageError::SelfMessage);
    }

    // Down to a direct child.
    if tree.parent_id(&to.id) == Some(from.id.as_str()) {
        return Ok(());
    }
    // Up to the parent.
    if tree.parent_id(&from.id) == Some(to.id.as_str()) {
        return if limits.allow_parent {
            Ok(())
        } else {
            Err(MessageError::ParentDisabled)
        };
    }
    let from_coord = effective_coordinator_id(from, tree);
    let to_coord = effective_coordinator_id(to, tree);
    // Coordinator scope: siblings, their descendants, and the parent (handled
    // above, where `allow_parent` still applies), symmetrically when either
    // sender or recipient is the coordinator.
    if from.role == Role::Coordinator
        && in_coordinator_scope(tree, &from.id, from_coord, &to.id, to_coord, true)
    {
        return Ok(());
    }
    if to.role == Role::Coordinator
        && in_coordinator_scope(tree, &to.id, to_coord, &from.id, from_coord, false)
    {
        return if limits.siblings_enabled {
            Ok(())
        } else {
            Err(MessageError::SiblingsDisabled)
        };
    }
    // Siblings share a non-null parent and the same owning coordinator (both
    // `None` for root-owned workers, or both owned by the same coordinator).
    // Subagent <-> subagent messaging is default-deny: the organizer must
    // explicitly grant it through the child's `allow_peers` metadata. When
    // `from` is replying with `kind == "answer"`, allow the reply if `to` had
    // an explicit `allow_peers` grant targeting `from`.
    let from_parent = tree.parent_id(&from.id);
    if from_parent.is_some() && from_parent == tree.parent_id(&to.id) && from_coord == to_coord {
        if !limits.siblings_enabled {
            return Err(MessageError::SiblingsDisabled);
        }
        let reply_authorized =
            kind.trim().eq_ignore_ascii_case("answer") && peer_grant_matches(to, from);
        return if peer_grant_matches(from, to) || reply_authorized {
            Ok(())
        } else {
            Err(MessageError::PeerMessagingDenied {
                from: from.id.clone(),
                to: to.id.clone(),
            })
        };
    }
    if from.role == Role::Coordinator {
        return Err(MessageError::NotInScope {
            from: from.id.clone(),
            to: to.id.clone(),
        });
    }
    Err(MessageError::NotSibling {
        from: from.id.clone(),
        to: to.id.clone(),
    })
}

pub(crate) fn write_decision(
    from: &SessionNode,
    to: &SessionNode,
    tree: &dyn TreeLookup,
) -> Result<(), WriteError> {
    if !tree.contains(&from.id) {
        return Err(WriteError::UnknownSender {
            id: from.id.clone(),
        });
    }
    if !tree.contains(&to.id) {
        return Err(WriteError::UnknownTarget { id: to.id.clone() });
    }
    // Self-note.
    if from.id == to.id {
        return Ok(());
    }
    // Any descendant, not just a direct child.
    if has_ancestor(tree, &to.id, &from.id) {
        return Ok(());
    }
    let from_coord = effective_coordinator_id(from, tree);
    let to_coord = effective_coordinator_id(to, tree);
    // Coordinator may write to siblings and their descendants; never upward.
    if from.role == Role::Coordinator
        && in_coordinator_scope(tree, &from.id, from_coord, &to.id, to_coord, false)
    {
        return Ok(());
    }
    if from.role == Role::Coordinator {
        return Err(WriteError::NotInScope {
            from: from.id.clone(),
            to: to.id.clone(),
        });
    }
    Err(WriteError::NotDescendant {
        from: from.id.clone(),
        to: to.id.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ancestor_detection_is_strict_for_self() {
        let root = SessionNode::primary("root", "build");
        let child = SessionNode::child("child", &root, Role::Subagent, "general");
        let tree = SessionTree::from_nodes([&root, &child]);
        assert!(has_ancestor(&tree, "child", "root"));
        assert!(!has_ancestor(&tree, "root", "root"));
        assert!(!has_ancestor(&tree, "root", "child"));
    }

    /// A sibling `session_write` must not just say "not a descendant" — the
    /// error has to point the agent at `talk`, the tool that actually works for
    /// sibling and parent messages. Deterministic: no store, no async, no model.
    #[test]
    fn sibling_write_error_names_talk() {
        let root = SessionNode::primary("root", "engineer");
        let a = SessionNode::child("a", &root, Role::Subagent, "general");
        let b = SessionNode::child("b", &root, Role::Subagent, "general");
        let tree = SessionTree::from_nodes([&root, &a, &b]);

        let sibling = write_decision(&a, &b, &tree).expect_err("siblings are not writable");
        let text = sibling.to_string();
        assert!(
            text.contains(
                "session_write targets descendants only; use talk to message a sibling or parent."
            ),
            "sibling write error must name `talk`: {text}"
        );

        // An upward write also fails with the same guidance: `talk` reaches a
        // parent when `limits.allow_parent` is on, `session_write` never does.
        let upward = write_decision(&a, &root, &tree).expect_err("parents are not writable");
        assert!(
            upward
                .to_string()
                .contains("use talk to message a sibling or parent."),
            "upward write error must name `talk`: {upward}"
        );
    }

    #[test]
    fn worker_in_subtree_can_message_coordinator_symmetrically() {
        let root = SessionNode::primary("root", "engineer");
        let coord = SessionNode::child("coord", &root, Role::Coordinator, "general");
        let other = SessionNode::child("other", &root, Role::Subagent, "general");
        let worker = SessionNode::child("worker", &other, Role::Subagent, "general");
        let tree = SessionTree::from_nodes([&root, &coord, &other, &worker]);

        let mut limits = Limits {
            siblings_enabled: true,
            ..Limits::default()
        };
        assert!(message_decision(&limits, &coord, &worker, &tree).is_ok());
        assert!(message_decision(&limits, &worker, &coord, &tree).is_ok());

        limits.siblings_enabled = false;
        assert_eq!(
            message_decision(&limits, &worker, &coord, &tree),
            Err(MessageError::SiblingsDisabled)
        );
    }

    #[test]
    fn multiple_coordinators_are_isolated_by_coordinator_id() {
        let root = SessionNode::primary("root", "engineer");
        let org_a = SessionNode::child("org_a", &root, Role::Coordinator, "organizer");
        let org_b = SessionNode::child("org_b", &root, Role::Coordinator, "organizer");
        let mut worker_a = SessionNode::child("worker_a", &root, Role::Subagent, "general");
        worker_a.coordinator_id = Some("org_a".to_owned());
        let mut worker_b = SessionNode::child("worker_b", &root, Role::Subagent, "general");
        worker_b.coordinator_id = Some("org_b".to_owned());
        let mut foreman_a = SessionNode::child("foreman_a", &root, Role::Coordinator, "foreman");
        foreman_a.coordinator_id = Some("org_a".to_owned());
        let mut foreman_b = SessionNode::child("foreman_b", &root, Role::Coordinator, "foreman");
        foreman_b.coordinator_id = Some("org_b".to_owned());
        let tree = SessionTree::from_nodes([
            &root, &org_a, &org_b, &worker_a, &worker_b, &foreman_a, &foreman_b,
        ]);
        let limits = Limits::default();

        // Org A owns worker_a and foreman_a, never Org B's workers/foreman or Org B itself for writes.
        assert!(write_decision(&org_a, &worker_a, &tree).is_ok());
        assert!(write_decision(&org_a, &foreman_a, &tree).is_ok());
        assert!(write_decision(&org_a, &worker_b, &tree).is_err());
        assert!(write_decision(&org_a, &foreman_b, &tree).is_err());
        assert!(write_decision(&org_a, &org_b, &tree).is_err());

        // Org A may message its own workers/foreman and peer org_b, never Org B's workers/foreman.
        assert!(message_decision(&limits, &org_a, &worker_a, &tree).is_ok());
        assert!(message_decision(&limits, &org_a, &foreman_a, &tree).is_ok());
        assert!(message_decision(&limits, &foreman_a, &org_a, &tree).is_ok());
        assert!(message_decision(&limits, &org_a, &org_b, &tree).is_ok());
        assert!(message_decision(&limits, &org_a, &worker_b, &tree).is_err());
        assert!(message_decision(&limits, &org_a, &foreman_b, &tree).is_err());
        assert!(message_decision(&limits, &foreman_a, &foreman_b, &tree).is_err());
        assert!(write_decision(&foreman_a, &foreman_b, &tree).is_err());
    }

    #[test]
    fn allow_peers_supports_group_grants_and_answer_replies() {
        let root = SessionNode::primary("root", "engineer");
        let mut a = SessionNode::child("ses_a", &root, Role::Subagent, "general");
        a.group = Some("wave-1".to_owned());
        a.allow_peers = vec!["group:wave-1".to_owned()];
        let mut b = SessionNode::child("ses_b", &root, Role::Subagent, "general");
        b.group = Some("wave-1".to_owned());
        let mut c = SessionNode::child("ses_c", &root, Role::Subagent, "general");
        c.group = Some("wave-2".to_owned());
        let tree = SessionTree::from_nodes([&root, &a, &b, &c]);
        let limits = Limits::default();

        assert!(message_decision_for_kind(&limits, &a, &b, "question", &tree).is_ok());
        assert!(message_decision_for_kind(&limits, &a, &c, "question", &tree).is_err());
        // Asymmetric reply: B can send `answer` back to A because A granted B,
        // while unsolicited `note` from B to A remains denied.
        assert!(message_decision_for_kind(&limits, &b, &a, "answer", &tree).is_ok());
        assert_eq!(
            message_decision_for_kind(&limits, &b, &a, "note", &tree),
            Err(MessageError::PeerMessagingDenied {
                from: "ses_b".to_owned(),
                to: "ses_a".to_owned(),
            })
        );
    }
}
