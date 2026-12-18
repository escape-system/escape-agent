use escape_subagents::{Limits, MessageError, Policy, Role, SpawnError, WriteError};

use super::helpers::{agents, child, node, root, tree};

#[test]
fn spawn_depth_at_limit_and_over() {
    let policy = Policy::default();
    let at_limit = node("p2", Some("root"), "root", 2, Role::Subagent, true);
    let plan = policy
        .spawn(&at_limit, "general", None, &agents())
        .expect("depth 3 is allowed with max_depth 3");
    assert_eq!(plan.depth, 3);

    let over = node("p3", Some("root"), "root", 3, Role::Subagent, true);
    assert!(matches!(
        policy.spawn(&over, "general", None, &agents()),
        Err(SpawnError::DepthExceeded { depth: 4, max: 3 })
    ));

    // A call may tighten the ceiling, never raise it.
    let shallow = node("p1", Some("root"), "root", 1, Role::Subagent, true);
    assert!(matches!(
        policy.spawn(&shallow, "general", Some(1), &agents()),
        Err(SpawnError::DepthExceeded { depth: 2, max: 1 })
    ));
    let plan = policy
        .spawn(&at_limit, "general", Some(99), &agents())
        .expect("requested depth above the config is clamped");
    assert_eq!(plan.depth, 3);
}

#[test]
fn spawn_child_cap() {
    let policy = Policy::default();
    let mut parent = root();
    parent.child_count = 8;
    assert!(matches!(
        policy.spawn(&parent, "general", None, &agents()),
        Err(SpawnError::ChildLimit {
            children: 8,
            max: 8,
            ..
        })
    ));

    parent.child_count = 7;
    assert!(policy.spawn(&parent, "general", None, &agents()).is_ok());
}

#[test]
fn spawn_allowed_flag_and_global_allow_spawn() {
    let denied = node("denied", Some("root"), "root", 1, Role::Subagent, false);
    let policy = Policy::default();
    assert!(matches!(
        policy.spawn(&denied, "general", None, &agents()),
        Err(SpawnError::SpawnNotAllowed { .. })
    ));

    let limits = Limits {
        allow_spawn: false,
        ..Limits::default()
    };
    let plan = Policy::new(limits)
        .spawn(&root(), "general", None, &agents())
        .expect("the parent may spawn; the child just cannot spawn further");
    assert!(!plan.spawn_allowed);
    assert_eq!(plan.role, Role::Subagent);
}

#[test]
fn spawn_rejects_unknown_and_primary_only_agents() {
    let policy = Policy::default();
    assert!(matches!(
        policy.spawn(&root(), "ghost", None, &agents()),
        Err(SpawnError::UnknownAgent { .. })
    ));
    assert!(matches!(
        policy.spawn(&root(), "engineer", None, &agents()),
        Err(SpawnError::PrimaryOnlyAgent { .. })
    ));
    assert!(policy.spawn(&root(), "explore", None, &agents()).is_ok());
    assert!(policy.spawn(&root(), "general", None, &agents()).is_ok());

    let dynamic_available = vec!["general".to_owned(), "review".to_owned()];
    let dynamic_primary = vec!["engineer".to_owned(), "custom_primary".to_owned()];
    assert!(
        policy
            .spawn_with_primary(
                &root(),
                "review",
                None,
                &dynamic_available,
                &dynamic_primary
            )
            .is_ok(),
        "a built-in reconfigured to subagent mode is spawnable"
    );
    assert!(matches!(
        policy.spawn_with_primary(
            &root(),
            "custom_primary",
            None,
            &dynamic_available,
            &dynamic_primary
        ),
        Err(SpawnError::PrimaryOnlyAgent { .. })
    ));
}

#[test]
fn sibling_messaging_respects_the_switch() {
    let parent = root();
    let mut a = child("a", &parent, Role::Subagent);
    let b = child("b", &parent, Role::Subagent);
    let nodes = [parent.clone(), a.clone(), b.clone()];
    let plain_tree = tree(&nodes);

    // Sibling subagent <-> subagent messaging is default-deny without an
    // explicit organizer grant.
    assert_eq!(
        Policy::default().can_message(&a, &b, &plain_tree),
        Err(MessageError::PeerMessagingDenied {
            from: "a".to_owned(),
            to: "b".to_owned(),
        })
    );

    a.allow_peers = vec!["b".to_owned()];
    let nodes = [parent.clone(), a.clone(), b.clone()];
    let granted_tree = tree(&nodes);
    assert!(Policy::default().can_message(&a, &b, &granted_tree).is_ok());

    let disabled = Policy::new(Limits {
        siblings_enabled: false,
        ..Limits::default()
    });
    assert_eq!(
        disabled.can_message(&a, &b, &granted_tree),
        Err(MessageError::SiblingsDisabled)
    );
}

