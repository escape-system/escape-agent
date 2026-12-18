//! Post-edit graph radar (`situational_awareness` / `quality_delta` / native
//! affected tests) and graph-partitioned task slicing (`explore(partition=N)`).

mod parse;
mod partition;

use std::fmt::Write as _;
use std::path::Path;
use std::time::Duration;

pub(crate) use parse::extract_test_paths;
use parse::{populate_from_quality_delta, populate_from_situational_awareness};
pub use partition::{
    PartitionSlice, PartitionedTask, partition_task, partition_task_with_precision,
};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::graph_ops::parse_mcp_json_text;
use super::native_index::native_affected_tests_for_files;
use super::precision::discover_scip_index;
use super::ripwire::find_ripwire_binary;
use super::ripwire_mcp::call_mcp_tool_with_scip;
use crate::ToolContext;

/// Fast timeout for non-blocking post-edit radar queries.
pub const DEFAULT_EDIT_RADAR_TIMEOUT_MS: u64 = 2_500;

/// Structured post-edit / pre-verification graph radar findings.
#[derive(Debug, Clone, Default)]
pub struct EditRadarReport {
    pub suggested_tests: Vec<String>,
    pub forgotten_partners: Vec<String>,
    pub contract_warnings: Vec<String>,
    pub blast_radius_files: Vec<String>,
    pub regressions: Vec<String>,
}

impl EditRadarReport {
    #[must_use]
    pub fn is_actionable(&self) -> bool {
        !self.suggested_tests.is_empty()
            || !self.forgotten_partners.is_empty()
            || !self.contract_warnings.is_empty()
            || !self.regressions.is_empty()
    }

    /// Render a compact XML/text supplement when actionable signals exist.
    #[must_use]
    pub fn render_text(&self) -> Option<String> {
        if !self.is_actionable() {
            return None;
        }
        let mut out = String::from("<post_edit_radar>\n");
        if !self.contract_warnings.is_empty() {
            let _ = writeln!(
                out,
                "contract_warnings: {}",
                self.contract_warnings.join("; ")
            );
        }
        if !self.forgotten_partners.is_empty() {
            let _ = writeln!(
                out,
                "forgotten_cochange_partners: {}",
                self.forgotten_partners.join(", ")
            );
        }
        if !self.suggested_tests.is_empty() {
            let _ = writeln!(out, "tests_to_run: {}", self.suggested_tests.join(", "));
        }
        if !self.regressions.is_empty() {
            let _ = writeln!(out, "quality_delta: {}", self.regressions.join("; "));
        }
        if !self.blast_radius_files.is_empty() {
            let _ = writeln!(
                out,
                "top_blast_radius: {}",
                self.blast_radius_files.join(", ")
            );
        }
        out.push_str("</post_edit_radar>");
        Some(out)
    }

    #[must_use]
    pub fn to_metadata(&self) -> Option<Value> {
        if !self.is_actionable() && self.blast_radius_files.is_empty() {
            return None;
        }
        Some(json!({
            "tests_to_run": self.suggested_tests,
            "forgotten_partners": self.forgotten_partners,
            "contract_warnings": self.contract_warnings,
            "blast_radius_files": self.blast_radius_files,
            "regressions": self.regressions,
        }))
    }
}

/// Collect post-edit graph intelligence (impacted tests, forgotten co-change
/// partners, blast radius) for `changed_files` using warm `ripwire --mcp` when
/// available or cached pure-Rust fallback.
pub async fn collect_post_edit_radar(
    root: &Path,
    changed_files: &[String],
    include_quality_delta: bool,
) -> EditRadarReport {
    let mut report = EditRadarReport::default();
    if changed_files.is_empty() {
        return report;
    }
    let root = &resolve_radar_root(root, changed_files);
    let changed_files: Vec<String> = changed_files
        .iter()
        .map(|file| {
            let path = Path::new(file);
            if path.is_absolute() {
                path.strip_prefix(root)
                    .map_or_else(|_| file.clone(), rel_string)
            } else {
                file.clone()
            }
        })
        .collect();
    let changed_files = &changed_files;

    let timeout = Duration::from_millis(DEFAULT_EDIT_RADAR_TIMEOUT_MS);
    let cancel = CancellationToken::new();
    let mut got_mcp = false;

    if let Some(binary) = find_ripwire_binary() {
        let scip = discover_scip_index(root);
        let csv = changed_files.join(",");
        if let Ok(out) = call_mcp_tool_with_scip(
            &binary,
            root,
            scip.as_deref(),
            &cancel,
            timeout,
            "situational_awareness",
            &json!({
                "path": root,
                "files": csv,
                "limit": 10,
            }),
        )
        .await
            && let Some(val) = parse_mcp_json_text(&out.text)
        {
            got_mcp = true;
            populate_from_situational_awareness(&val, &mut report);
        }

        if include_quality_delta
            && let Ok(out) = call_mcp_tool_with_scip(
                &binary,
                root,
                scip.as_deref(),
                &cancel,
                timeout,
                "quality_delta",
                &json!({ "path": root }),
            )
            .await
            && let Some(val) = parse_mcp_json_text(&out.text)
        {
            populate_from_quality_delta(&val, &mut report);
        }
    }

    if !got_mcp || report.suggested_tests.is_empty() {
        let ctx = ToolContext {
            session_id: "radar".to_string(),
            directory: root.clone(),
            cwd: root.clone(),
            cancel: None,
            whole_read: false,
        };
        let native_tests = native_affected_tests_for_files(&ctx, root, changed_files);
        for t in native_tests {
            if !report.suggested_tests.contains(&t) {
                report.suggested_tests.push(t);
            }
        }
    }

    scope_report_to_root(&mut report, root);
    report
}

