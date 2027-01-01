//! Runtime discovery, version gating and environment hygiene for the official
//! Antigravity ACP runtime.
//!
//! This module never downloads or executes anything by itself. It resolves a
//! user-configured binary first, then the `agy` CLI on `PATH`, and refuses to
//! start when the runtime is older than the supported minimum. Managed child
//! environments disable the runtime's self-updater and pin loopback addresses
//! in `NO_PROXY` so a local bridge is never sent through an external proxy.

include!("part_01.rs");
include!("part_02.rs");
