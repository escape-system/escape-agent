use escape_subagents::{Limits, MessageError, Policy, Role, SpawnError, WriteError};

use super::helpers::{agents, child, node, root, tree};

#[test]
fn organizer_cannot_spawn_another_organizer() {
    let policy = Policy::default();
    let mut organizer = child("org", &root(), Role::Coordinator);
    organizer.agent = "organizer".to_owned();
    let mut available = agents();
    available.push("organizer".to_owned());
    assert_eq!(
        policy.spawn(&organizer, "organizer", None, &available),
        Err(SpawnError::OrganizerNestingDenied {
            parent: "org".to_owned(),
            child: "organizer".to_owned(),
        })
    );
    assert_eq!(
        policy.spawn(&organizer, " Organizer ", None, &available),
        Err(SpawnError::OrganizerNestingDenied {
            parent: "org".to_owned(),
            child: " Organizer ".to_owned(),
        })
    );
    // Non-organizer parents may still request organizer; the runtime level gate
    // enforces Complex Level >= 4.
    assert!(policy.spawn(&root(), "organizer", None, &available).is_ok());
    assert!(
        policy
            .spawn(&organizer, "general", None, &available)
            .is_ok()
    );
}

#[test]
fn sibling_talk_is_default_deny_and_requires_an_explicit_grant() {
    let parent = root();
    let a = child("a", &parent, Role::Subagent);
    let b = child("b", &parent, Role::Subagent);
    let tree = tree(&[parent.clone(), a.clone(), b.clone()]);
    let policy = Policy::default();

    assert_eq!(
        policy.can_message(&a, &b, &tree),
        Err(MessageError::PeerMessagingDenied {
            from: "a".to_owned(),
            to: "b".to_owned(),
        })
    );

    for grant in ["b", "agent:general", "*"] {
        let mut sender = a.clone();
        sender.allow_peers = vec![grant.to_owned()];
        assert!(
            policy.can_message(&sender, &b, &tree).is_ok(),
            "grant {grant} allows sibling messaging"
        );
    }
    let mut wrong = a.clone();
    wrong.allow_peers = vec!["ses_other".to_owned(), "agent:explore".to_owned()];
    assert_eq!(
        policy.can_message(&wrong, &b, &tree),
        Err(MessageError::PeerMessagingDenied {
            from: "a".to_owned(),
            to: "b".to_owned(),
        })
    );
    // The grant is directional: b has not been granted a -> b privileges.
    assert!(matches!(
        policy.can_message(&b, &a, &tree),
        Err(MessageError::PeerMessagingDenied { .. })
    ));
    // The global switch still disables messaging even with a grant.
    let disabled = Policy::new(Limits {
        siblings_enabled: false,
        ..Limits::default()
    });
    let mut sender = a.clone();
    sender.allow_peers = vec!["*".to_owned()];
    assert_eq!(
        disabled.can_message(&sender, &b, &tree),
        Err(MessageError::SiblingsDisabled)
    );
}

#[test]
fn worker_organizer_and_parent_child_messaging_is_preserved() {
    let parent = root();
    let organizer = node("org", Some("root"), "root", 0, Role::Coordinator, true);
    let worker = child("worker", &parent, Role::Subagent);
    let specific = node("sib", Some("root"), "root", 1, Role::Subagent, true);
    let tree = tree(&[
        parent.clone(),
        organizer.clone(),
        worker.clone(),
        specific.clone(),
    ]);
    let policy = Policy::default();

    assert!(policy.can_message(&worker, &organizer, &tree).is_ok());
    assert!(policy.can_message(&organizer, &worker, &tree).is_ok());
    assert!(policy.can_message(&worker, &parent, &tree).is_ok());
    assert!(policy.can_message(&parent, &worker, &tree).is_ok());
    assert_eq!(
        policy.can_message(&worker, &specific, &tree),
        Err(MessageError::PeerMessagingDenied {
            from: "worker".to_owned(),
            to: "sib".to_owned(),
        })
    );
}

