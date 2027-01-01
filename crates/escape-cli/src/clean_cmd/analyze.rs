use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use anyhow::{Context, bail};
use serde::Serialize;

const DEFAULT_TOP_ARTIFACTS: usize = 20;
const MAX_TOP_ARTIFACTS: usize = 1_000;

#[derive(Debug, Clone)]
struct Artifact {
    path: String,
    bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct ArtifactEntry {
    pub(crate) path: String,
    pub(crate) bytes: u64,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct StaleCrate {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) active_versions: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CleanReport {
    pub(crate) target: String,
    pub(crate) target_exists: bool,
    pub(crate) total_bytes: u64,
    pub(crate) categories: BTreeMap<String, u64>,
    pub(crate) top_artifacts: Vec<ArtifactEntry>,
    pub(crate) cargo_lock_present: bool,
    pub(crate) stale_crates: Vec<StaleCrate>,
}

pub(crate) fn run_clean(
    cwd: Option<PathBuf>,
    _analyze: bool,
    top: usize,
    json: bool,
) -> anyhow::Result<ExitCode> {
    if !(1..=MAX_TOP_ARTIFACTS).contains(&top) {
        bail!("--top must be between 1 and {MAX_TOP_ARTIFACTS}");
    }
    let cwd = match cwd {
        Some(dir) => dir,
        None => std::env::current_dir().context("resolve current directory")?,
    };
    let report = analyze_target(&cwd, top)?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_report(&report);
    }
    Ok(ExitCode::SUCCESS)
}

/// Computes total non-symlink bytes under `<cwd>/target`, returning `None` if
/// `target/` is absent or is a symlink.
pub(crate) fn target_dir_bytes(cwd: &Path) -> Option<u64> {
    let target = cwd.join("target");
    if !is_real_dir(&target).ok()? {
        return None;
    }
    let artifacts = walk_target(&target).ok()?;
    Some(
        artifacts
            .iter()
            .fold(0_u64, |acc, item| acc.saturating_add(item.bytes)),
    )
}

/// Read-only `target/` analysis. Refuses a symlinked `target/` directory and
/// skips any symlink entries encountered while walking.
pub(crate) fn analyze_target(cwd: &Path, top: usize) -> anyhow::Result<CleanReport> {
    let target = cwd.join("target");
    let target_exists = is_real_dir(&target)?;
    let artifacts = if target_exists {
        walk_target(&target)?
    } else {
        Vec::new()
    };

    let mut categories = BTreeMap::from([
        ("deps".to_owned(), 0_u64),
        ("incremental".to_owned(), 0_u64),
        ("build".to_owned(), 0_u64),
        ("doc".to_owned(), 0_u64),
        ("top_level".to_owned(), 0_u64),
        ("other".to_owned(), 0_u64),
    ]);
    let mut total_bytes = 0_u64;
    for artifact in &artifacts {
        let key = categorize_artifact(Path::new(&artifact.path));
        if let Some(bucket) = categories.get_mut(key) {
            *bucket = bucket.saturating_add(artifact.bytes);
        }
        total_bytes = total_bytes.saturating_add(artifact.bytes);
    }

    let (cargo_lock_present, stale_crates) = if target_exists {
        detect_stale_crates(&target, &artifacts, cwd)
    } else {
        (cwd.join("Cargo.lock").is_file(), Vec::new())
    };

    let mut largest = artifacts;
    largest.sort_by(|a, b| b.bytes.cmp(&a.bytes).then_with(|| a.path.cmp(&b.path)));
    largest.truncate(if top == 0 { DEFAULT_TOP_ARTIFACTS } else { top });
    let top_artifacts = largest
        .into_iter()
        .map(|item| ArtifactEntry {
            path: item.path,
            bytes: item.bytes,
        })
        .collect();

    Ok(CleanReport {
        target: target.to_string_lossy().into_owned(),
        target_exists,
        total_bytes,
        categories,
        top_artifacts,
        cargo_lock_present,
        stale_crates,
    })
}

fn is_real_dir(path: &Path) -> anyhow::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            bail!("refusing symlinked target directory: {}", path.display());
        }
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => {
            bail!("target path is not a directory: {}", path.display());
        }
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(err) => Err(err).with_context(|| format!("inspect {}", path.display())),
    }
}

