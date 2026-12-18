use super::*;

fn goal(policy: GoalPolicy) -> GoalSnapshot {
    GoalSnapshot {
        id: "gol_1".to_owned(),
        objective: "make the workspace clippy clean".to_owned(),
        criteria: vec!["no warnings".to_owned(), "tests pass".to_owned()],
        done: 0,
        total: 2,
        status: GoalStatus::Active,
        rounds: 0,
        stalls: 0,
        evidence: Vec::new(),
        wait_until_ms: None,
        wait_started_ms: None,
        last_progress_ms: 0,
        known_ids: vec!["tc_1".to_owned(), "msg_2".to_owned()],
        jobs: Vec::new(),
        unverified_mutations: Vec::new(),
        policy,
    }
}

fn verdict(kind: GoalVerdictKind, evidence: &[&str]) -> GoalVerdict {
    GoalVerdict {
        verdict: Some(kind),
        reason: "judged".to_owned(),
        evidence: evidence.iter().map(|id| (*id).to_owned()).collect(),
        ..GoalVerdict::default()
    }
}

#[test]
fn done_requires_matching_evidence() {
    let goal = goal(GoalPolicy::default());

    let rejected = apply_verdict(&goal, &verdict(GoalVerdictKind::Done, &["tc_404"]), 1_000);
    assert!(!rejected.applied);
    assert_eq!(rejected.goal.status, GoalStatus::Active);
    assert_eq!(rejected.goal.stalls, 1);
    assert!(rejected.reason.contains("evidence"));

    let accepted = apply_verdict(&goal, &verdict(GoalVerdictKind::Done, &["tc_1"]), 1_000);
    assert!(accepted.applied);
    assert_eq!(accepted.goal.status, GoalStatus::Done);
    assert_eq!(accepted.goal.done, 2);
    assert_eq!(accepted.goal.evidence, vec!["tc_1".to_owned()]);

    let empty = apply_verdict(&goal, &verdict(GoalVerdictKind::Done, &[]), 1_000);
    assert!(!empty.applied);
}

#[test]
fn rounds_stalls_and_wait_limits() {
    let round_limited = goal(GoalPolicy {
        max_rounds: 2,
        max_stalls: 10,
        wait_limit_minutes: 30,
    });
    let first = apply_verdict(
        &round_limited,
        &verdict(GoalVerdictKind::Continue, &[]),
        1_000,
    );
    assert_eq!(first.goal.status, GoalStatus::Active);
    let second = apply_verdict(&first.goal, &verdict(GoalVerdictKind::Continue, &[]), 2_000);
    assert_eq!(second.goal.status, GoalStatus::Failed);
    assert!(second.reason.contains("round limit"));

    let stall_limited = goal(GoalPolicy {
        max_rounds: 50,
        max_stalls: 2,
        wait_limit_minutes: 30,
    });
    let one = apply_verdict(&stall_limited, &verdict(GoalVerdictKind::Continue, &[]), 0);
    assert_eq!(one.goal.stalls, 1);
    let two = apply_verdict(&one.goal, &verdict(GoalVerdictKind::Continue, &[]), 0);
    assert_eq!(two.goal.status, GoalStatus::Failed);
    assert!(two.reason.contains("stall limit"));

    let progress = apply_verdict(
        &one.goal,
        &verdict(GoalVerdictKind::Continue, &["tc_1"]),
        5_000,
    );
    assert_eq!(progress.goal.stalls, 0);
    assert_eq!(progress.goal.status, GoalStatus::Active);

    let waiting = goal(GoalPolicy::default());
    let waited = apply_verdict(
        &waiting,
        &GoalVerdict {
            wait_minutes: Some(30),
            ..verdict(GoalVerdictKind::Wait, &[])
        },
        0,
    );
    assert_eq!(waited.goal.status, GoalStatus::Active);
    assert_eq!(waited.goal.wait_until_ms, Some(30 * 60_000));
    let exhausted = apply_verdict(
        &waited.goal,
        &GoalVerdict {
            wait_minutes: Some(30),
            ..verdict(GoalVerdictKind::Wait, &[])
        },
        30 * 60_000,
    );
    assert_eq!(exhausted.goal.status, GoalStatus::Blocked);
    assert!(exhausted.reason.contains("wait limit"));
}

#[test]
fn judge_prompt_lists_criteria_and_outcomes() {
    let goal = goal(GoalPolicy::default());
    let prompt = judge_prompt(
        &goal,
        &[RecentOutcome {
            id: "tc_1".to_owned(),
            tool: "shell".to_owned(),
            outcome: Some("exit 1".to_owned()),
        }],
    );
    assert!(prompt.contains("make the workspace clippy clean"));
    assert!(prompt.contains("no warnings"));
    assert!(prompt.contains("tc_1 [shell]: exit 1"));
    assert!(prompt.contains("\"verdict\""));
}

#[test]
fn judge_prompt_renders_evidence_so_far_as_bullet_list() {
    let mut g = goal(GoalPolicy::default());
    g.evidence = vec!["call_check_1".to_owned(), "msg_org_2".to_owned()];
    let prompt = judge_prompt(&g, &[]);
    assert!(
        prompt.contains("Evidence so far:\n- call_check_1\n- msg_org_2"),
        "expected bullet list of evidence items: {prompt}"
    );
}

#[test]
fn done_rejects_unverified_mutations_even_with_valid_evidence() {
    let mut g = goal(GoalPolicy::default());
    g.jobs.push(GoalJobSummary {
        id: "job_9".to_owned(),
        lane: "cargo:test".to_owned(),
        command: "cargo test -p escape-runtime".to_owned(),
        state: "failed".to_owned(),
        exit: Some(101),
    });
    g.unverified_mutations = vec!["crates/escape-runtime/src/lib.rs".to_owned()];

    let prompt = judge_prompt(&g, &[]);
    assert!(prompt.contains("job_9 [cargo:test|failed exit=101]"));
    assert!(prompt.contains("crates/escape-runtime/src/lib.rs"));

    let rejected = apply_verdict(&g, &verdict(GoalVerdictKind::Done, &["tc_1"]), 1_000);
    assert!(!rejected.applied);
    assert_eq!(rejected.goal.status, GoalStatus::Active);
    assert!(rejected.reason.contains("unverified code changes"));
}

#[test]
fn done_rejects_empty_criteria_shortcut_with_unverified_goal_evidence() {
    let mut g = goal(GoalPolicy::default());
    g.criteria.clear();
    g.total = 0;
    g.done = 0;
    g.evidence = vec!["fabricated_id".to_owned()];

    let rejected = apply_verdict(&g, &verdict(GoalVerdictKind::Done, &[]), 1_000);
    assert!(!rejected.applied);
    assert_eq!(rejected.goal.status, GoalStatus::Active);
}
