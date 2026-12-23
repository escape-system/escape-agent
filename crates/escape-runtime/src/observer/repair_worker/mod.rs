//! Observer repair worker: session messaging helpers and repair command
//! application.

mod actions;
mod destructive;
mod dispatch;
mod ladder;
mod model_switch;
mod notify;
mod requeue;
mod targets;

use escape_observer::RepairOutcome;

/// The runtime performed the command; `detail` says what it did.
fn applied(detail: String) -> RepairOutcome {
    RepairOutcome {
        applied: true,
        detail: Some(detail),
    }
}

/// The runtime answered and did **not** perform the command. `reason` is the
/// refusal the observer publishes instead of a success.
fn refused(reason: String) -> RepairOutcome {
    RepairOutcome {
        applied: false,
        detail: Some(reason),
    }
}

/// The target settled or changed state while the judge call was in flight;
/// returns budget cleanly without alarming the user.
fn stale(mut reason: String) -> RepairOutcome {
    reason.insert_str(0, "[stale] ");
    RepairOutcome {
        applied: false,
        detail: Some(reason),
    }
}
