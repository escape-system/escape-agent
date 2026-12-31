//! Single unified `escape_runtime::HarnessTurnHook` implementation wrapping any
//! [`ExternalAgentDriver`](escape_antigravity::acp::ExternalAgentDriver).

mod events;
mod hook;
mod outcome;
mod permissions;

pub use hook::UnifiedHarnessTurnHook;
