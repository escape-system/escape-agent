use escape_types::message::{AssistantPart, ToolState};

use super::*;

fn ok(name: &str) -> ToolObservation {
    ToolObservation {
        name: name.to_owned(),
        outcome: Observation::Ok,
    }
}

fn err(name: &str, message: &str) -> ToolObservation {
    ToolObservation {
        name: name.to_owned(),
        outcome: Observation::Err(message.to_owned()),
    }
}

fn other(name: &str) -> ToolObservation {
    ToolObservation {
        name: name.to_owned(),
        outcome: Observation::Other,
    }
}

#[test]
fn grants_on_recent_progress() {
    let observations = [ok("read"), err("shell", "boom"), ok("edit")];
    let decision = evaluate_with_policy(&observations, 3, &[], 10, &BudgetPolicy::default());
    assert_eq!(decision.grant, Some(EXTENSION_STEPS));
    assert_eq!(decision.reason, "recent tool progress");
}

#[test]
fn denies_thrashing_on_identical_failures() {
    let observations = [
        err("shell", "command not found: foo"),
        ok("read"),
        err("shell", "command not found: foo"),
        err("shell", "command not found: foo"),
    ];
    let decision = evaluate_with_policy(&observations, 4, &[], 10, &BudgetPolicy::default());
    assert_eq!(decision.grant, None);
    assert_eq!(decision.reason, "repeated identical tool failure");
}

#[test]
fn denies_when_no_tool_calls() {
    let observations = [ok("read")];
    let decision = evaluate_with_policy(&observations, 0, &[], 10, &BudgetPolicy::default());
    assert_eq!(decision.grant, None);
    assert_eq!(decision.reason, "no tool calls in this turn");
}

#[test]
fn denies_when_window_has_no_success() {
    let observations = [
        ok("read"),
        other("glob"),
        other("grep"),
        other("edit"),
        other("read"),
        other("glob"),
        other("grep"),
    ];
    let decision = evaluate_with_policy(&observations, 7, &[], 10, &BudgetPolicy::default());
    assert_eq!(decision.grant, None);
    assert_eq!(decision.reason, "no recent successful tool call");
}

#[test]
fn denies_at_extension_limit() {
    let observations = [ok("read")];
    let grants = [EXTENSION_STEPS; MAX_EXTENSIONS];
    let decision = evaluate_with_policy(&observations, 1, &grants, 100, &BudgetPolicy::default());
    assert_eq!(decision.grant, None);
    assert_eq!(decision.reason, "extension limit reached");
}

#[test]
fn denies_when_ceiling_would_be_exceeded() {
    // Ceiling rule: granted_so_far + EXTENSION_STEPS must not exceed
    // initial_cap * CEILING_FACTOR. At the smallest cap the caller will
    // ever evaluate (MIN_CAP_FOR_EXTENSION), one prior grant already
    // exhausts the headroom:
    //   granted_so_far (15) + EXTENSION_STEPS (15) = 30
    //   initial_cap (10) * CEILING_FACTOR (2)     = 20  => deny.
    // Fixture is const-derived so it cannot drift out of the deny region
    // without this test failing.
    let initial_cap = MIN_CAP_FOR_EXTENSION;
    let grants = [EXTENSION_STEPS];
    let observations = [ok("read"), ok("edit")];
    let decision = evaluate_with_policy(
        &observations,
        2,
        &grants,
        initial_cap,
        &BudgetPolicy::default(),
    );
    assert_eq!(decision.grant, None);
    assert_eq!(decision.reason, "extension ceiling reached");
}

#[test]
fn caller_enforces_min_cap_floor() {
    // Caller contract: the evaluator has no MIN_CAP_FOR_EXTENSION floor of
    // its own. The caller (`run_steps` in `mod.rs`) must refuse to call
    // the evaluator when the current cap is below `MIN_CAP_FOR_EXTENSION`, so
    // small deterministic caps (2, 5) keep the legacy behaviour
    // byte-identical. At the floor itself the evaluator must grant.
    let observations = [ok("read")];
    let decision = evaluate_with_policy(
        &observations,
        1,
        &[],
        MIN_CAP_FOR_EXTENSION,
        &BudgetPolicy::default(),
    );
    assert_eq!(decision.grant, Some(EXTENSION_STEPS));
    assert_eq!(decision.reason, "recent tool progress");
}

