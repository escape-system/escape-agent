use escape_observer::{ObserverError, RepairOutcome};
use escape_store::{Delivery, NewInbox};
use escape_types::MessageId;
use serde_json::{Value, json};

use crate::support::{Harness, ROOT, append_user, create_child, enqueue_user, wait_for_model};

// ---------------------------------------------------------------------------
// Receipts: the runtime's own verdicts, driven through `RepairChannel`.
//
// These assert the *producer* half of the repair contract that
// `escape-observer/tests/repair_receipts.rs` consumes. Before the receipt landed,
// `ChannelExecutor::apply` returned `applied: true` as soon as the command was
// queued, so every one of these cases was reported to the observer as a repair
// that happened.
// ---------------------------------------------------------------------------

/// A repair verdict shaped like the observer's, for one target.
pub(crate) fn repair_verdict(
    target: &str,
    kind: escape_observer::RepairKind,
    args: Value,
) -> escape_observer::ObserverVerdict {
    escape_observer::ObserverVerdict {
        action: escape_observer::ObserverAction::Repair,
        target: Some(target.to_owned()),
        reason: "the target looks stuck".to_owned(),
        message: None,
        repair: Some(escape_observer::Repair {
            kind: Some(kind),
            args,
        }),
        goal_evidence: Vec::new(),
    }
}

/// Assert the receipt is a refusal that names a reason.
pub(crate) fn assert_refused(outcome: &RepairOutcome, because: &str) {
    assert!(
        !outcome.applied,
        "a repair that did not happen must not report applied: true ({because}): {outcome:?}"
    );
    let detail = outcome
        .detail
        .as_deref()
        .unwrap_or_else(|| panic!("a refusal must carry a reason ({because}): {outcome:?}"));
    assert!(
        !detail.trim().is_empty(),
        "the refusal reason must not be blank ({because})"
    );
}

/// R1: the exact defect from `docs/18-status.md:403-408`.
///
/// A `switch_model` naming a model the catalog cannot run is refused by the
/// runtime. Before the receipt, `apply` answered `applied: true` for it while
/// the model was correctly not persisted — the audit row and
/// `observer.repaired` overstated success.
#[tokio::test]
async fn r1_a_catalog_unknown_switch_model_receipt_is_not_applied() {
    let harness =
        Harness::with_receipts(json!({"observer": {"escalation_model": "test/alpha"}})).await;

    let outcome = harness
        .apply(&repair_verdict(
            ROOT,
            escape_observer::RepairKind::SwitchModel,
            json!({"model": "test/ghost"}),
        ))
        .await
        .expect("the runtime answers a refusal, not an absent answer");

    assert_refused(&outcome, "catalog-unknown model");
    assert!(
        outcome
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("not in the catalog")),
        "the refusal must name the catalog rejection: {outcome:?}"
    );
    // The model was already correctly not persisted; the point is that the
    // receipt now agrees with that.
    let row = harness
        .store
        .get_session(ROOT)
        .await
        .expect("session")
        .expect("root");
    assert_eq!(row["model"]["id"], "alpha");
}

/// R2: `cancel_tool` with nothing to cancel.
///
/// The worker used to log the zero count and return success; the receipt must
/// be `applied: false`.
#[tokio::test]
async fn r2_a_cancel_tool_that_cancelled_nothing_is_not_applied() {
    let harness = Harness::with_receipts(json!({})).await;

    let outcome = harness
        .apply(&repair_verdict(
            "call_never_started",
            escape_observer::RepairKind::CancelTool,
            json!({}),
        ))
        .await
        .expect("the runtime answers a refusal");

    assert_refused(&outcome, "nothing to cancel");
    assert!(
        outcome
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("found no running tool call")),
        "the refusal must say no tool call matched: {outcome:?}"
    );
}

/// R3a: `restart_subagent` on a child with no user prompt to replay.
#[tokio::test]
async fn r3a_a_restart_subagent_without_a_prompt_is_not_applied() {
    let harness = Harness::with_receipts(json!({})).await;
    let child = create_child(&harness, ROOT, "ses_receipt_child", ".").await;

    let outcome = harness
        .apply(&repair_verdict(
            &child,
            escape_observer::RepairKind::RestartSubagent,
            json!({"note": "the child stalled"}),
        ))
        .await
        .expect("the runtime answers a refusal");

    assert_refused(&outcome, "no prompt to replay");
    assert!(
        outcome
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("no user prompt to replay")),
        "the refusal must say why the restart was skipped: {outcome:?}"
    );
}

/// R3b: `repost` with nothing to re-deliver.
#[tokio::test]
async fn r3b_a_repost_without_a_prompt_is_not_applied() {
    let harness = Harness::with_receipts(json!({})).await;

    let outcome = harness
        .apply(&repair_verdict(
            ROOT,
            escape_observer::RepairKind::Repost,
            json!({}),
        ))
        .await
        .expect("the runtime answers a refusal");

    assert_refused(&outcome, "no prompt to re-deliver");
    assert!(
        outcome
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("no user prompt to re-deliver")),
        "the refusal must say why the repost was skipped: {outcome:?}"
    );
}

