//! `escape_runtime::HarnessTurnHook` implementation delegating `"antigravity-acp"`
//! chat turns to [`AntigravityAcpManager`](escape_antigravity::acp::AntigravityAcpManager)
//! without bypassing `agy acp`'s own agent loop, tools, or isolated OAuth state
//! (`docs/31-antigravity-acp.md`).

mod events;
mod hook;
mod outcome;
mod permissions;

pub use hook::AntigravityAcpTurnHook;