fn walk_target(target: &Path) -> anyhow::Result<Vec<Artifact>> {
    let mut pending = vec![target.to_path_buf()];
    let mut artifacts = Vec::new();
    while let Some(dir) = pending.pop() {
        let entries = fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))?;
        for entry in entries {
            let entry = entry.with_context(|| format!("read entry in {}", dir.display()))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .with_context(|| format!("stat {}", path.display()))?;
            if file_type.is_symlink() {
                continue;
            }
            if file_type.is_dir() {
                pending.push(path);
            } else if file_type.is_file() {
                let meta = entry
                    .metadata()
                    .with_context(|| format!("metadata {}", path.display()))?;
                let relative = path.strip_prefix(target).unwrap_or(&path);
                artifacts.push(Artifact {
                    path: relative.to_string_lossy().replace('\\', "/"),
                    bytes: meta.len(),
                });
            }
        }
    }
    artifacts.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(artifacts)
}

fn categorize_artifact(relative: &Path) -> &'static str {
    for component in relative.parent().unwrap_or(relative).components() {
        match component.as_os_str().to_string_lossy().as_ref() {
            "deps" => return "deps",
            "incremental" => return "incremental",
            "build" => return "build",
            "doc" => return "doc",
            _ => {}
        }
    }
    let components: Vec<_> = relative.components().collect();
    if components.len() == 2
        && matches!(
            components[0].as_os_str().to_string_lossy().as_ref(),
            "debug" | "release"
        )
    {
        let name = components[1].as_os_str().to_string_lossy();
        let hidden = name.starts_with('.');
        let excluded = name == "CACHEDIR.TAG"
            || [".d", ".json", ".lock", ".rmeta"]
                .iter()
                .any(|ext| name.ends_with(ext));
        if !hidden && !excluded {
            return "top_level";
        }
    }
    "other"
}

fn detect_stale_crates(
    target: &Path,
    artifacts: &[Artifact],
    cwd: &Path,
) -> (bool, Vec<StaleCrate>) {
    let lock_path = cwd.join("Cargo.lock");
    let Ok(lock_meta) = fs::symlink_metadata(&lock_path) else {
        return (false, Vec::new());
    };
    if lock_meta.file_type().is_symlink() || !lock_meta.is_file() {
        return (false, Vec::new());
    }
    let Ok(lock_text) = fs::read_to_string(&lock_path) else {
        return (false, Vec::new());
    };
    let locked = parse_locked_versions(&lock_text);
    let stale = dependency_versions(target, artifacts)
        .into_iter()
        .flat_map(|(name, versions)| {
            let active = locked.get(&name).cloned().unwrap_or_default();
            versions
                .into_iter()
                .filter(|version| !active.contains(version))
                .map(|version| StaleCrate {
                    name: name.clone(),
                    version,
                    active_versions: active.clone(),
                })
                .collect::<Vec<_>>()
        })
        .collect();
    (true, stale)
}