/// R3c: `repost` while the session already has pending input.
///
/// A different skip path from R3b — the prompt exists, but delivering it would
/// duplicate queued work.
#[tokio::test]
async fn r3c_a_repost_with_pending_input_is_not_applied() {
    let harness = Harness::with_receipts(json!({})).await;
    append_user(&harness, ROOT, "msg_receipt_pending", "latest prompt").await;
    enqueue_user(&harness, ROOT, "already waiting").await;

    let outcome = harness
        .apply(&repair_verdict(
            ROOT,
            escape_observer::RepairKind::Repost,
            json!({}),
        ))
        .await
        .expect("the runtime answers a refusal");

    assert_refused(&outcome, "pending input");
    assert!(
        outcome
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("already has pending input")),
        "the refusal must say the session is not idle: {outcome:?}"
    );
}

/// R4: a repair the runtime really performs still reports success.
///
/// `switch_model` to a catalog model is applied synchronously — the session row
/// is patched and `session.model.selected` is published — so the receipt must
/// stay `applied: true` and be backed by that committed state.
#[tokio::test]
async fn r4_an_applied_switch_model_still_reports_success() {
    let harness = Harness::with_receipts(json!({})).await;

    let outcome = harness
        .apply(&repair_verdict(
            ROOT,
            escape_observer::RepairKind::SwitchModel,
            json!({"model": "test/beta"}),
        ))
        .await
        .expect("the runtime applied the switch");

    assert!(
        outcome.applied,
        "a switch the runtime performed must report success: {outcome:?}"
    );
    assert!(
        outcome
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("switched") && detail.contains("test/beta")),
        "the success detail must name the switch: {outcome:?}"
    );
    wait_for_model(&harness.store, ROOT, "beta").await;
    assert_eq!(
        harness.sink.count("session.model.selected"),
        1,
        "the success receipt must be backed by the published event"
    );
}

/// R4b: a queued compaction is still a success, and a duplicate is refused.
///
/// The runtime owns the durable `compaction` inbox row and the wake-up, so
/// queueing one is a real repair; a second request while the first is queued
/// cannot do anything and must be refused.
#[tokio::test]
async fn r4b_a_queued_compaction_is_applied_and_a_duplicate_is_not() {
    let harness = Harness::with_receipts(json!({})).await;
    // Pre-queue a compaction row without waking the actor, so the guard is
    // observable instead of racing the runner.
    harness
        .store
        .enqueue(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: ROOT.to_owned(),
            kind: "compaction".to_owned(),
            payload: json!({"status": "pending", "reason": "observer"}),
            delivery: Delivery::Queue,
        })
        .await
        .expect("compaction row");

    let outcome = harness
        .apply(&repair_verdict(
            ROOT,
            escape_observer::RepairKind::CompactContext,
            json!({}),
        ))
        .await
        .expect("the runtime answers a refusal");

    assert_refused(&outcome, "a compaction is already queued");
    let queued = harness
        .store
        .list_inbox(ROOT)
        .await
        .expect("inbox")
        .iter()
        .filter(|row| row.get("type").and_then(Value::as_str) == Some("compaction"))
        .count();
    assert_eq!(queued, 1, "the refusal must not queue a second compaction");
}

/// R5: a consumer that drops the receipt without answering is a failure.
///
/// The receiver is dropped before the worker can answer, so `apply` must return
/// `Err` — never a fabricated `applied: true`.
#[tokio::test]
async fn r5_a_dropped_receipt_is_an_executor_error() {
    let (executor, mut repairs) = escape_runtime::RepairChannel::new();
    // Stand in for a worker that dequeues and dies: drop every receipt.
    let drain = tokio::spawn(async move {
        while let Some(mut command) = repairs.recv().await {
            drop(command.take_reply());
        }
    });

    let outcome = executor
        .apply(&repair_verdict(
            ROOT,
            escape_observer::RepairKind::CancelTool,
            json!({"tool": "hang_probe"}),
        ))
        .await;

    drain.abort();
    let error = outcome.expect_err("a receipt that never arrives must not be a success");
    assert!(
        matches!(error, ObserverError::Executor(_)),
        "a dropped receipt must surface as Executor: {error:?}"
    );
    assert!(
        error.to_string().contains("without answering"),
        "the error must say the worker never answered: {error}"
    );
}

/// R5b: no worker at all (receiver dropped up front) is an executor error too.
#[tokio::test]
async fn r5b_a_stopped_worker_is_an_executor_error() {
    let (executor, repairs) = escape_runtime::RepairChannel::new();
    drop(repairs);

    let outcome = executor
        .apply(&repair_verdict(
            ROOT,
            escape_observer::RepairKind::CompactContext,
            json!({}),
        ))
        .await;

    let error = outcome.expect_err("a stopped worker cannot have applied a repair");
    assert!(
        error.to_string().contains("worker is stopped"),
        "the error must say the worker is gone: {error}"
    );
}

/// R6: `request_budget_extension` answers with the grant, not the request.
///
/// A session with no running turn cannot be extended, so the receipt is a
/// refusal naming that — previously the executor's short-circuit answered
/// `applied: true` with `detail: "budget_request"` for every request.
#[tokio::test]
async fn r6_a_budget_extension_without_a_running_turn_is_not_applied() {
    let harness = Harness::with_receipts(json!({})).await;

    let outcome = harness
        .apply(&repair_verdict(
            ROOT,
            escape_observer::RepairKind::RequestBudgetExtension,
            json!({"steps": 5}),
        ))
        .await
        .expect("the runtime answers a refusal");

    assert_refused(&outcome, "no running turn to extend");
    assert!(
        outcome
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("no running turn")),
        "the refusal must name the missing turn: {outcome:?}"
    );
}
