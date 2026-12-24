use std::sync::Arc;
use std::time::Duration;

use escape_server::data::events::from_stored;
use escape_store::{NewEvent, NewMessage, NewSession, Store};
use escape_types::{EventEnvelope, EventId};
use tokio::sync::broadcast;
use tokio::time::Instant;

use super::StreamFault;
use super::compaction::wait_compaction_on_bus;
use super::fault::{BusFault, RESYNC_BUDGET, TERMINALS, is_terminal, settled_outcome};
use super::resync::{Recovery, Resync, latest_event_seq};

const SESSION: &str = "ses_streamresync01";

/// A store holding one session, so `events_after` and `get_session` work.
async fn store() -> Store {
    let store = Store::open_memory().await.expect("in-memory store");
    store
        .create_session(NewSession {
            id: SESSION.to_owned(),
            parent_id: None,
            project_id: escape_types::project_id_from_directory("/tmp/stream-resync")
                .as_str()
                .to_owned(),
            directory: "/tmp/stream-resync".to_owned(),
            title: None,
            agent: None,
            model: None,
            metadata: None,
            permissions: None,
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("create session");
    store
}

/// Appends a durable event of `kind` and returns its dense sequence.
async fn append(store: &Store, kind: &str) -> i64 {
    store
        .append_event(NewEvent {
            id: EventId::new().as_str().to_owned(),
            aggregate_id: SESSION.to_owned(),
            kind: kind.to_owned(),
            data: serde_json::json!({ "sessionID": SESSION }),
            durable: true,
            version: 1,
            created: escape_types::now_millis(),
        })
        .await
        .expect("append event")
}

/// The live bus overflows: the receiver observes `Lagged`, and the dropped
/// terminal is recovered from the durable log rather than lost.
///
/// A `capacity` of 1 with two published events is enough: the second one
/// overwrites the first in the ring, so the receiver observably lags.
#[tokio::test]
async fn a_lagged_bus_resynchronises_and_replays_the_dropped_terminal() {
    let store = store().await;
    let (bus, mut rx) = broadcast::channel::<Arc<EventEnvelope>>(1);
    let dropped = append(&store, "session.text.ended").await;
    let terminal = append(&store, "session.execution.succeeded").await;
    for envelope in [
        EventEnvelope::now(
            "session.text.ended",
            serde_json::json!({ "sessionID": SESSION }),
        ),
        EventEnvelope::now(
            "session.execution.succeeded",
            serde_json::json!({ "sessionID": SESSION }),
        ),
    ] {
        bus.send(Arc::new(envelope)).expect("a receiver is alive");
    }

    // The bus really did drop the first event; without this the test would
    // prove nothing.
    let fault = match rx.recv().await {
        Err(broadcast::error::RecvError::Lagged(skipped)) => BusFault::Lagged(skipped),
        Ok(envelope) => panic!("expected to lag, got {envelope:?}"),
        Err(broadcast::error::RecvError::Closed) => panic!("expected a lag, not a close"),
    };
    assert_eq!(dropped + 1, terminal, "sequences are dense");

    let resync = Resync {
        store: &store,
        directory: "/tmp/stream-resync",
        session_id: SESSION,
    };
    // Cursor 0: nothing was handled yet, so the whole turn is replayed —
    // including the terminal the bus dropped.
    let recovery = resync
        .recover(0, fault, Instant::now() + RESYNC_BUDGET, 1)
        .await
        .expect("resync");
    let Recovery::Replay(queued) = recovery else {
        panic!("a lag must replay from the durable log, not stop");
    };
    let kinds: Vec<&str> = queued.iter().map(|event| event.kind.as_str()).collect();
    assert_eq!(
        kinds,
        ["session.text.ended", "session.execution.succeeded"],
        "the replay contains the dropped terminal"
    );
    let seqs: Vec<i64> = queued
        .iter()
        .filter_map(|event| event.durable.as_ref().map(|durable| durable.seq))
        .collect();
    assert_eq!(seqs, [dropped, terminal], "replayed in sequence order");
    assert_eq!(
        from_stored(
            store
                .events_after(SESSION, 0, 10)
                .await
                .expect("read log")
                .remove(1),
            "/tmp/stream-resync"
        )
        .kind,
        queued[1].kind,
        "the replay is the envelope the live bus would have delivered"
    );
}

/// A cursor already past the terminal replays nothing and does not invent a
/// success: the caller keeps consuming the live bus.
#[tokio::test]
async fn a_caught_up_lag_replays_nothing_and_does_not_settle_the_turn() {
    let store = store().await;
    append(&store, "session.text.ended").await;
    let terminal = append(&store, "session.execution.succeeded").await;
    let resync = Resync {
        store: &store,
        directory: "/tmp/stream-resync",
        session_id: SESSION,
    };
    let recovery = resync
        .recover(
            terminal,
            BusFault::Lagged(3),
            Instant::now() + RESYNC_BUDGET,
            1,
        )
        .await
        .expect("resync");
    let Recovery::Replay(queued) = recovery else {
        panic!("a live bus keeps consuming after replaying what the log holds");
    };
    assert!(
        queued.is_empty(),
        "nothing durable follows the cursor, so nothing is replayed: {queued:?}"
    );
}

/// `Closed` with no terminal event is an error naming the cause — never the
/// `Ok(())` the old `break` fell through to.
#[tokio::test]
async fn a_closed_bus_without_a_terminal_event_is_a_typed_error() {
    let store = store().await;
    append(&store, "session.text.ended").await;
    let resync = Resync {
        store: &store,
        directory: "/tmp/stream-resync",
        session_id: SESSION,
    };
    let recovery = resync
        .recover(0, BusFault::Closed, Instant::now() + RESYNC_BUDGET, 1)
        .await
        .expect("resync");
    let Recovery::Stop(StreamFault::BusClosed {
        session,
        last_seq,
        settled,
    }) = recovery
    else {
        panic!("a closed bus with no terminal must stop with a typed error");
    };
    assert_eq!(session, SESSION);
    assert_eq!(last_seq, 1, "it names how far the log was read");
    assert_eq!(
        settled, None,
        "an unconfirmed turn reports no settled outcome"
    );
    let error = anyhow::Error::new(StreamFault::BusClosed {
        session,
        last_seq,
        settled,
    });
    assert_eq!(
        error.to_string(),
        format!(
            "{SESSION}: the event bus closed after durable sequence 1 with no terminal execution \
             event"
        ),
        "the message names the cause instead of reporting success"
    );
}

/// The budget is shared by every fault, so a stream that keeps lagging
/// gives up with a typed error instead of looping forever.
#[tokio::test]
async fn an_exhausted_resync_budget_stops_with_a_typed_error() {
    let store = store().await;
    append(&store, "session.text.ended").await;
    let resync = Resync {
        store: &store,
        directory: "/tmp/stream-resync",
        session_id: SESSION,
    };
    let recovery = resync
        .recover(0, BusFault::Lagged(7), Instant::now(), 4)
        .await
        .expect("resync");
    let Recovery::Stop(fault) = recovery else {
        panic!("an expired budget must stop, not keep waiting");
    };
    let message = fault.to_string();
    assert!(
        message.contains("no terminal execution event arrived within"),
        "the error explains the wait it exhausted: {message}"
    );
    assert!(
        message.contains("4 resync attempt(s)"),
        "the error counts the attempts: {message}"
    );
}

/// A session row that already recorded a settled turn explains a missing
/// terminal instead of hiding it: the error distinguishes a log anomaly
/// from a turn that is still running.
#[tokio::test]
async fn a_settled_session_row_explains_the_missing_terminal() {
    let store = store().await;
    let now = escape_types::now_millis();
    store
        .mark_session_busy(SESSION, now)
        .await
        .expect("mark busy");
    store
        .mark_session_idle_with_reason(SESSION, now + 1, "succeeded", None)
        .await
        .expect("mark idle");
    let resync = Resync {
        store: &store,
        directory: "/tmp/stream-resync",
        session_id: SESSION,
    };
    let session = store.get_session(SESSION).await.expect("session");
    assert_eq!(
        settled_outcome(session.as_ref()).as_deref(),
        Some("succeeded"),
        "an idle row reports its outcome"
    );
    let Recovery::Stop(fault) = resync
        .recover(0, BusFault::Closed, Instant::now() + RESYNC_BUDGET, 1)
        .await
        .expect("resync")
    else {
        panic!("a closed bus without a terminal event must stop");
    };
    assert!(
        fault
            .to_string()
            .contains("already recorded a settled turn"),
        "the error names the missing terminal: {fault}"
    );
}

/// A busy session is not settled: the row must never be read as a terminal.
#[tokio::test]
async fn a_busy_session_row_is_not_treated_as_settled() {
    let store = store().await;
    let now = escape_types::now_millis();
    store
        .mark_session_idle_with_reason(SESSION, now, "succeeded", None)
        .await
        .expect("mark idle");
    store
        .mark_session_busy(SESSION, now + 1)
        .await
        .expect("mark busy");
    let session = store.get_session(SESSION).await.expect("session");
    assert_eq!(
        settled_outcome(session.as_ref()),
        None,
        "a newer time_busy means the turn is still running"
    );
}

/// The resync accepts exactly the terminals the print loop returns on. A
/// mid-turn `session.compaction.ended` must not end the wait, or an
/// auto-compacting turn would be reported as finished while still running.
#[test]
fn only_execution_events_close_a_turn() {
    for kind in TERMINALS {
        assert!(is_terminal(kind), "{kind} closes a turn");
    }
    for kind in [
        "session.compaction.ended",
        "session.compaction.started",
        "session.idle",
        "session.status",
        "session.text.ended",
    ] {
        assert!(!is_terminal(kind), "{kind} does not close a turn");
    }
}

#[tokio::test]
async fn wait_compaction_settles_on_compaction_ended_without_execution_events() {
    let store = store().await;
    let (bus, mut rx) = broadcast::channel::<Arc<EventEnvelope>>(8);
    bus.send(Arc::new(EventEnvelope::now(
        "session.compaction.started",
        serde_json::json!({ "sessionID": SESSION, "inboxID": "msg_cmp_wait1" }),
    )))
    .expect("send started");
    bus.send(Arc::new(EventEnvelope::now(
        "session.compaction.ended",
        serde_json::json!({ "sessionID": SESSION, "inboxID": "msg_cmp_wait1" }),
    )))
    .expect("send ended");

    let outcome = wait_compaction_on_bus(
        &store,
        SESSION,
        &mut rx,
        "msg_cmp_wait1",
        Instant::now() + Duration::from_secs(2),
    )
    .await;
    assert!(outcome.is_ok(), "expected Ok(()), got {outcome:?}");
}

#[tokio::test]
async fn wait_compaction_surfaces_compaction_failed_error() {
    let store = store().await;
    let (bus, mut rx) = broadcast::channel::<Arc<EventEnvelope>>(8);
    bus.send(Arc::new(EventEnvelope::now(
        "session.compaction.failed",
        serde_json::json!({
            "sessionID": SESSION,
            "inboxID": "msg_cmp_wait2",
            "error": { "message": "provider quota exceeded" }
        }),
    )))
    .expect("send failed");

    let error = wait_compaction_on_bus(
        &store,
        SESSION,
        &mut rx,
        "msg_cmp_wait2",
        Instant::now() + Duration::from_secs(2),
    )
    .await
    .expect_err("failed compaction must return error");
    assert!(
        error.to_string().contains("provider quota exceeded"),
        "{error:#}"
    );
}

#[tokio::test]
async fn wait_compaction_ignores_auto_compaction_without_matching_inbox_id() {
    let store = store().await;
    let (bus, mut rx) = broadcast::channel::<Arc<EventEnvelope>>(8);
    // Unrelated auto-compaction emits no `inboxID`.
    bus.send(Arc::new(EventEnvelope::now(
        "session.compaction.ended",
        serde_json::json!({ "sessionID": SESSION }),
    )))
    .expect("send unrelated auto compaction ended");
    bus.send(Arc::new(EventEnvelope::now(
        "session.compaction.failed",
        serde_json::json!({
            "sessionID": SESSION,
            "inboxID": "msg_cmp_target",
            "error": { "message": "target failed" }
        }),
    )))
    .expect("send target failed");

    let error = wait_compaction_on_bus(
        &store,
        SESSION,
        &mut rx,
        "msg_cmp_target",
        Instant::now() + Duration::from_secs(2),
    )
    .await
    .expect_err("must ignore unrelated auto-compaction and surface target failure");
    assert!(error.to_string().contains("target failed"), "{error:#}");
}

#[tokio::test]
async fn wait_compaction_finds_matching_row_beyond_first_page() {
    let store = store().await;
    let base_time = escape_types::now_millis();
    store
        .append_message(NewMessage {
            id: "msg_cmp_old_row".to_owned(),
            session_id: SESSION.to_owned(),
            kind: "compaction".to_owned(),
            data: serde_json::json!({
                "inboxID": "msg_cmp_old",
                "status": "completed",
            }),
            time_created: base_time,
        })
        .await
        .expect("append old compaction");
    for i in 0..205_u32 {
        store
            .append_message(NewMessage {
                id: format!("msg_cmp_newer_row_{i}"),
                session_id: SESSION.to_owned(),
                kind: "compaction".to_owned(),
                data: serde_json::json!({
                    "inboxID": format!("msg_cmp_newer_{i}"),
                    "status": "completed",
                }),
                time_created: base_time + i64::from(i) + 1,
            })
            .await
            .expect("append newer compaction");
    }
    let (_bus, mut rx) = broadcast::channel::<Arc<EventEnvelope>>(4);
    let outcome = wait_compaction_on_bus(
        &store,
        SESSION,
        &mut rx,
        "msg_cmp_old",
        Instant::now() + Duration::from_secs(2),
    )
    .await;
    assert!(
        outcome.is_ok(),
        "expected paginated store lookup to find older compaction: {outcome:?}"
    );
}

#[tokio::test]
async fn latest_event_seq_prevents_replaying_prior_turn_terminal_on_lag() {
    let store = store().await;
    append(&store, "session.text.ended").await;
    let prior_terminal = append(&store, "session.execution.succeeded").await;

    let cursor = latest_event_seq(&store, SESSION)
        .await
        .expect("latest_event_seq");
    assert_eq!(cursor, prior_terminal);

    let next_event = append(&store, "session.text.delta").await;
    let resync = Resync {
        store: &store,
        directory: "/tmp/stream-resync",
        session_id: SESSION,
    };
    let Recovery::Replay(queued) = resync
        .recover(
            cursor,
            BusFault::Lagged(2),
            Instant::now() + RESYNC_BUDGET,
            1,
        )
        .await
        .expect("resync")
    else {
        panic!("expected Replay");
    };
    assert_eq!(queued.len(), 1, "{queued:?}");
    assert_eq!(queued[0].kind, "session.text.delta");
    assert_eq!(queued[0].durable.as_ref().map(|d| d.seq), Some(next_event));
}
