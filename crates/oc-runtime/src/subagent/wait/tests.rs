use super::apply_step_limit;
use serde_json::json;

#[test]
fn step_limit_qualifies_a_completed_envelope() {
    let mut metadata = json!({"state": "completed"});
    let body = apply_step_limit(
        "<subagent state=\"completed\">x</subagent>",
        &mut metadata,
        Some(7),
    );
    assert_eq!(
        metadata,
        json!({"state": "completed", "stepLimit": true, "steps": 7})
    );
    assert!(body.ends_with("\n[step budget exhausted after 7 steps; result may be incomplete]"));
}

#[test]
fn no_step_limit_leaves_the_envelope_untouched() {
    let mut metadata = json!({"state": "completed"});
    assert_eq!(apply_step_limit("x", &mut metadata, None), "x");
    assert_eq!(metadata, json!({"state": "completed"}));
}

#[test]
fn coordinator_timeout_floor_preserves_short_test_budgets() {
    use super::effective_child_timeout;
    use oc_subagents::Role;
    use std::time::Duration;

    assert_eq!(
        effective_child_timeout(Duration::from_secs(3600), Role::Coordinator),
        Duration::from_secs(7200)
    );
    assert_eq!(
        effective_child_timeout(Duration::from_secs(10800), Role::Coordinator),
        Duration::from_secs(10800)
    );
    assert_eq!(
        effective_child_timeout(Duration::from_secs(1), Role::Coordinator),
        Duration::from_secs(1)
    );
    assert_eq!(
        effective_child_timeout(Duration::from_secs(3600), Role::Subagent),
        Duration::from_secs(3600)
    );
}
