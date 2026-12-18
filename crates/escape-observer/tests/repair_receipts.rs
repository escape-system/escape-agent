//! A repair is only reported as performed when the host confirms it.
//!
//! The engine's only success channel is [`ObserverNotice::Repaired`]; the host
//! (`escape-server::observer_host::BusObserverNotifier`) maps exactly that notice to
//! the `observer_repair` audit row and the `observer.repaired` event. So
//! "no `Repaired` notice" is the testable form of "no audit row and no
//! success event", and it is what these tests assert.
//!
//! Each test also asserts the *state the user sees*: the run result and the
//! repair budget, so a failure cannot hide behind a missing notice.

#[path = "repair_receipts/helpers.rs"]
mod helpers;
#[path = "repair_receipts/receipts.rs"]
mod receipts;
