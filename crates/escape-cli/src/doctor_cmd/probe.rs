use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::Duration;

use anyhow::Context;
use escape_config::{ConfigService, DiagnosticKind, LoadOptions, load_workspace_manifest};
use futures_util::future::join_all;
use serde::Serialize;
use tokio::process::Command;

use crate::clean_cmd::target_dir_bytes;
use crate::paths::find_ripwire_binary;

const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ToolStatus {
    pub(crate) installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parsed_version: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RipwireStatus {
    pub(crate) installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) version: Option<String>,
    pub(crate) auto_install_enabled: bool,
    pub(crate) managed_path: String,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct WrapperSource {
    pub(crate) source: String,
    pub(crate) value: String,
    pub(crate) basename: String,
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "JSON report schema exposes individual project inspection booleans"
)]
#[derive(Debug, Clone, Serialize)]
pub(crate) struct ProjectInspection {
    pub(crate) cwd: String,
    pub(crate) is_rust_project: bool,
    pub(crate) is_workspace: bool,
    pub(crate) has_cargo_lock: bool,
    pub(crate) has_rust_toolchain: bool,
    pub(crate) has_clippy_toml: bool,
    pub(crate) has_lints_section: bool,
    pub(crate) has_deny_toml: bool,
    pub(crate) has_justfile: bool,
    pub(crate) tokio_full_in_lib: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) edition: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) target_bytes: Option<u64>,
    pub(crate) rustc_wrappers: Vec<WrapperSource>,
    pub(crate) rustc_wrapper_conflict: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ConfigInspection {
    pub(crate) path: String,
    pub(crate) exists: bool,
    pub(crate) valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) parse_error: Option<String>,
    pub(crate) schema_issues: Vec<escape_config::schema::ValidationIssue>,
    pub(crate) diagnostics: Vec<escape_config::Diagnostic>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ManifestInspection {
    pub(crate) present: bool,
    pub(crate) valid: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) repos: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) services: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct DoctorReport {
    pub(crate) status: String,
    pub(crate) exit_code: u8,
    pub(crate) has_blocking: bool,
    pub(crate) core: Vec<(String, ToolStatus)>,
    pub(crate) optional: Vec<(String, ToolStatus)>,
    pub(crate) ripwire: RipwireStatus,
    pub(crate) project: ProjectInspection,
    pub(crate) config: ConfigInspection,
    pub(crate) workspace_manifest: ManifestInspection,
    pub(crate) blocking: Vec<String>,
    pub(crate) degraded: Vec<String>,
    pub(crate) recommendations: Vec<String>,
}

pub(crate) async fn run_doctor(cwd: Option<PathBuf>, json: bool) -> anyhow::Result<ExitCode> {
    let cwd = match cwd {
        Some(dir) => dir,
        None => std::env::current_dir().context("resolve current directory")?,
    };
    let report = collect_report(&cwd).await;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_human(&report);
    }
    Ok(ExitCode::from(report.exit_code))
}

async fn collect_report(cwd: &Path) -> DoctorReport {
    let core_specs: &[(&str, &str, &[&str])] = &[
        ("rustc", "rustc", &["--version"]),
        ("cargo", "cargo", &["--version"]),
        ("rustfmt", "rustfmt", &["--version"]),
        ("clippy", "cargo", &["clippy", "--version"]),
    ];
    let optional_specs: &[(&str, &str, &[&str])] = &[
        ("mold", "mold", &["--version"]),
        ("lld", "ld.lld", &["--version"]),
        ("kache", "kache", &["--version"]),
        ("sccache", "sccache", &["--version"]),
        ("cargo-steward", "cargo", &["steward", "--version"]),
        ("cargo-gc", "cargo", &["gc", "--version"]),
        ("cargo-nextest", "cargo", &["nextest", "--version"]),
        ("cargo-deny", "cargo", &["deny", "--version"]),
        ("cargo-audit", "cargo", &["audit", "--version"]),
        ("cargo-machete", "cargo", &["machete", "--version"]),
        ("just", "just", &["--version"]),
    ];

    let core_fut =
        join_all(core_specs.iter().map(|&(name, cmd, args)| async move {
            (name.to_owned(), probe_tool(cmd, args).await)
        }));
    let opt_fut =
        join_all(optional_specs.iter().map(|&(name, cmd, args)| async move {
            (name.to_owned(), probe_tool(cmd, args).await)
        }));
    let ripwire_fut = probe_ripwire();
    let (core, optional, ripwire) = tokio::join!(core_fut, opt_fut, ripwire_fut);

    let env_wrapper = std::env::var("RUSTC_WRAPPER").ok();
    let home = resolve_home_dir();
    let project = inspect_project(cwd, env_wrapper.as_deref(), home.as_deref());
    let config = inspect_config(cwd);
    let workspace_manifest = inspect_workspace_manifest(cwd);

    let (blocking, degraded, recommendations) = classify_findings(
        &core,
        &optional,
        &ripwire,
        &project,
        &config,
        &workspace_manifest,
    );

    let is_blocking = !blocking.is_empty();
    DoctorReport {
        status: if is_blocking {
            "blocking"
        } else if !degraded.is_empty() {
            "degraded"
        } else {
            "ok"
        }
        .to_owned(),
        exit_code: if is_blocking { 2 } else { 0 },
        has_blocking: is_blocking,
        core,
        optional,
        ripwire,
        project,
        config,
        workspace_manifest,
        blocking,
        degraded,
        recommendations,
    }
}

