//! Streaming tests against a local fake server. No real network or keys.

#[path = "stream/support.rs"]
mod support;

#[path = "stream/protocols.rs"]
mod protocols;

#[path = "stream/retries_and_timeouts.rs"]
mod retries_and_timeouts;

#[path = "stream/providers_extended.rs"]
mod providers_extended;