fn resolve_radar_root(root: &Path, changed_files: &[String]) -> std::path::PathBuf {
    resolve_radar_root_for(root, Path::new("/root"), changed_files)
}

fn resolve_radar_root_for(
    root: &Path,
    bare_root: &Path,
    changed_files: &[String],
) -> std::path::PathBuf {
    if root != bare_root {
        return root.to_path_buf();
    }
    for file in changed_files {
        let path = Path::new(file);
        let abs = if path.is_absolute() {
            path.to_path_buf()
        } else {
            root.join(path)
        };
        let start = abs.parent().unwrap_or(&abs);
        let mut marker_candidate = None;
        for ancestor in start.ancestors() {
            if ancestor.join(".git").exists() {
                return ancestor.to_path_buf();
            }
            if marker_candidate.is_none() && has_repo_marker(ancestor) {
                marker_candidate = Some(ancestor.to_path_buf());
            }
        }
        if let Some(candidate) = marker_candidate {
            return candidate;
        }
    }
    root.to_path_buf()
}

fn has_repo_marker(dir: &Path) -> bool {
    dir.join("Cargo.toml").is_file()
        || dir.join("pyproject.toml").is_file()
        || dir.join("package.json").is_file()
}

fn scope_report_to_root(report: &mut EditRadarReport, root: &Path) {
    let root_name = root.file_name().and_then(|name| name.to_str());
    for list in [
        &mut report.suggested_tests,
        &mut report.forgotten_partners,
        &mut report.blast_radius_files,
    ] {
        let mut kept = Vec::with_capacity(list.len());
        for item in list.drain(..) {
            let trimmed = item.trim();
            if trimmed.is_empty() {
                continue;
            }
            let path = Path::new(trimmed);
            let rel = if path.is_absolute() {
                match path.strip_prefix(root) {
                    Ok(rel) => rel_string(rel),
                    Err(_) => continue,
                }
            } else {
                let normalized = rel_string(path);
                if normalized.is_empty()
                    || normalized == ".."
                    || normalized.starts_with("../")
                    || normalized.contains("/../")
                {
                    continue;
                }
                let stripped = if let Some(name) = root_name
                    && normalized.starts_with(&format!("{name}/"))
                {
                    normalized[name.len() + 1..].to_owned()
                } else {
                    normalized
                };
                if first_component_is_sibling_repo(root, &stripped) {
                    continue;
                }
                stripped
            };
            if !kept.iter().any(|existing| existing == &rel) {
                kept.push(rel);
            }
        }
        *list = kept;
    }
}

fn first_component_is_sibling_repo(root: &Path, rel: &str) -> bool {
    let Some(first) = rel.split('/').next().filter(|part| !part.is_empty()) else {
        return false;
    };
    if rel == first {
        return false;
    }
    let Some(parent) = root.parent() else {
        return false;
    };
    let sibling = parent.join(first);
    sibling != root && sibling.is_dir() && has_repo_marker(&sibling)
}

fn rel_string(path: &Path) -> String {
    path.components()
        .filter_map(|component| match component {
            std::path::Component::Normal(part) => Some(part.to_string_lossy().into_owned()),
            std::path::Component::ParentDir => Some("..".to_owned()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("/")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scopes_report_paths_to_repo_root_and_filters_sibling_repo_tests() {
        let dir = tempfile::tempdir().unwrap();
        let repo_a = dir.path().join("repo_a");
        let repo_b = dir.path().join("repo_b");
        std::fs::create_dir_all(&repo_a).unwrap();
        std::fs::create_dir_all(&repo_b).unwrap();
        std::fs::write(repo_a.join("Cargo.toml"), "[package]\n").unwrap();
        std::fs::write(repo_b.join("Cargo.toml"), "[package]\n").unwrap();
        let mut report = EditRadarReport {
            suggested_tests: vec![
                "tests/a_test.rs".to_owned(),
                "repo_a/tests/a_test.rs".to_owned(),
                "repo_b/tests/b_test.rs".to_owned(),
                "../outside.rs".to_owned(),
                repo_b
                    .join("tests/b_test.rs")
                    .to_string_lossy()
                    .into_owned(),
            ],
            forgotten_partners: vec![repo_b.join("src/b.rs").to_string_lossy().into_owned()],
            contract_warnings: Vec::new(),
            blast_radius_files: vec!["src/a.rs".to_owned()],
            regressions: Vec::new(),
        };
        scope_report_to_root(&mut report, &repo_a);
        assert_eq!(report.suggested_tests, vec!["tests/a_test.rs".to_owned()]);
        assert!(report.forgotten_partners.is_empty());
        assert_eq!(report.blast_radius_files, vec!["src/a.rs".to_owned()]);
    }

    #[test]
    fn root_cwd_resolves_to_nearest_repo_marker_for_radar() {
        let dir = tempfile::tempdir().expect("temp home");
        let repo = dir.path().join("escape-agent");
        std::fs::create_dir_all(repo.join("crates/escape-runtime/src")).expect("create dirs");
        std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"e\"\n").expect("write marker");
        let root = resolve_radar_root_for(
            dir.path(),
            dir.path(),
            &["escape-agent/crates/escape-runtime/src/lib.rs".to_owned()],
        );
        assert_eq!(root, repo);
        let other = Path::new("/tmp/not-root");
        assert_eq!(
            resolve_radar_root_for(other, dir.path(), &["src/lib.rs".to_owned()]),
            other
        );
    }
}
