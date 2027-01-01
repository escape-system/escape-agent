//! Unified external agent driver layer and declarative catalog for
//! subscription-backed coding agent runtimes (official ACP v1 & vendor CLIs).
//!
//! Every runtime (`agy acp`, `claude-agent-acp`, `gemini --experimental-acp`,
//! `copilot --acp`, `kiro-cli acp`, `goose acp`, or ACP Registry entries) flows
//! through [`ExternalAgentDriver`] and [`ExternalAgentHub`], delegating auth and
//! execution strictly to the official vendor CLI binary without scraping tokens.

mod antigravity_driver;
mod codex;
mod driver;
mod generic_acp;
mod lifecycle;
mod registry;

pub use antigravity_driver::AntigravityDriver;
pub use codex::CodexAppServerDriver;
pub use driver::{ExternalAgentDriver, ExternalAgentHub, PrepareExternalSessionRequest};
pub use generic_acp::{GenericAcpConfig, GenericAcpDriver};
pub use lifecycle::{ExternalAgentLifecycleEvent, ExternalAgentLifecycleManager};
pub use registry::{
    antigravity_auth_methods, builtin_external_agents, discover_external_agents,
    parse_acp_registry_descriptors, probe_external_agent,
};

// Re-export the shared MCP bridge configuration target so callers never need a duplicate struct.
pub use super::manager::AcpMcpBridgeTarget;