fn classify_findings(
    core: &[(String, ToolStatus)],
    optional: &[(String, ToolStatus)],
    ripwire: &RipwireStatus,
    project: &ProjectInspection,
    config: &ConfigInspection,
    manifest: &ManifestInspection,
) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut blocking = Vec::new();
    let mut degraded = Vec::new();
    let mut recommendations = Vec::new();

    for name in ["rustc", "cargo"] {
        let ok = core
            .iter()
            .find(|(k, _)| k == name)
            .is_some_and(|(_, v)| v.installed);
        if !ok {
            blocking.push(format!(
                "Missing core Rust tool `{name}`. Install via rustup."
            ));
        }
    }
    for name in ["rustfmt", "clippy"] {
        let ok = core
            .iter()
            .find(|(k, _)| k == name)
            .is_some_and(|(_, v)| v.installed);
        if !ok {
            degraded.push(format!("core.{name}"));
        }
    }
    if project.rustc_wrapper_conflict {
        let joined: Vec<String> = project
            .rustc_wrappers
            .iter()
            .map(|w| format!("{}={}", w.source, w.value))
            .collect();
        blocking.push(format!(
            "Conflicting RUSTC_WRAPPER configuration across sources ({}). Keep only one wrapper.",
            joined.join(", ")
        ));
    }
    if !config.valid {
        if let Some(err) = &config.parse_error {
            blocking.push(format!(
                "Invalid Escape Agent config ({}): {err}",
                config.path
            ));
        }
        for diag in &config.diagnostics {
            if matches!(diag.kind, DiagnosticKind::Invalid | DiagnosticKind::Io) {
                let src = diag.source.as_deref().unwrap_or("<inline>");
                blocking.push(format!(
                    "Config diagnostic ({src} {}): {}",
                    diag.path, diag.message
                ));
            }
        }
    }
    if !config.schema_issues.is_empty() {
        degraded.push(format!(
            "config.schema ({} issue(s) in {})",
            config.schema_issues.len(),
            config.path
        ));
        recommendations
            .push("Run `escape-agent config check` to inspect schema issues.".to_owned());
    }
    if !manifest.valid {
        let detail = manifest
            .error
            .as_deref()
            .unwrap_or("manifest validation failed");
        blocking.push(format!("Invalid workspace manifest: {detail}"));
    }

    for (name, info) in optional {
        if !info.installed {
            degraded.push(format!("optional.{name}"));
        }
    }
    if !ripwire.installed {
        degraded.push("optional.ripwire".to_owned());
    }

    if project.is_rust_project {
        if !project.has_clippy_toml {
            recommendations.push("Add clippy.toml for consistent Rust lint rules.".to_owned());
        }
        if !project.has_lints_section {
            recommendations.push("Add [lints] or [workspace.lints] to Cargo.toml.".to_owned());
        }
        if !project.has_deny_toml {
            recommendations
                .push("Consider deny.toml + cargo-deny for supply-chain checks.".to_owned());
        }
        if project.tokio_full_in_lib {
            recommendations.push(
                "Library crate enables tokio features=[\"full\"]; trim to required features."
                    .to_owned(),
            );
        }
        if let Some(edition) = &project.edition
            && edition != "2024"
        {
            recommendations.push(format!(
                "Cargo.toml uses edition = \"{edition}\"; consider upgrading to edition = \"2024\"."
            ));
        }
    }

    (blocking, degraded, recommendations)
}

