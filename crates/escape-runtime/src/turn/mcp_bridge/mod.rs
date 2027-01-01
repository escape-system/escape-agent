//! Runtime tool bridge for external agent harnesses (`escape-agent mcp`).
//!
//! Exposes session-scoped orchestration, box, goal, skill, key-health, and
//! (when direct tools are permitted) lane tools over HTTP/CLI while enforcing the
//! exact same Complex Mode root-tool restrictions and permission rules as
//! `escape-runtime`'s native turn loop.

include!("exposure.rs");
include!("dispatch.rs");
