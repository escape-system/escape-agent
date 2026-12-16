//! Observer repair worker: session messaging helpers and repair command
//! application.

mod actions;
mod dispatch;
mod model_switch;
mod notify;

use oc_observer::RepairOutcome;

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
