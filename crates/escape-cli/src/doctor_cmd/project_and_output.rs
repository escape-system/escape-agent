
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
