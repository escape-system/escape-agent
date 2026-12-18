//! CLI subcommands for ToS-safe Antigravity ACP management (`escape-agent auth acp`).

use std::io::{IsTerminal, Write as _};
use std::path::Path;

use anyhow::{Context, bail};
use escape_antigravity::acp::{
    AntigravityAcpConfig, AntigravityAcpManager, AntigravityAuthConfig, AntigravityAuthMethod,
};
use tokio::io::{AsyncBufReadExt, BufReader};

use crate::cli::AcpAuthCommand;

pub(crate) fn build_acp_manager(directory: &Path) -> AntigravityAcpManager {
    let state_dir = crate::paths::default_db_path()
        .parent()
        .map_or_else(|| directory.to_path_buf(), Path::to_path_buf);
    let mut cfg = AntigravityAcpConfig::new(state_dir);
    cfg.mcp_bridge_exe = std::env::current_exe().ok();
    AntigravityAcpManager::new(cfg)
}

pub(super) async fn run_acp_auth(
    dir: &Path,
    command: AcpAuthCommand,
    json_mode: bool,
) -> anyhow::Result<()> {
    let mgr = build_acp_manager(dir);
    let result = match command {
        AcpAuthCommand::Status => print_acp_status(&mgr, json_mode).await,
        AcpAuthCommand::Install => run_acp_install(&mgr, json_mode).await,
        AcpAuthCommand::Uninstall => run_acp_uninstall(&mgr, json_mode).await,
        AcpAuthCommand::Login {
            method,
            api_key,
            code,
            project,
            location,
        } => run_acp_login(&mgr, &method, api_key, code, project, location, json_mode).await,
        AcpAuthCommand::Logout => run_acp_logout(&mgr, json_mode).await,
        AcpAuthCommand::Usage => print_acp_usage(&mgr, json_mode).await,
    };
    mgr.shutdown().await;
    result
}

async fn print_acp_status(mgr: &AntigravityAcpManager, json_mode: bool) -> anyhow::Result<()> {
    let status = mgr.status().await;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&status)?);
        return Ok(());
    }
    println!(
        "Antigravity ACP: {}",
        if status.available {
            format!("ready ({})", status.version.as_deref().unwrap_or("unknown"))
        } else {
            "not installed (run `escape-agent auth acp install` or install `agy`)".to_owned()
        }
    );
    if let Some(exe) = status.executable {
        println!("  binary:   {}", exe.display());
    }
    println!("  method:   {}", status.auth_method.as_str());
    println!("  signedIn: {}", status.signed_in);
    println!("  install:  {:?}", status.install.phase);
    Ok(())
}

async fn run_acp_install(mgr: &AntigravityAcpManager, json_mode: bool) -> anyhow::Result<()> {
    let installed = mgr
        .install_runtime()
        .await
        .context("install official Antigravity ACP CLI")?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&installed)?);
    } else {
        println!(
            "Installed Antigravity ACP CLI {} at {}",
            installed.active_version.as_deref().unwrap_or(""),
            installed
                .active_path
                .as_ref()
                .map_or_else(String::new, |p| p.display().to_string())
        );
    }
    Ok(())
}

async fn run_acp_uninstall(mgr: &AntigravityAcpManager, json_mode: bool) -> anyhow::Result<()> {
    let removed = mgr
        .uninstall_runtime()
        .await
        .context("uninstall managed Antigravity ACP CLI")?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&removed)?);
    } else {
        println!("Removed managed Antigravity ACP CLI installation.");
    }
    Ok(())
}

async fn run_acp_login(
    mgr: &AntigravityAcpManager,
    method: &str,
    api_key: Option<String>,
    code: Option<String>,
    project: Option<String>,
    location: Option<String>,
    json_mode: bool,
) -> anyhow::Result<()> {
    let auth_method = parse_auth_method(method)?;
    if project.is_some() || location.is_some() {
        let mut cfg = AntigravityAuthConfig {
            auth_method,
            gcp_project: project.unwrap_or_default(),
            gcp_location: location.unwrap_or_default(),
            ..AntigravityAuthConfig::default()
        };
        if let Some(ref key) = api_key {
            cfg = cfg.with_api_key(key.clone());
        }
        if !auth_method.uses_browser() {
            mgr.configure_auth(cfg).await?;
        }
    }
    let flow = mgr.start_auth(auth_method, api_key).await?;
    if let Some(ref url) = flow.auth_url {
        if !json_mode {
            println!("Open this Google sign-in URL:\n  {url}");
        }
        let final_code = if let Some(c) = code {
            c
        } else {
            if !std::io::stdin().is_terminal() {
                bail!("pass `--code` when stdin is non-interactive");
            }
            eprint!("Paste authorization code or callback URL: ");
            let _ = std::io::stderr().flush();
            let mut lines = BufReader::new(tokio::io::stdin()).lines();
            lines.next_line().await?.unwrap_or_default()
        };
        let done = mgr.submit_auth_code(final_code.trim()).await?;
        if json_mode {
            println!("{}", serde_json::to_string_pretty(&done)?);
        } else {
            println!("Signed into isolated Antigravity ACP profile.");
        }
    } else if json_mode {
        println!("{}", serde_json::to_string_pretty(&flow)?);
    } else {
        println!(
            "Configured Antigravity ACP auth ({}).",
            auth_method.as_str()
        );
    }
    Ok(())
}

async fn run_acp_logout(mgr: &AntigravityAcpManager, json_mode: bool) -> anyhow::Result<()> {
    mgr.logout().await?;
    if json_mode {
        println!("{{\"signedOut\": true}}");
    } else {
        println!("Signed out of isolated Antigravity ACP profile.");
    }
    Ok(())
}

async fn print_acp_usage(mgr: &AntigravityAcpManager, json_mode: bool) -> anyhow::Result<()> {
    let report = mgr.refresh_usage().await?;
    if json_mode {
        println!("{}", serde_json::to_string_pretty(&report)?);
        return Ok(());
    }
    if !report.available {
        println!(
            "Antigravity ACP usage unavailable: {}",
            report.message.as_deref().unwrap_or("unknown")
        );
        return Ok(());
    }
    for w in &report.windows {
        println!(
            "  {} ({}): {:.1}% used{}",
            w.label,
            w.id,
            w.used_percent,
            w.resets_at
                .as_deref()
                .map_or_else(String::new, |r| format!(" — resets {r}"))
        );
    }
    Ok(())
}

fn parse_auth_method(raw: &str) -> anyhow::Result<AntigravityAuthMethod> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "oauth-personal" | "personal" => Ok(AntigravityAuthMethod::OAuthPersonal),
        "oauth-business" | "business" | "enterprise" => Ok(AntigravityAuthMethod::OAuthBusiness),
        "gemini-api-key" | "api-key" | "key" => Ok(AntigravityAuthMethod::GeminiApiKey),
        "agent-platform" | "vertex" => Ok(AntigravityAuthMethod::AgentPlatform),
        other => bail!(
            "unknown ACP auth method '{other}' (expected oauth-personal, oauth-business, gemini-api-key, agent-platform)"
        ),
    }
}
