//! Pure, deterministic network-egress detector for shell and web tool calls.
//!
//! This module emits **best-effort telemetry only** and is **never** a sandbox
//! boundary or a denial rule. Default-allow behavior (`AGENTS.md`) is always
//! preserved.

include!("inspect.rs");
include!("extractors.rs");
include!("tests.rs");
