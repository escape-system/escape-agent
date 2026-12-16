//! Bubblewrap (`bwrap`) sandbox wrapping and secret-env scrubbing for shell commands.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use tokio::process::Command;

/// Environment variables scrubbed by default before executing untrusted shell
/// steps so API credentials cannot leak via `env` / `printenv`.
pub const DEFAULT_SECRET_SCRUB_ENV: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_GENERATIVE_AI_API_KEY",
    "ANTHROPIC_API_KEY",
    "OPENROUTER_API_KEY",
    "OPENAI_API_KEY",
    "NOUS_API_KEY",
    "GOOGLE_VERTEX_ACCESS_TOKEN",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "OPENCODE_PASSWORD",
    "OPENCODE_SERVER_PASSWORD",
    "AWS_SECRET_ACCESS_KEY",
];

/// Sandboxing policy for child commands executed by [`crate::ShellTool`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellSandboxMode {
    /// No OS namespace sandbox wrapper (legacy default when unconfigured).
    #[default]
    Off,
    /// Require Linux Bubblewrap (`bwrap`); fails cleanly if unavailable.
    Bubblewrap,
    /// Require Bubblewrap (`bwrap`) with `--unshare-net` network isolation.
    BubblewrapNoNet,
    /// Use Bubblewrap when installed and functional, otherwise fall back cleanly.
    Auto,
}

impl ShellSandboxMode {
    /// Parse `"off" | "bwrap" | "bubblewrap" | "offline" | "auto"`.
    #[must_use]
    pub fn from_config_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "false" | "disabled" | "none" => Some(Self::Off),
            "bwrap" | "bubblewrap" | "rw" | "workspace" => Some(Self::Bubblewrap),
            "no-net" | "nonet" | "offline" | "isolated" => Some(Self::BubblewrapNoNet),
            "auto" | "true" | "enabled" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// Probe once whether `/usr/bin/bwrap` / `bwrap` in `PATH` executes cleanly in
/// the current Linux kernel/container namespace setup.
#[must_use]
pub fn bwrap_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        std::process::Command::new("bwrap")
            .args([
                "--ro-bind",
                "/",
                "/",
                "--dev",
                "/dev",
                "--proc",
                "/proc",
                "--",
                "true",
            ])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success())
    })
}

/// Apply optional Bubblewrap sandbox wrapping and secret env scrubbing to a [`Command`].
pub fn build_sandboxed_shell_command(
    shell: &Path,
    shell_args: &[&str],
    command_str: &str,
    workdir: &Path,
    mode: ShellSandboxMode,
    extra_writable: &[PathBuf],
    scrub_secrets: bool,
) -> Result<(Command, bool), String> {
    let use_bwrap = match mode {
        ShellSandboxMode::Off => false,
        ShellSandboxMode::Bubblewrap | ShellSandboxMode::BubblewrapNoNet => {
            if !bwrap_available() {
                return Err(
                    "Shell sandbox mode requires Linux `bwrap` (Bubblewrap), which is unavailable in this environment."
                        .to_owned(),
                );
            }
            true
        }
        ShellSandboxMode::Auto => workdir != Path::new("/") && bwrap_available(),
    };

    let mut process = if use_bwrap {
        let mut cmd = Command::new("bwrap");
        cmd.args([
            "--ro-bind",
            "/",
            "/",
            "--dev",
            "/dev",
            "--proc",
            "/proc",
            "--tmpfs",
            "/tmp",
        ]);
        cmd.arg("--bind").arg(workdir).arg(workdir);

        let mut seen = BTreeSet::new();
        seen.insert(workdir.to_path_buf());
        for path in extra_writable {
            if path.exists() && seen.insert(path.clone()) {
                cmd.arg("--bind").arg(path).arg(path);
            }
        }
        // Mask host credential directories/files inside the read-only root bind
        // unless `workdir` itself is inside that directory.
        let mut masked = BTreeSet::new();
        for secret in host_secret_mask_paths() {
            if !secret.exists()
                || workdir == secret
                || workdir.starts_with(&secret)
                || !masked.insert(secret.clone())
            {
                continue;
            }
            if secret.is_dir() {
                cmd.arg("--tmpfs").arg(&secret);
            } else {
                cmd.args(["--ro-bind", "/dev/null"]).arg(&secret);
            }
        }
        cmd.args(["--die-with-parent", "--new-session"]);
        if mode == ShellSandboxMode::BubblewrapNoNet {
            cmd.arg("--unshare-net");
        }
        cmd.arg("--chdir").arg(workdir);
        cmd.arg("--").arg(shell);
        for arg in shell_args {
            cmd.arg(arg);
        }
        cmd.arg(command_str);
        cmd
    } else {
        let mut cmd = Command::new(shell);
        for arg in shell_args {
            cmd.arg(arg);
        }
        cmd.arg(command_str);
        cmd.current_dir(workdir);
        cmd
    };

    if scrub_secrets {
        for var in DEFAULT_SECRET_SCRUB_ENV {
            process.env_remove(var);
        }
    }
    Ok((process, use_bwrap))
}

fn host_secret_mask_paths() -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    if let Some(ref home) = home {
        paths.push(home.join(".ssh"));
        paths.push(home.join(".aws"));
        paths.push(home.join(".netrc"));
        paths.push(home.join(".config").join("gcloud"));
    }
    let config_dir = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".config")));
    let data_dir = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| home.as_ref().map(|h| h.join(".local").join("share")));
    for base in [config_dir, data_dir].into_iter().flatten() {
        let app_dir = base.join("opencode");
        for name in [
            "antigravity-accounts.json",
            "acp-profiles.json",
            "antigravity-oauth-token",
            "escape.db",
            "opencode-rust.db",
        ] {
            paths.push(app_dir.join(name));
        }
    }
    paths
}
