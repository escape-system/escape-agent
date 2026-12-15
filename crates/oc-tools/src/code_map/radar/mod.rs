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
            directory: root.to_path_buf(),
            cwd: root.to_path_buf(),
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

    report
}
