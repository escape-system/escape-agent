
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
