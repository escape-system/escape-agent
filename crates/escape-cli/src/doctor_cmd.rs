//! `escape-agent doctor`: read-only toolchain, `RUSTC_WRAPPER`, project,
//! config, and workspace manifest diagnostics.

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

fn inspect_project(
    cwd: &Path,
    env_wrapper: Option<&str>,
    home_dir: Option<&Path>,
) -> ProjectInspection {
    let cargo_toml = fs::read_to_string(cwd.join("Cargo.toml")).ok();
    let is_rust_project = cargo_toml.is_some();
    let has_cargo_lock = cwd.join("Cargo.lock").exists();
    let has_rust_toolchain =
        cwd.join("rust-toolchain.toml").exists() || cwd.join("rust-toolchain").exists();
    let has_clippy_toml = cwd.join("clippy.toml").exists() || cwd.join(".clippy.toml").exists();
    let has_deny_toml = cwd.join("deny.toml").exists();
    let has_justfile = cwd.join("justfile").exists() || cwd.join("Justfile").exists();

    let (has_lints_section, is_workspace, tokio_full_in_lib, edition) = match cargo_toml.as_deref()
    {
        Some(toml) => {
            let lints =
                has_section_prefix(toml, "[lints.") || has_section_prefix(toml, "[workspace.lints");
            let workspace = has_section_prefix(toml, "[workspace]");
            let lib_target =
                has_section_prefix(toml, "[lib]") || cwd.join("src").join("lib.rs").exists();
            let tokio_full = lib_target && has_tokio_full_dependency(toml);
            let edition = extract_edition(toml);
            (lints, workspace, tokio_full, edition)
        }
        None => (false, false, false, None),
    };

    let project_cfg = fs::read_to_string(cwd.join(".cargo").join("config.toml")).ok();
    let home_cfg =
        home_dir.and_then(|home| fs::read_to_string(home.join(".cargo").join("config.toml")).ok());
    let (rustc_wrappers, rustc_wrapper_conflict) =
        detect_rustc_wrapper_conflict(env_wrapper, project_cfg.as_deref(), home_cfg.as_deref());
    let target_bytes = target_dir_bytes(cwd);

    ProjectInspection {
        cwd: cwd.to_string_lossy().into_owned(),
        is_rust_project,
        is_workspace,
        has_cargo_lock,
        has_rust_toolchain,
        has_clippy_toml,
        has_lints_section,
        has_deny_toml,
        has_justfile,
        tokio_full_in_lib,
        edition,
        target_bytes,
        rustc_wrappers,
        rustc_wrapper_conflict,
    }
}

fn detect_rustc_wrapper_conflict(
    env_wrapper: Option<&str>,
    project_cargo_toml: Option<&str>,
    home_cargo_toml: Option<&str>,
) -> (Vec<WrapperSource>, bool) {
    let mut sources = Vec::new();
    let push_source = |out: &mut Vec<WrapperSource>, source: &str, value: &str| {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return;
        }
        let basename = Path::new(trimmed)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(trimmed)
            .to_owned();
        out.push(WrapperSource {
            source: source.to_owned(),
            value: trimmed.to_owned(),
            basename,
        });
    };

    if let Some(env_val) = env_wrapper {
        push_source(&mut sources, "env:RUSTC_WRAPPER", env_val);
    }
    if let Some(val) = extract_build_rustc_wrapper(project_cargo_toml) {
        push_source(&mut sources, "project:.cargo/config.toml", &val);
    }
    if let Some(val) = extract_build_rustc_wrapper(home_cargo_toml) {
        push_source(&mut sources, "home:~/.cargo/config.toml", &val);
    }

    let unique: BTreeSet<&str> = sources.iter().map(|s| s.basename.as_str()).collect();
    let conflict = unique.len() > 1;
    (sources, conflict)
}

fn strip_toml_comment(line: &str) -> &str {
    let mut in_double = false;
    let mut in_single = false;
    let mut escaped = false;
    for (idx, ch) in line.char_indices() {
        if in_double {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_double = false;
            }
        } else if in_single {
            if ch == '\'' {
                in_single = false;
            }
        } else {
            match ch {
                '"' => in_double = true,
                '\'' => in_single = true,
                '#' => return &line[..idx],
                _ => {}
            }
        }
    }
    line
}

fn parse_section_header(trimmed: &str) -> Option<&str> {
    let stripped = trimmed.strip_prefix('[')?;
    if stripped.starts_with('[') {
        return None;
    }
    Some(stripped.split_once(']')?.0.trim())
}

fn strip_quotes(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next()
    } else if let Some(rest) = trimmed.strip_prefix('\'') {
        rest.split('\'').next()
    } else {
        None
    }
}

