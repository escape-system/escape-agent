//! Deterministic stdio MCP server (`escape-agent mcp`) backed by `rmcp`.
//!
//! Implements the Road C inverted-control pattern (`docs/30-tos-safe-harness.md`):
//! human-driven IDE or official desktop sessions connect to this server over
//! stdio rather than letting an autonomous loop drive consumer binaries.

mod bridge;
mod server;
mod workspace;

#[cfg(test)]
mod tests;

use anyhow::Context;
use escape_tools::sandbox::ShellSandboxMode;
use rmcp::service::serve_server;

use crate::cli::McpOptions;

use self::bridge::RuntimeBridgeClient;
pub(crate) use self::server::OpencodeMcpServer;

/// Serve workspace tools over stdio MCP until the host closes the transport.
pub(crate) async fn run_mcp(opts: McpOptions) -> anyhow::Result<()> {
    let sandbox_mode = ShellSandboxMode::from_config_str(&opts.sandbox).with_context(|| {
        format!(
            "invalid --sandbox value {:?}; expected auto, bwrap, no-net, or off",
            opts.sandbox
        )
    })?;
    let bridge = RuntimeBridgeClient::from_options(&opts)?;
    let directory = match opts.directory {
        Some(dir) => dir,
        None => std::env::current_dir().context("resolve current directory")?,
    };
    let server = OpencodeMcpServer::with_options(
        directory,
        opts.read_only,
        opts.no_direct_tools,
        sandbox_mode,
        bridge,
    );
    server.warm_bridge_tools().await;
    let running = serve_server(server, rmcp::transport::stdio())
        .await
        .context("initialize MCP stdio server")?;
    running
        .waiting()
        .await
        .context("wait on MCP stdio server shutdown")?;
    Ok(())
}