async fn probe_tool(program: &str, args: &[&str]) -> ToolStatus {
    let mut cmd = Command::new(program);
    cmd.args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let Ok(Ok(output)) = tokio::time::timeout(PROBE_TIMEOUT, cmd.output()).await else {
        return ToolStatus {
            installed: false,
            version: None,
            parsed_version: None,
        };
    };
    if !output.status.success() {
        return ToolStatus {
            installed: false,
            version: None,
            parsed_version: None,
        };
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    let first_line = stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_owned);
    let parsed_version = first_line
        .as_deref()
        .and_then(version_token)
        .map(str::to_owned);
    ToolStatus {
        installed: true,
        version: first_line,
        parsed_version,
    }
}

async fn probe_ripwire() -> RipwireStatus {
    let managed = escape_tools::code_map::managed_ripwire_path();
    let auto_install = escape_tools::code_map::auto_install_enabled();
    let Some(path) = find_ripwire_binary() else {
        return RipwireStatus {
            installed: false,
            path: None,
            version: None,
            auto_install_enabled: auto_install,
            managed_path: managed.to_string_lossy().into_owned(),
        };
    };
    let status = probe_tool(&path.to_string_lossy(), &["--version"]).await;
    RipwireStatus {
        installed: true,
        path: Some(path.to_string_lossy().into_owned()),
        version: status.parsed_version.or(status.version),
        auto_install_enabled: auto_install,
        managed_path: managed.to_string_lossy().into_owned(),
    }
}

fn version_token(output: &str) -> Option<&str> {
    output.split_ascii_whitespace().find(|token| {
        let trimmed = token.strip_prefix('v').unwrap_or(token);
        let (number, suffix) = match trimmed.split_once(['-', '+']) {
            Some((_, "")) => return false,
            Some(pair) => pair,
            None => (trimmed, ""),
        };
        token.len() <= 64
            && number.contains('.')
            && number
                .split('.')
                .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'+'))
    })
}

fn resolve_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .or_else(|| {
            if cfg!(windows) {
                std::env::var_os("USERPROFILE").filter(|v| !v.is_empty())
            } else {
                None
            }
        })
        .map(PathBuf::from)
}

fn inspect_config(cwd: &Path) -> ConfigInspection {
    match ConfigService::load(LoadOptions::new(cwd)) {
        Ok(service) => {
            let path = service.target_write_path();
            let exists = path.exists();
            let mut parse_error = None;
            let mut schema_issues = Vec::new();
            if exists {
                match fs::read_to_string(&path) {
                    Ok(text) => match escape_config::schema::validate_jsonc_str(&text) {
                        Ok(issues) => schema_issues = issues,
                        Err(err) => parse_error = Some(err),
                    },
                    Err(err) => parse_error = Some(err.to_string()),
                }
            }
            let diagnostics = service.diagnostics();
            let has_fatal_diag = diagnostics
                .iter()
                .any(|d| matches!(d.kind, DiagnosticKind::Invalid | DiagnosticKind::Io));
            ConfigInspection {
                path: path.to_string_lossy().into_owned(),
                exists,
                valid: parse_error.is_none() && !has_fatal_diag,
                parse_error,
                schema_issues,
                diagnostics,
            }
        }
        Err(err) => ConfigInspection {
            path: cwd.to_string_lossy().into_owned(),
            exists: false,
            valid: false,
            parse_error: Some(err.to_string()),
            schema_issues: Vec::new(),
            diagnostics: Vec::new(),
        },
    }
}

fn inspect_workspace_manifest(cwd: &Path) -> ManifestInspection {
    match load_workspace_manifest(cwd) {
        Ok(manifest) => {
            let present = manifest.manifest_path.is_some();
            ManifestInspection {
                present,
                valid: true,
                path: manifest
                    .manifest_path
                    .map(|p| p.to_string_lossy().into_owned()),
                repos: present.then_some(manifest.repos.len()),
                services: present.then_some(manifest.services.len()),
                error: None,
            }
        }
        Err(err) => ManifestInspection {
            present: true,
            valid: false,
            path: None,
            repos: None,
            services: None,
            error: Some(err.to_string()),
        },
    }
}
