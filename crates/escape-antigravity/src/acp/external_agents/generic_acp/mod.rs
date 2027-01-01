//! Real ACP v1 driver for any official external coding agent binary
//! (`claude-agent-acp`, `gemini --experimental-acp`, `copilot --acp`,
//! `kiro-cli acp`, `goose acp`, or ACP Registry entries).
//!
//! Reuses the hardened ACP transport (`RuntimeProcess`, `AcpClient`,
//! `ManagerClientHandler`, `SharedRouterState`, `SessionUpdatePump`, and the
//! shared `escape-agent mcp` bridge builder). Never reads or scrapes vendor
//! OAuth tokens from user home directories.

include!("part_01.rs");
include!("part_02.rs");
include!("part_03.rs");
