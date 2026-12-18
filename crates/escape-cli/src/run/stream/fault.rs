//! Bus faults, terminal classification and typed stream errors.

use std::fmt;
use std::time::Duration;

use serde_json::Value;

/// Durable events that close a turn.
///
/// This is the same set the print loop returns on. It must stay identical: a
/// resync that accepted a broader set would judge a live turn settled — an
/// automatic compaction, for example, publishes `session.compaction.ended`
/// in the middle of a turn that is still running.
pub(super) const TERMINALS: [&str; 3] = [
    "session.execution.succeeded",
    "session.execution.failed",
    "session.execution.interrupted",
];

/// How long a resynchronisation may take to reach a terminal event.
///
/// It bounds recovery after a bus fault, not a healthy turn: a turn that never
/// loses an event is still allowed to run for as long as it needs.
pub(super) const RESYNC_BUDGET: Duration = Duration::from_secs(300);

/// The way the live bus failed to deliver the rest of a turn.
#[derive(Debug, Clone, Copy)]
pub(super) enum BusFault {
    /// The receiver fell behind and the bus dropped this many events.
    Lagged(u64),
    /// The bus closed; nothing more will ever arrive on it.
    Closed,
}

impl fmt::Display for BusFault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Lagged(skipped) => {
                write!(formatter, "the event bus dropped {skipped} event(s)")
            }
            Self::Closed => formatter.write_str("the event bus closed"),
        }
    }
}

/// A turn the stream could not confirm, named by cause.
///
/// Returned instead of `Ok(())`: an unconfirmed terminal is not a success.
#[derive(Debug)]
pub(in crate::run) enum StreamFault {
    /// The bus closed and no terminal event is durable.
    BusClosed {
        session: String,
        last_seq: i64,
        /// Stored outcome of the last turn, when the session row says it already
        /// settled — which makes the missing terminal a log anomaly, not a hang.
        settled: Option<String>,
    },
    /// A resync never reached a terminal event within [`RESYNC_BUDGET`].
    ResyncBudget {
        session: String,
        last_seq: i64,
        settled: Option<String>,
        resyncs: u32,
    },
}

/// `None` when the row has no recorded outcome or a newer `time.busy`.
pub(super) fn settled_outcome(session: Option<&Value>) -> Option<String> {
    let session = session?;
    let outcome = session.get("outcome").and_then(Value::as_str)?;
    let busy = session
        .pointer("/time/busy")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let idle = session
        .pointer("/time/idle")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    (busy <= idle).then(|| outcome.to_owned())
}

fn settled_clause(settled: Option<&str>) -> String {
    settled.map_or_else(String::new, |outcome| {
        format!(
            "; the session row already recorded a settled turn ({outcome}), so its terminal event \
             is missing from the log"
        )
    })
}

impl fmt::Display for StreamFault {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BusClosed {
                session,
                last_seq,
                settled,
            } => write!(
                formatter,
                "{session}: the event bus closed after durable sequence {last_seq} with no terminal \
                 execution event{}",
                settled_clause(settled.as_deref())
            ),
            Self::ResyncBudget {
                session,
                last_seq,
                settled,
                resyncs,
            } => write!(
                formatter,
                "{session}: no terminal execution event arrived within {}s of resynchronising \
                 ({resyncs} resync attempt(s), last durable sequence {last_seq}){}",
                RESYNC_BUDGET.as_secs(),
                settled_clause(settled.as_deref())
            ),
        }
    }
}

impl std::error::Error for StreamFault {}

pub(super) fn is_terminal(kind: &str) -> bool {
    TERMINALS.contains(&kind)
}