#[test]
fn child_can_message_parent_unless_disabled() {
    let parent = root();
    let a = child("a", &parent, Role::Subagent);
    let nodes = [parent.clone(), a.clone()];
    let tree = tree(&nodes);

    assert!(Policy::default().can_message(&a, &parent, &tree).is_ok());

    let no_parent = Policy::new(Limits {
        allow_parent: false,
        ..Limits::default()
    });
    assert_eq!(
        no_parent.can_message(&a, &parent, &tree),
        Err(MessageError::ParentDisabled)
    );
}

#[test]
fn parent_can_message_child() {
    let parent = root();
    let a = child("a", &parent, Role::Subagent);
    let nodes = [parent.clone(), a.clone()];
    let tree = tree(&nodes);
    assert!(Policy::default().can_message(&parent, &a, &tree).is_ok());
}

#[test]
fn coordinator_scope_covers_siblings_and_descendants() {
    let parent = root();
    let coordinator = child("coord", &parent, Role::Coordinator);
    let sibling = child("sib", &parent, Role::Subagent);
    let nephew = child("nephew", &sibling, Role::Subagent);
    let other_root = node("other", None, "other", 0, Role::Primary, true);
    let unrelated = child("unrelated", &other_root, Role::Subagent);
    let nodes = [
        parent.clone(),
        coordinator.clone(),
        sibling.clone(),
        nephew.clone(),
        other_root,
        unrelated.clone(),
    ];
    let tree = tree(&nodes);
    let policy = Policy::default();

    assert!(policy.can_message(&coordinator, &sibling, &tree).is_ok());
    assert!(policy.can_message(&coordinator, &nephew, &tree).is_ok());
    assert!(policy.can_message(&coordinator, &parent, &tree).is_ok());
    assert_eq!(
        policy.can_message(&coordinator, &unrelated, &tree),
        Err(MessageError::NotInScope {
            from: "coord".to_owned(),
            to: "unrelated".to_owned(),
        })
    );
}

#[test]
fn non_siblings_and_unknown_targets_are_denied() {
    let left = child("left", &root(), Role::Subagent);
    let right_root = node("right-root", None, "right-root", 0, Role::Primary, true);
    let right = child("right", &right_root, Role::Subagent);
    let nodes = [left.clone(), right_root, right.clone()];
    let tree = tree(&nodes);
    let policy = Policy::default();

    assert_eq!(
        policy.can_message(&left, &right, &tree),
        Err(MessageError::NotSibling {
            from: "left".to_owned(),
            to: "right".to_owned(),
        })
    );

    let ghost = node("ghost", None, "ghost", 0, Role::Subagent, false);
    assert_eq!(
        policy.can_message(&left, &ghost, &tree),
        Err(MessageError::UnknownTarget {
            id: "ghost".to_owned(),
        })
    );
}

#[test]
fn writes_are_descendant_only_except_coordinator_scope_and_self() {
    let parent = root();
    let direct = child("direct", &parent, Role::Subagent);
    let grandchild = child("grandchild", &direct, Role::Subagent);
    let sibling = child("sibling", &parent, Role::Subagent);
    let coordinator = child("coord", &parent, Role::Coordinator);
    let other_root = node("other", None, "other", 0, Role::Primary, true);
    let unrelated = child("unrelated", &other_root, Role::Subagent);
    let nodes = [
        parent.clone(),
        direct.clone(),
        grandchild.clone(),
        sibling.clone(),
        coordinator.clone(),
        other_root,
        unrelated.clone(),
    ];
    let tree = tree(&nodes);
    let policy = Policy::default();

    assert!(policy.can_write(&parent, &grandchild, &tree).is_ok());
    assert!(policy.can_write(&parent, &direct, &tree).is_ok());
    assert!(policy.can_write(&direct, &direct, &tree).is_ok());
    assert!(matches!(
        policy.can_write(&sibling, &direct, &tree),
        Err(WriteError::NotDescendant { .. })
    ));

    assert!(policy.can_write(&coordinator, &sibling, &tree).is_ok());
    assert!(policy.can_write(&coordinator, &grandchild, &tree).is_ok());
    assert_eq!(
        policy.can_write(&coordinator, &parent, &tree),
        Err(WriteError::NotInScope {
            from: "coord".to_owned(),
            to: "root".to_owned(),
        })
    );
    assert!(matches!(
        policy.can_write(&coordinator, &unrelated, &tree),
        Err(WriteError::NotInScope { .. })
    ));
}

#[test]
fn coordinator_spawns_to_the_depth_limit() {
    let policy = Policy::default();
    let coordinator = node("coord", Some("root"), "root", 2, Role::Coordinator, true);
    let plan = policy
        .spawn(&coordinator, "general", None, &agents())
        .expect("coordinator at depth 2 may spawn at depth 3");
    assert_eq!(plan.depth, 3);
    assert_eq!(plan.role, Role::Subagent);
    assert!(plan.spawn_allowed);

    let deep = node("deep", Some("root"), "root", 3, Role::Coordinator, true);
    assert!(matches!(
        policy.spawn(&deep, "general", None, &agents()),
        Err(SpawnError::DepthExceeded { depth: 4, max: 3 })
    ));
}
