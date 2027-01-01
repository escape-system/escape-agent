//! Provider retry policy.
//!
//! Exponential 2 s → 10 s per gap, 10 attempts, optional jitter, and a
//! provider-requested `retry-after` capped at 60 s. Timeout retries are
//! counted separately because a timed-out attempt has already waited.
//!
//! A server hint is a floor, never a ceiling: the delay is
//! `max(backoff, retry_after)`, so jitter can spread our own backoff but can
//! never shorten the wait the provider asked for.

include!("part_01.rs");
include!("part_02.rs");
