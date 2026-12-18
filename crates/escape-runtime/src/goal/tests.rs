use escape_observer::{GoalPolicy, GoalSnapshot, GoalStatus};

use super::render_goal;

fn snapshot() -> GoalSnapshot {
    GoalSnapshot {
        id: "gol_test".to_owned(),
        objective: "Ship it".to_owned(),
        criteria: vec!["build passes".to_owned(), "docs updated".to_owned()],
        done: 1,
        total: 2,
        status: GoalStatus::Active,
        rounds: 3,
        evidence: vec!["msg_one".to_owned()],
        policy: GoalPolicy::default(),
        ..GoalSnapshot::default()
    }
}

#[test]
fn renders_the_documented_block() {
    assert_eq!(
        render_goal(&snapshot()),
        "<goal id=\"gol_test\" status=\"active\" round=\"3\">\n\
         Objective: Ship it\n\
         Criteria:\n\
         1. build passes [done]\n\
         2. docs updated [open]\n\
         Evidence: msg_one\n\
         Next: docs updated\n\
         </goal>"
    );
}

#[test]
fn evidence_is_never_attributed_to_an_individual_criterion() {
    let mut goal = snapshot();
    goal.done = 2;
    goal.evidence = vec!["msg_one".to_owned(), "msg_push".to_owned()];
    let rendered = render_goal(&goal);
    assert!(rendered.contains("1. build passes [done]"), "{rendered}");
    assert!(rendered.contains("2. docs updated [done]"), "{rendered}");
    assert!(!rendered.contains("[done: msg_push]"), "{rendered}");
    assert!(
        rendered.contains("Evidence: msg_one, msg_push"),
        "{rendered}"
    );
}

#[test]
fn escaping_keeps_the_attribute_valid() {
    let mut goal = snapshot();
    goal.id = "gol_\"<x>".to_owned();
    assert!(render_goal(&goal).starts_with("<goal id=\"gol_&quot;&lt;x&gt;\""));
}
