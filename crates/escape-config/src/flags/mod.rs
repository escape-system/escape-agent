//! Session & runtime flag policy (`flags.complex`, `flags.heavy`,
//! `flags.rootTools`, `flags.foreman`).
//!
//! Replaces the ad-hoc `/complex` / `/basic` boolean with structured, gradable
//! flags that govern multi-level subagent orchestration depth, tool access on
//! the root session (`full` / `readonly` / `orchestrator`), multi-instance
//! `foreman` conveyor availability, `heavy` subagent availability, and primary
//! Heavy mode (whole-file untruncated reading + extended step budget).

include!("types.rs");
include!("resolution.rs");