fn parse_locked_versions(content: &str) -> BTreeMap<String, Vec<String>> {
    let mut map: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut current_name: Option<String> = None;
    let mut current_version: Option<String> = None;
    let mut in_package = false;

    let flush = |in_pkg: &mut bool,
                 name: &mut Option<String>,
                 version: &mut Option<String>,
                 out: &mut BTreeMap<String, Vec<String>>| {
        if *in_pkg
            && let (Some(n), Some(v)) = (name.take(), version.take())
            && !n.is_empty()
            && !v.is_empty()
        {
            out.entry(n).or_default().push(v);
        }
        *in_pkg = false;
        *name = None;
        *version = None;
    };

    for line in content.lines() {
        let trimmed = line.trim();
        if trimmed == "[[package]]" {
            flush(
                &mut in_package,
                &mut current_name,
                &mut current_version,
                &mut map,
            );
            in_package = true;
            continue;
        }
        if trimmed.starts_with('[') {
            flush(
                &mut in_package,
                &mut current_name,
                &mut current_version,
                &mut map,
            );
            continue;
        }
        if !in_package {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("name")
            && let Some(after_eq) = rest.trim_start().strip_prefix('=')
            && let Some(val) = strip_toml_string(after_eq.trim())
        {
            current_name = Some(val.to_owned());
        } else if let Some(rest) = trimmed.strip_prefix("version")
            && let Some(after_eq) = rest.trim_start().strip_prefix('=')
            && let Some(val) = strip_toml_string(after_eq.trim())
        {
            current_version = Some(val.to_owned());
        }
    }
    flush(
        &mut in_package,
        &mut current_name,
        &mut current_version,
        &mut map,
    );

    for versions in map.values_mut() {
        versions.sort();
        versions.dedup();
    }
    map
}

fn strip_toml_string(value: &str) -> Option<&str> {
    if let Some(rest) = value.strip_prefix('"') {
        rest.split('"').next()
    } else if let Some(rest) = value.strip_prefix('\'') {
        rest.split('\'').next()
    } else {
        None
    }
}

fn dependency_versions(
    target: &Path,
    artifacts: &[Artifact],
) -> BTreeMap<String, BTreeSet<String>> {
    let mut packages: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for artifact in artifacts.iter().filter(|entry| {
        Path::new(&entry.path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("d"))
    }) {
        if !artifact
            .path
            .split('/')
            .any(|component| component == "deps")
        {
            continue;
        }
        let path = target.join(&artifact.path);
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Ok(contents) = fs::read_to_string(&path) else {
            continue;
        };
        scan_depfile_registry_crates(&contents, &mut packages);
    }
    packages
}

fn scan_depfile_registry_crates(contents: &str, packages: &mut BTreeMap<String, BTreeSet<String>>) {
    let normalized = contents.replace('\\', "/");
    let segments: Vec<_> = normalized.split('/').collect();
    for idx in 2..segments.len() {
        if segments[idx - 2] != "registry" || segments[idx - 1] != "src" {
            continue;
        }
        if let Some(raw_pkg) = segments.get(idx + 1) {
            let pkg = raw_pkg
                .split([':', ' ', '\t', '\r', '\n'])
                .next()
                .unwrap_or(raw_pkg);
            if let Some((name, version)) = package_name_version(pkg) {
                packages.entry(name).or_default().insert(version);
            }
        }
    }
}

fn valid_semver(version: &str) -> bool {
    let (without_build, build) = version
        .split_once('+')
        .map_or((version, None), |(base, suffix)| (base, Some(suffix)));
    if build.is_some_and(|val| {
        val.is_empty()
            || !val
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-'))
    }) {
        return false;
    }
    let (core, prerelease) = without_build
        .split_once('-')
        .map_or((without_build, None), |(core, suffix)| (core, Some(suffix)));
    if prerelease.is_some_and(|val| {
        val.is_empty()
            || !val
                .chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-'))
    }) {
        return false;
    }
    core.split('.').count() == 3 && core.split('.').all(|part| part.parse::<u64>().is_ok())
}

fn package_name_version(dir_name: &str) -> Option<(String, String)> {
    for (idx, _) in dir_name.match_indices('-').rev() {
        let version = &dir_name[idx + 1..];
        let name = &dir_name[..idx];
        if !name.is_empty() && valid_semver(version) {
            return Some((name.to_owned(), version.to_owned()));
        }
    }
    None
}

fn print_report(report: &CleanReport) {
    println!("target/ disk usage: {} bytes", report.total_bytes);
    if !report.target_exists {
        println!("  (target directory does not exist)");
        return;
    }
    for (name, bytes) in &report.categories {
        println!("  {name:<12} {bytes:>12} bytes");
    }
    if !report.top_artifacts.is_empty() {
        println!("Largest artifacts:");
        for item in &report.top_artifacts {
            println!("  {:>12} bytes  {}", item.bytes, item.path);
        }
    }
    if !report.cargo_lock_present {
        println!("Note: Cargo.lock not found; skipped stale crate version check.");
    } else if !report.stale_crates.is_empty() {
        println!("Dependency versions missing from Cargo.lock:");
        for entry in &report.stale_crates {
            if entry.active_versions.is_empty() {
                println!("  {} {} (not in Cargo.lock)", entry.name, entry.version);
            } else {
                println!(
                    "  {} {} (active: {})",
                    entry.name,
                    entry.version,
                    entry.active_versions.join(", ")
                );
            }
        }
    }
}
