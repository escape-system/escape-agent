//! End-to-end ACP client tests against the hermetic `fake_acp_agent`.
//!
//! No network, no Google account, no real `agy`: the fake speaks ACP v1 over
//! stdio so the client lifecycle, honest identity, permission flow, streaming
//! fan-out, cancellation and error mapping are all exercised deterministically.

#![cfg(unix)]

#[path = "acp/client.rs"]
mod client;
#[path = "acp/common.rs"]
mod common;
#[path = "acp/external_agents.rs"]
mod external_agents;
#[path = "acp/manager.rs"]
mod manager;
#[path = "acp/recovery/mod.rs"]
mod recovery;