fn extract_build_rustc_wrapper(toml_text: Option<&str>) -> Option<String> {
    let text = toml_text?;
    let mut current_section = "";
    for raw_line in text.lines() {
        let trimmed = strip_toml_comment(raw_line).trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(section) = parse_section_header(trimmed) {
            current_section = section;
            continue;
        }
        if current_section != "build" && !current_section.is_empty() {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("rustc-wrapper")
            && let Some(after_eq) = rest.trim_start().strip_prefix('=')
            && let Some(val) = strip_quotes(after_eq)
            && !val.trim().is_empty()
        {
            return Some(val.trim().to_owned());
        }
    }
    None
}

fn has_section_prefix(toml: &str, prefix: &str) -> bool {
    toml.lines()
        .any(|line| strip_toml_comment(line).trim_start().starts_with(prefix))
}

fn extract_edition(cargo_toml: &str) -> Option<String> {
    let mut section = "";
    for raw_line in cargo_toml.lines() {
        let trimmed = strip_toml_comment(raw_line).trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(header) = parse_section_header(trimmed) {
            section = header;
            continue;
        }
        if section != "package" && section != "workspace.package" {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("edition")
            && let Some(after_eq) = rest.trim_start().strip_prefix('=')
            && let Some(val) = strip_quotes(after_eq)
        {
            return Some(val.to_owned());
        }
    }
    None
}

fn is_runtime_deps_section(section: &str) -> bool {
    if section == "dependencies" || section == "workspace.dependencies" {
        return true;
    }
    section.starts_with("target.") && section.ends_with(".dependencies")
}

fn is_tokio_subtable_section(section: &str) -> bool {
    let Some(parent) = section.strip_suffix(".tokio") else {
        return false;
    };
    is_runtime_deps_section(parent)
}

fn has_full_feature_token(text: &str) -> bool {
    text.contains("\"full\"") || text.contains("'full'")
}

/// Checks only runtime dependency sections (`[dependencies]`,
/// `[workspace.dependencies]`, `[target.*.dependencies]`, and their `.tokio`
/// sub-tables), ignoring `[dev-dependencies]` and `[build-dependencies]`.
fn has_tokio_full_dependency(cargo_toml: &str) -> bool {
    let mut section = "";
    let mut in_tokio_features_array = false;
    for raw_line in cargo_toml.lines() {
        let trimmed = strip_toml_comment(raw_line).trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some(header) = parse_section_header(trimmed) {
            section = header;
            in_tokio_features_array = false;
            continue;
        }
        if in_tokio_features_array {
            if has_full_feature_token(trimmed) {
                return true;
            }
            if trimmed.contains(']') {
                in_tokio_features_array = false;
            }
            continue;
        }
        if is_runtime_deps_section(section)
            && let Some(rest) = trimmed.strip_prefix("tokio")
            && let Some(after_eq) = rest.trim_start().strip_prefix('=')
            && after_eq.contains("features")
            && has_full_feature_token(after_eq)
        {
            return true;
        }
        if is_tokio_subtable_section(section)
            && let Some(rest) = trimmed.strip_prefix("features")
            && let Some(after_eq) = rest.trim_start().strip_prefix('=')
        {
            if has_full_feature_token(after_eq) {
                return true;
            }
            if after_eq.contains('[') && !after_eq.contains(']') {
                in_tokio_features_array = true;
            }
        }
    }
    false
}

fn print_human(report: &DoctorReport) {
    println!(
        "escape-agent doctor — status: {}",
        report.status.to_uppercase()
    );
    println!(
        "cwd: {} (rust project: {})",
        report.project.cwd, report.project.is_rust_project
    );
    if let Some(bytes) = report.project.target_bytes {
        println!("target/: {bytes} bytes");
    }
    println!("\nCore toolchain:");
    for (name, status) in &report.core {
        let label = status.version.as_deref().unwrap_or("MISSING");
        println!("  - {name}: {label}");
    }
    println!("\nOptional tooling:");
    let summary: Vec<String> = report
        .optional
        .iter()
        .map(|(name, status)| format_tool_summary(name, status))
        .collect();
    println!("  {}", summary.join(", "));
    let rw_label = if report.ripwire.installed {
        let ver = report.ripwire.version.as_deref().unwrap_or("installed");
        format!("yes ({ver})")
    } else {
        "no".to_owned()
    };
    println!(
        "  ripwire: {rw_label} (auto_install={}, managed={})",
        report.ripwire.auto_install_enabled, report.ripwire.managed_path
    );
    println!(
        "\nConfig: {} (exists={}, valid={}, schema_issues={}, diagnostics={})",
        report.config.path,
        report.config.exists,
        report.config.valid,
        report.config.schema_issues.len(),
        report.config.diagnostics.len()
    );
    println!(
        "Workspace manifest: present={}, valid={}",
        report.workspace_manifest.present, report.workspace_manifest.valid
    );
    if !report.blocking.is_empty() {
        println!("\nBLOCKING:");
        for item in &report.blocking {
            println!("  ! {item}");
        }
    }
    if !report.recommendations.is_empty() {
        println!("\nRecommendations:");
        for item in &report.recommendations {
            println!("  * {item}");
        }
    }
}

fn format_tool_summary(name: &str, status: &ToolStatus) -> String {
    if !status.installed {
        return format!("{name}=no");
    }
    match &status.parsed_version {
        Some(ver) => format!("{name}=yes ({ver})"),
        None => format!("{name}=yes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rustc_wrapper_conflict_deduplicates_by_basename() {
        let (same, conflict) = detect_rustc_wrapper_conflict(
            Some("/usr/local/bin/sccache"),
            Some("[build]\nrustc-wrapper = \"sccache\"\n"),
            Some("[build]\nrustc-wrapper = '/opt/bin/sccache'\n"),
        );
        assert_eq!(same.len(), 3);
        assert!(!conflict);

        let (diff, conflict) = detect_rustc_wrapper_conflict(
            Some("kache"),
            Some("[build]\nrustc-wrapper = \"sccache\"\n"),
            None,
        );
        assert_eq!(diff.len(), 2);
        assert!(conflict);

        // Non-[build] sections must not trigger false wrapper detection.
        let (none, conflict) =
            detect_rustc_wrapper_conflict(None, Some("[net]\nrustc-wrapper = \"kache\"\n"), None);
        assert!(none.is_empty());
        assert!(!conflict);
    }

    #[test]
    fn tokio_full_ignores_dev_and_build_dependencies() {
        let dev_only = r#"
[package]
name = "demo"
edition = "2024"

[dev-dependencies]
tokio = { version = "1", features = ["full"] }

[build-dependencies]
tokio = { version = "1", features = ["full"] }
"#;
        assert!(!has_tokio_full_dependency(dev_only));

        let runtime_inline = r#"
[dependencies]
tokio = { version = "1", features = ["rt", "full"] }
"#;
        assert!(has_tokio_full_dependency(runtime_inline));

        let runtime_subtable = r#"
[target.'cfg(unix)'.dependencies.tokio]
version = "1"
features = [
    "macros",
    "full",
]
"#;
        assert!(has_tokio_full_dependency(runtime_subtable));

        let dev_subtable = r#"
[dev-dependencies.tokio]
version = "1"
features = ["full"]
"#;
        assert!(!has_tokio_full_dependency(dev_subtable));
    }

    #[test]
    fn inspect_workspace_manifest_flags_malformed_json_as_blocking() {
        let dir = tempfile::tempdir().unwrap();
        let meta = dir.path().join(".escape-agent");
        fs::create_dir_all(&meta).unwrap();
        fs::write(meta.join("workspace.json"), "{ invalid json").unwrap();

        let manifest = inspect_workspace_manifest(dir.path());
        assert!(manifest.present);
        assert!(!manifest.valid);
        assert!(manifest.error.is_some());

        let (blocking, _, _) = classify_findings(
            &[
                (
                    "rustc".to_owned(),
                    ToolStatus {
                        installed: true,
                        version: Some("rustc 1.90.0".to_owned()),
                        parsed_version: Some("1.90.0".to_owned()),
                    },
                ),
                (
                    "cargo".to_owned(),
                    ToolStatus {
                        installed: true,
                        version: Some("cargo 1.90.0".to_owned()),
                        parsed_version: Some("1.90.0".to_owned()),
                    },
                ),
            ],
            &[],
            &RipwireStatus {
                installed: true,
                path: Some("/usr/bin/ripwire".to_owned()),
                version: Some("0.7.2".to_owned()),
                auto_install_enabled: true,
                managed_path: "/tmp/ripwire".to_owned(),
            },
            &inspect_project(dir.path(), None, None),
            &ConfigInspection {
                path: "/tmp/escape.jsonc".to_owned(),
                exists: false,
                valid: true,
                parse_error: None,
                schema_issues: Vec::new(),
                diagnostics: Vec::new(),
            },
            &manifest,
        );
        assert!(
            blocking
                .iter()
                .any(|b| b.contains("Invalid workspace manifest")),
            "{blocking:?}"
        );
    }
}
