//! Event streaming for a terminal turn: deltas, tool progress, settlement.
//!
//! The live bus is a bounded ring buffer, so it can drop events
//! ([`broadcast::error::RecvError::Lagged`]) or close
//! ([`broadcast::error::RecvError::Closed`]). Neither may be swallowed: the
//! terminal event is what ends the turn, so a dropped terminal would hang the
//! CLI forever and a closed bus would fall through to a success that never
//! happened. Both faults resynchronise from the durable event log instead, and
//! a turn that cannot be confirmed ends in a typed error rather than `Ok(())`.

mod compaction;
mod fault;
mod resync;
mod turn;

#[cfg(test)]
mod tests;

pub(super) use compaction::wait_compaction;
pub(super) use fault::StreamFault;
pub(super) use resync::latest_event_seq;
pub(super) use turn::stream_turn;
