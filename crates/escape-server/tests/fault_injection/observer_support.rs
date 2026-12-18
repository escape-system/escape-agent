//! Observer doubles and durable repair-note helpers shared by the fault suite.

use std::sync::Arc;

use escape_observer::{
    BoxFuture as ObserverFuture, ObserverAction, ObserverConfig, ObserverError, ObserverModel,
    ObserverNotice, ObserverNotifier, ObserverVerdict, Repair, RepairExecutor, RepairKind,
    RepairOutcome,
};
use serde_json::Value;

pub(crate) struct NoopObserverModel;

impl ObserverModel for NoopObserverModel {
    fn judge<'a>(
        &'a self,
        _input: &'a str,
        _cfg: &'a ObserverConfig,
    ) -> ObserverFuture<'a, Result<String, ObserverError>> {
        Box::pin(async { Ok(r#"{"action":"none","reason":"not driven"}"#.to_owned()) })
    }
}

pub(crate) struct NoopNotifier;

impl ObserverNotifier for NoopNotifier {
    fn notify(&self, _event: ObserverNotice) {}
}

pub(crate) fn repair_verdict(target: &str, kind: RepairKind, args: Value) -> ObserverVerdict {
    ObserverVerdict {
        action: ObserverAction::Repair,
        target: Some(target.to_owned()),
        reason: "the target looks stuck".to_owned(),
        message: None,
        repair: Some(Repair {
            kind: Some(kind),
            args,
        }),
        goal_evidence: Vec::new(),
    }
}

pub(crate) async fn apply_repair(
    executor: &Arc<dyn RepairExecutor>,
    target: &str,
    kind: RepairKind,
    args: Value,
) -> RepairOutcome {
    executor
        .apply(&repair_verdict(target, kind, args))
        .await
        .expect("repair verdict answers")
}

pub(crate) async fn observer_note_repairs(
    store: &escape_store::Store,
    session: &str,
) -> Vec<String> {
    let mut rows = store.list_inbox(session).await.expect("inbox");
    let page = store
        .list_messages(escape_store::MessageQuery {
            session_id: session.to_owned(),
            limit: 200,
            order: escape_store::Order::Asc,
            cursor: None,
            kind: None,
        })
        .await
        .expect("messages");
    rows.extend(page.items);
    let mut kinds = Vec::new();
    for row in rows {
        let payload = row.get("payload").unwrap_or(&row);
        if let Some(kind) = payload
            .pointer("/metadata/repair")
            .or_else(|| row.pointer("/metadata/repair"))
            .and_then(Value::as_str)
        {
            kinds.push(kind.to_owned());
        }
    }
    kinds
}
