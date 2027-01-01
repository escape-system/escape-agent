//! JS sidecar bridge against the fake sidecar binary.
//!
//! No Bun/Node, network or npm is required: the bridge spawns the
//! `escape-plugin-fake-sidecar` test double, which speaks the same newline-framed
//! JSON-RPC 2.0 protocol.

include!("part_01.rs");
include!("part_02.rs");
