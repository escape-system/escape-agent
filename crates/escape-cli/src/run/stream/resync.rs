//! Durable-log resynchronisation after a live-bus fault.

use std::collections::VecDeque;
use std::sync::Arc;

use anyhow::Context;
use escape_server::data::events::from_stored;
use escape_store::Store;
use escape_types::EventEnvelope;
use tokio::time::Instant;

use super::StreamFault;
use super::fault::{BusFault, is_terminal, settled_outcome};

/// Page size of the log scan; the store caps a page at 1000 events.
const PAGE: usize = 1_000;

/// Returns the highest durable sequence recorded for `session_id` (or `0` when
/// the log is empty). Called before enqueuing a new turn so a `Lagged` resync
/// never replays an earlier turn's terminal event.
pub(in crate::run) async fn latest_event_seq(
    store: &Store,
    session_id: &str,
) -> anyhow::Result<i64> {
    let mut cursor = 0_i64;
    loop {
        let batch = store
            .events_after(session_id, cursor, PAGE)
            .await
            .with_context(|| format!("read durable event cursor for {session_id}"))?;
        let Some(last) = batch.last() else {
            return Ok(cursor);
        };
        cursor = last.seq;
        if batch.len() < PAGE {
            return Ok(cursor);
        }
    }
}

/// What to do after the live bus misbehaved.
#[derive(Debug)]
pub(super) enum Recovery {
    /// Durable envelopes to consume before touching the bus again, oldest first.
    /// They go through the same print loop as live events, so a replayed
    /// terminal settles the turn exactly like a delivered one.
    Replay(VecDeque<Arc<EventEnvelope>>),
    /// Nothing durable can end this turn; stop with the cause.
    Stop(StreamFault),
}

/// Durable state a faulted stream resynchronises from.
pub(super) struct Resync<'a> {
    pub(super) store: &'a Store,
    pub(super) directory: &'a str,
    pub(super) session_id: &'a str,
}

impl Resync<'_> {
    /// The durable envelopes after `cursor`, oldest first.
    ///
    /// The cursor is the sequence of the last envelope this stream handled, so
    /// the replay contains exactly the window the bus dropped and never
    /// re-publishes an event that was already printed.
    async fn replay(&self, cursor: i64) -> anyhow::Result<VecDeque<Arc<EventEnvelope>>> {
        let mut queued = VecDeque::new();
        let mut after = cursor;
        loop {
            let batch = self
                .store
                .events_after(self.session_id, after, PAGE)
                .await
                .with_context(|| format!("read the durable log of {}", self.session_id))?;
            let Some(last) = batch.last() else {
                break;
            };
            after = last.seq;
            let count = batch.len();
            queued.extend(
                batch
                    .into_iter()
                    .map(|event| Arc::new(from_stored(event, self.directory))),
            );
            if count < PAGE {
                break;
            }
        }
        Ok(queued)
    }

    /// The stored outcome of the last turn when the session row says it already
    /// settled.
    pub(super) async fn settled(&self) -> anyhow::Result<Option<String>> {
        let session = self
            .store
            .get_session(self.session_id)
            .await
            .with_context(|| format!("read session {}", self.session_id))?;
        Ok(settled_outcome(session.as_ref()))
    }

    /// Decide whether a fault can still be recovered from durable state.
    ///
    /// `deadline` is fixed at the first fault, so repeated faults share one
    /// bounded window instead of extending it.
    pub(super) async fn recover(
        &self,
        cursor: i64,
        fault: BusFault,
        deadline: Instant,
        resyncs: u32,
    ) -> anyhow::Result<Recovery> {
        let queued = self.replay(cursor).await?;
        if queued.iter().any(|event| is_terminal(&event.kind)) {
            return Ok(Recovery::Replay(queued));
        }
        let last_seq = queued
            .back()
            .and_then(|event| event.durable.as_ref())
            .map_or(cursor, |durable| durable.seq);
        match fault {
            // Nothing will ever arrive on a closed bus, so an unconfirmed turn
            // is an error now rather than a wait.
            BusFault::Closed => Ok(Recovery::Stop(StreamFault::BusClosed {
                session: self.session_id.to_owned(),
                last_seq,
                settled: self.settled().await?,
            })),
            // The bus is alive; drain what the log still holds and keep
            // consuming, but not past the shared window.
            BusFault::Lagged(_) if Instant::now() >= deadline => {
                Ok(Recovery::Stop(StreamFault::ResyncBudget {
                    session: self.session_id.to_owned(),
                    last_seq,
                    settled: self.settled().await?,
                    resyncs,
                }))
            }
            BusFault::Lagged(_) => Ok(Recovery::Replay(queued)),
        }
    }
}
