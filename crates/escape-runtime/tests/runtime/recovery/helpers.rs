//! Shared helpers for the crash-recovery tests.

/// Counts the durable terminal execution events stored for `session`.
pub(super) async fn terminals(store: &escape_store::Store, session: &str) -> Vec<String> {
    let mut after = 0;
    let mut kinds = Vec::new();
    loop {
        let events = store
            .events_after(session, after, 1_000)
            .await
            .expect("events");
        let Some(last) = events.last() else {
            return kinds;
        };
        let seq = last.seq;
        kinds.extend(events.into_iter().map(|event| event.kind).filter(|kind| {
            matches!(
                kind.as_str(),
                "session.execution.succeeded"
                    | "session.execution.failed"
                    | "session.execution.interrupted"
            )
        }));
        after = seq;
    }
}