#[test]
fn cross_organizer_workers_cannot_message_even_with_allow_peers() {
    let parent = root();
    let mut org_a = node("org_a", Some("root"), "root", 0, Role::Coordinator, true);
    org_a.agent = "organizer".to_owned();
    let mut org_b = node("org_b", Some("root"), "root", 0, Role::Coordinator, true);
    org_b.agent = "organizer".to_owned();
    let mut worker_a1 = child("worker_a1", &parent, Role::Subagent);
    worker_a1.coordinator_id = Some("org_a".to_owned());
    worker_a1.group = Some("shared".to_owned());
    let mut worker_a2 = child("worker_a2", &parent, Role::Subagent);
    worker_a2.coordinator_id = Some("org_a".to_owned());
    worker_a2.group = Some("shared".to_owned());
    let mut worker_b = child("worker_b", &parent, Role::Subagent);
    worker_b.coordinator_id = Some("org_b".to_owned());
    worker_b.group = Some("shared".to_owned());
    worker_b.allow_peers = vec!["*".to_owned()];
    let mut unowned_1 = child("unowned_1", &parent, Role::Subagent);
    unowned_1.allow_peers = vec!["*".to_owned()];
    let unowned_2 = child("unowned_2", &parent, Role::Subagent);
    let tree = tree(&[
        parent,
        org_a,
        org_b,
        worker_a1.clone(),
        worker_a2.clone(),
        worker_b.clone(),
        unowned_1.clone(),
        unowned_2.clone(),
    ]);
    let policy = Policy::default();

    for grant in ["*", "agent:general", "group:shared", "worker_b"] {
        let mut sender = worker_a1.clone();
        sender.allow_peers = vec![grant.to_owned()];
        for kind in ["note", "question", "answer"] {
            assert_eq!(
                policy.can_message_with_kind(&sender, &worker_b, kind, &tree),
                Err(MessageError::NotSibling {
                    from: "worker_a1".to_owned(),
                    to: "worker_b".to_owned(),
                }),
                "grant {grant} kind {kind} must not cross coordinator boundaries"
            );
        }
        assert_eq!(
            policy.can_message_with_kind(&sender, &unowned_1, "note", &tree),
            Err(MessageError::NotSibling {
                from: "worker_a1".to_owned(),
                to: "unowned_1".to_owned(),
            }),
            "grant {grant} must not cross from organizer-owned to unowned worker"
        );
        assert_eq!(
            policy.can_message_with_kind(&unowned_1, &sender, "note", &tree),
            Err(MessageError::NotSibling {
                from: "unowned_1".to_owned(),
                to: "worker_a1".to_owned(),
            }),
            "wildcard grant on unowned worker must not reach organizer-owned worker"
        );
    }

    // Same-coordinator siblings keep allow_peers and asymmetric `answer` replies.
    let mut granted_a1 = worker_a1.clone();
    granted_a1.allow_peers = vec!["group:shared".to_owned()];
    assert!(
        policy
            .can_message_with_kind(&granted_a1, &worker_a2, "question", &tree)
            .is_ok()
    );
    assert!(
        policy
            .can_message_with_kind(&worker_a2, &granted_a1, "answer", &tree)
            .is_ok()
    );
    assert_eq!(
        policy.can_message_with_kind(&worker_a2, &granted_a1, "note", &tree),
        Err(MessageError::PeerMessagingDenied {
            from: "worker_a2".to_owned(),
            to: "worker_a1".to_owned(),
        })
    );
    assert!(
        policy
            .can_message_with_kind(&unowned_1, &unowned_2, "note", &tree)
            .is_ok()
    );
}

#[test]
fn wildcard_allow_peers_on_coordinator_does_not_bypass_scope() {
    let parent = root();
    let mut org_a = node("org_a", Some("root"), "root", 0, Role::Coordinator, true);
    org_a.agent = "organizer".to_owned();
    org_a.allow_peers = vec!["*".to_owned()];
    let mut worker_b = child("worker_b", &parent, Role::Subagent);
    worker_b.coordinator_id = Some("org_b".to_owned());
    let tree = tree(&[parent, org_a.clone(), worker_b.clone()]);
    let policy = Policy::default();

    assert_eq!(
        policy.can_message_with_kind(&org_a, &worker_b, "note", &tree),
        Err(MessageError::NotInScope {
            from: "org_a".to_owned(),
            to: "worker_b".to_owned(),
        })
    );
    assert_eq!(
        policy.can_write(&org_a, &worker_b, &tree),
        Err(WriteError::NotInScope {
            from: "org_a".to_owned(),
            to: "worker_b".to_owned(),
        })
    );
}

#[test]
fn metadata_only_coordinator_id_still_isolates_when_tree_omits_it() {
    let parent = root();
    let mut org_a = node("org_a", Some("root"), "root", 0, Role::Coordinator, true);
    org_a.agent = "organizer".to_owned();
    let row_a = child("worker_a", &parent, Role::Subagent);
    let row_b = child("worker_b", &parent, Role::Subagent);
    // Simulate `load_tree` returning rows without the SQLite coordinator_id column.
    let stale_tree = tree(&[parent, org_a.clone(), row_a.clone(), row_b.clone()]);
    let mut node_a = row_a;
    node_a.coordinator_id = Some("org_a".to_owned());
    node_a.allow_peers = vec!["*".to_owned()];
    let mut node_b = row_b;
    node_b.coordinator_id = Some("org_b".to_owned());
    let policy = Policy::default();

    assert!(
        policy
            .can_message_with_kind(&org_a, &node_a, "note", &stale_tree)
            .is_ok()
    );
    assert!(policy.can_write(&org_a, &node_a, &stale_tree).is_ok());
    assert_eq!(
        policy.can_message_with_kind(&org_a, &node_b, "note", &stale_tree),
        Err(MessageError::NotInScope {
            from: "org_a".to_owned(),
            to: "worker_b".to_owned(),
        })
    );
    assert_eq!(
        policy.can_write(&org_a, &node_b, &stale_tree),
        Err(WriteError::NotInScope {
            from: "org_a".to_owned(),
            to: "worker_b".to_owned(),
        })
    );
    assert_eq!(
        policy.can_message_with_kind(&node_a, &node_b, "note", &stale_tree),
        Err(MessageError::NotSibling {
            from: "worker_a".to_owned(),
            to: "worker_b".to_owned(),
        })
    );
}