#[test]
fn deepening_with_distinct_sequential_failures_is_granted() {
    // A long run with distinct failures early and a recent success must not
    // be denied by the old unbounded thrash scan.
    let mut observations: Vec<ToolObservation> = Vec::new();
    for index in 0..12 {
        observations.push(err("shell", &format!("failure {index}")));
    }
    observations.push(ok("read"));
    observations.push(err("shell", "current failure"));
    observations.push(ok("edit"));
    let decision = evaluate_with_policy(
        &observations,
        observations.len(),
        &[],
        50,
        &BudgetPolicy::default(),
    );
    assert_eq!(decision.grant, Some(EXTENSION_STEPS));
    assert_eq!(decision.reason, "recent tool progress");
}

#[test]
fn configured_policy_changes_grant_size_and_limit() {
    let policy = BudgetPolicy {
        extension_steps: 7,
        max_extensions: 1,
        min_cap: 10,
        thrash_limit: 3,
        window: 5,
        ceiling_factor: 4,
    };
    let decision = evaluate_with_policy(&[ok("read")], 1, &[], 20, &policy);
    assert_eq!(decision.grant, Some(7));
    let denied = evaluate_with_policy(&[ok("read")], 1, &[7], 20, &policy);
    assert_eq!(denied.grant, None);
    assert_eq!(denied.reason, "extension limit reached");
}

#[test]
fn merged_config_reads_step_budget_overrides() {
    let config = serde_json::json!({
        "step_budget": {
            "extension_steps": 9,
            "max_extensions": 3,
            "min_cap": 12,
            "thrash_limit": 2,
            "window": 6,
            "ceiling_factor": 3,
            "extension_steps_bad": "ignored"
        }
    });
    assert_eq!(
        BudgetPolicy::from_merged(&config),
        BudgetPolicy {
            extension_steps: 9,
            max_extensions: 3,
            min_cap: 12,
            thrash_limit: 2,
            window: 6,
            ceiling_factor: 3,
        }
    );
    assert_eq!(
        BudgetPolicy::from_merged(&serde_json::json!({})),
        BudgetPolicy::default()
    );
}

#[test]
fn failing_shell_completed_results_count_as_errors_and_detect_thrashing() {
    use escape_types::message::{ToolPart, ToolTime};
    use serde_json::{Map, json};

    let mut fail_meta = Map::new();
    fail_meta.insert("status".to_owned(), json!("completed"));
    fail_meta.insert("exit".to_owned(), json!(1));

    let part = AssistantPart::Tool(Box::new(ToolPart {
        id: "call_sh".to_owned(),
        name: "shell".to_owned(),
        executed: Some(true),
        native: None,
        time: ToolTime {
            created: 1,
            ran: Some(1),
            completed: Some(2),
        },
        state: ToolState::Completed {
            input: Map::new(),
            content: Vec::new(),
            metadata: Some(fail_meta),
        },
    }));
    let mut observations = Vec::new();
    for _ in 0..3 {
        observe(&mut observations, std::slice::from_ref(&part));
    }
    let decision = evaluate_with_policy(
        &observations,
        3,
        &[],
        MIN_CAP_FOR_EXTENSION,
        &BudgetPolicy::default(),
    );
    assert_eq!(decision.grant, None);
    assert_eq!(decision.reason, "repeated identical tool failure");
}

#[test]
fn distinct_failed_shell_commands_do_not_trip_thrash_limit() {
    use escape_types::message::{ToolPart, ToolTime};
    use serde_json::{Map, json};

    let mut fail_meta = Map::new();
    fail_meta.insert("status".to_owned(), json!("completed"));
    fail_meta.insert("exit".to_owned(), json!(101));

    let mut observations = Vec::new();
    for cmd in ["cargo test alpha", "cargo test beta", "cargo test gamma"] {
        let mut input = Map::new();
        input.insert("command".to_owned(), json!(cmd));
        let part = AssistantPart::Tool(Box::new(ToolPart {
            id: "call_sh".to_owned(),
            name: "shell".to_owned(),
            executed: Some(true),
            native: None,
            time: ToolTime {
                created: 1,
                ran: Some(1),
                completed: Some(2),
            },
            state: ToolState::Completed {
                input,
                content: Vec::new(),
                metadata: Some(fail_meta.clone()),
            },
        }));
        observe(&mut observations, std::slice::from_ref(&part));
    }
    observations.push(ok("edit"));
    let decision = evaluate_with_policy(
        &observations,
        4,
        &[],
        MIN_CAP_FOR_EXTENSION,
        &BudgetPolicy::default(),
    );
    assert_eq!(decision.grant, Some(EXTENSION_STEPS));
}
