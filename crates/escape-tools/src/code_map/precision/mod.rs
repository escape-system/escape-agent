//! Precision overlay bridge combining SCIP index discovery (`ripwire --scip`)
//! with an optional host-provided semantic oracle (`escape-lsp`).

mod lsp;

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

use super::files::relative_to;
use super::native_index::locate_symbol_line_col;
use crate::{ToolContext, ToolError};
use lsp::{
    append_lsp_diagnostics, extract_lsp_locations, query_lsp_for_op, resolve_file_line_anchor,
};

/// Environment variable pointing to an explicit `.scip` index file.
pub const RIPWIRE_SCIP_ENV: &str = "RIPWIRE_SCIP_PATH";

/// Precision level requested for `code_map` graph operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PrecisionMode {
    #[default]
    Fast,
    Scip,
    Lsp,
    Hybrid,
}

impl PrecisionMode {
    /// Parse a user-supplied `precision` parameter.
    pub fn parse(raw: Option<&str>) -> Result<Self, ToolError> {
        let Some(val) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
            return Ok(Self::Fast);
        };
        match val.to_ascii_lowercase().as_str() {
            "fast" => Ok(Self::Fast),
            "scip" => Ok(Self::Scip),
            "lsp" => Ok(Self::Lsp),
            "hybrid" => Ok(Self::Hybrid),
            other => Err(ToolError::new(format!(
                "Invalid `precision` '{other}'. Expected 'fast', 'scip', 'lsp', or 'hybrid'."
            ))),
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Scip => "scip",
            Self::Lsp => "lsp",
            Self::Hybrid => "hybrid",
        }
    }

    #[must_use]
    pub const fn uses_scip(self) -> bool {
        matches!(self, Self::Scip | Self::Hybrid)
    }

    #[must_use]
    pub const fn uses_lsp(self) -> bool {
        matches!(self, Self::Lsp | Self::Hybrid)
    }
}

/// Compiler-resolved semantic lookup dispatched through an attached host oracle.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SemanticRequest {
    Definition {
        file_path: String,
        line: u32,
        character: u32,
    },
    References {
        file_path: String,
        line: u32,
        character: u32,
    },
    Implementations {
        file_path: String,
        line: u32,
        character: u32,
    },
    IncomingCalls {
        file_path: String,
        line: u32,
        character: u32,
    },
    OutgoingCalls {
        file_path: String,
        line: u32,
        character: u32,
    },
    WorkspaceSymbol {
        query: String,
    },
    Diagnostics {
        file_path: String,
    },
}

/// Host-supplied compiler semantic bridge (typically backed by `escape-lsp`).
#[async_trait::async_trait]
pub trait SemanticPrecisionOracle: Send + Sync {
    async fn query(&self, req: SemanticRequest) -> Result<Value, String>;
}

tokio::task_local! {
    static ACTIVE_ORACLE: Arc<dyn SemanticPrecisionOracle>;
}

/// Run an async tool future with an optional [`SemanticPrecisionOracle`] bound
/// in task-local storage so [`crate::CodeMapTool`] can consult live LSP state
/// without changing [`ToolContext`].
pub async fn with_semantic_oracle<F, T>(
    oracle: Option<Arc<dyn SemanticPrecisionOracle>>,
    fut: F,
) -> T
where
    F: Future<Output = T>,
{
    match oracle {
        Some(oracle) => ACTIVE_ORACLE.scope(oracle, fut).await,
        None => fut.await,
    }
}

#[must_use]
pub(super) fn current_semantic_oracle() -> Option<Arc<dyn SemanticPrecisionOracle>> {
    ACTIVE_ORACLE.try_with(Arc::clone).ok()
}

/// Locate a usable `.scip` index for `root` (explicit env override first, then
/// standard workspace locations).
#[must_use]
pub(super) fn discover_scip_index(root: &Path) -> Option<PathBuf> {
    if let Some(env_path) = env::var_os(RIPWIRE_SCIP_ENV)
        && !env_path.is_empty()
    {
        let p = PathBuf::from(env_path);
        if is_usable_scip_file(&p) {
            return Some(p);
        }
    }
    for rel in ["index.scip", ".ripwire/index.scip", "target/index.scip"] {
        let candidate = root.join(rel);
        if is_usable_scip_file(&candidate) {
            return Some(candidate);
        }
    }
    None
}

fn is_usable_scip_file(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() > 0)
}

/// Resolve SCIP index path when requested (`Scip` / `Hybrid`) or return `None`
/// for `Fast` / `Lsp` so standard warm daemons are reused untouched.
pub(crate) fn scip_for_mode(root: &Path, mode: PrecisionMode) -> Option<PathBuf> {
    if mode.uses_scip() {
        discover_scip_index(root)
    } else {
        None
    }
}

/// Augment `code_map` output with compiler-grade facts from the active
/// [`SemanticPrecisionOracle`] when `precision` is `lsp` or `hybrid`.
pub(super) async fn append_lsp_precision(
    ctx: &ToolContext,
    target_path: &Path,
    operation: &str,
    query: &str,
    mode: PrecisionMode,
    out: &mut String,
    metadata: &mut Value,
) {
    if !mode.uses_lsp() {
        return;
    }

    let Some(oracle) = current_semantic_oracle() else {
        metadata["precision"] = json!(mode.as_str());
        metadata["lsp_precision"] = json!("unavailable");
        if mode == PrecisionMode::Lsp {
            let _ = writeln!(
                out,
                "\n[LSP precision unavailable: no language server oracle attached; showing graph output]"
            );
        }
        return;
    };

    let anchor = locate_symbol_line_col(ctx, target_path, query)
        .or_else(|| resolve_file_line_anchor(ctx, target_path, query));
    let Some((abs_file, line, character)) = anchor else {
        if let Ok(ws_val) = oracle
            .query(SemanticRequest::WorkspaceSymbol {
                query: query.to_string(),
            })
            .await
        {
            let lines = extract_lsp_locations(&ctx.directory, &ws_val, 15);
            if !lines.is_empty() {
                let _ = writeln!(
                    out,
                    "\n<lsp_precision op=\"{operation}\" via=\"workspaceSymbol\">"
                );
                for row in &lines {
                    let _ = writeln!(out, "  {row}");
                }
                let _ = writeln!(out, "</lsp_precision>");
                metadata["lsp_precision"] = json!("ok");
                metadata["lsp_hits"] = json!(lines.len());
                return;
            }
        }
        metadata["lsp_precision"] = json!("anchor_not_found");
        return;
    };

    let file_str = abs_file.to_string_lossy().into_owned();
    let rel = relative_to(&ctx.directory, &abs_file);
    let mut rows = query_lsp_for_op(
        oracle.as_ref(),
        &ctx.directory,
        operation,
        &file_str,
        line,
        character,
    )
    .await;
    append_lsp_diagnostics(oracle.as_ref(), &rel, &file_str, line, &mut rows).await;

    metadata["precision"] = json!(mode.as_str());
    metadata["lsp_anchor"] = json!(format!("{rel}:{line}:{character}"));
    metadata["lsp_hits"] = json!(rows.len());

    if rows.is_empty() {
        metadata["lsp_precision"] = json!("empty");
    } else {
        metadata["lsp_precision"] = json!("ok");
        let _ = writeln!(
            out,
            "\n<lsp_precision op=\"{operation}\" anchor=\"{rel}:{line}:{character}\">"
        );
        for row in &rows {
            let _ = writeln!(out, "  {row}");
        }
        let _ = writeln!(out, "</lsp_precision>");
    }
}
