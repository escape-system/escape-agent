use escape_subagents::{Limits, MessageError, Policy, Role, SpawnError};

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
