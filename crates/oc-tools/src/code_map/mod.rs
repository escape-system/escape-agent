//! `code_map` tool: structural code intelligence, file outlines, symbol definitions,
//! and task-relevant code maps backed by `ripwire` (+ SCIP/LSP & native fallbacks).

use async_trait::async_trait;
use serde::Serialize;
use serde_json::Value;

use crate::{Tool, ToolContext, ToolError, ToolResult};

mod files;
mod graph_ops;
mod map;
mod native_index;
mod outline;
mod parsers;
mod precision;
mod radar;
mod request;
mod ripwire;
mod ripwire_mcp;
mod schema;

pub use parsers::parse_symbols;
pub use precision::{
    PrecisionMode, SemanticPrecisionOracle, SemanticRequest, with_semantic_oracle,
};
pub use radar::{
    EditRadarReport, PartitionSlice, PartitionedTask, collect_post_edit_radar, partition_task,
    partition_task_with_precision,
};
pub use ripwire::{
    DEFAULT_RIPWIRE_TIMEOUT_MS, RIPWIRE_INSTALL_CMD, RIPWIRE_TIMEOUT_ENV, is_executable_file,
};

pub(crate) use files::{TempScratchFile, relative_to};
pub(crate) use graph_ops::parse_mcp_json_text;
pub(crate) use native_index::{NativeSymbolLocation, find_native_symbol_locations, tree_root_for};
pub(crate) use precision::scip_for_mode;
pub(crate) use radar::extract_test_paths;
pub(crate) use ripwire::{
    compact_ripwire_cli_output, configured_ripwire_timeout, find_ripwire_binary, run_ripwire_args,
    trimmed_stderr,
};
pub(crate) use ripwire_mcp::{McpCallError, call_mcp_tool_with_scip};

pub const DEFAULT_LIMIT: usize = 50;
pub const DEFAULT_MAX_TOKENS: usize = 1200;

#[derive(Debug, Default, Clone, Copy)]
pub struct CodeMapTool;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SymbolKind {
    Function,
    Method,
    Struct,
    Enum,
    Trait,
    Interface,
    Class,
    Type,
    Module,
    Heading,
}

impl SymbolKind {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Function => "function",
            Self::Method => "method",
            Self::Struct => "struct",
            Self::Enum => "enum",
            Self::Trait => "trait",
            Self::Interface => "interface",
            Self::Class => "class",
            Self::Type => "type",
            Self::Module => "module",
            Self::Heading => "heading",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Visibility {
    Public,
    Private,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub signature: String,
    pub line: usize,
    pub doc: Option<String>,
    pub visibility: Visibility,
}

#[async_trait]
impl Tool for CodeMapTool {
    fn name(&self) -> &str {
        "code_intel"
    }

    fn description(&self) -> &str {
        "AI-guided structural code intelligence, call-graph navigation, read-only `git` inspection, \
         and token-budgeted context packing powered by `ripwire` (+ SCIP/LSP & pure-Rust fallback). \
         ALWAYS prefer `code_intel` BEFORE repeated `grep`, `shell` pipes, or whole-file `read` calls:\n\
         - Unsure which op to use? Start with `recommend(query=\"what you need\")`.\n\
         - Read-only git check? Use `git(query=\"status\"|\"log\"|\"diff\"|\"show\")` directly here (never hits shell pipe denials).\n\
         - Orient & Plan: `pack_task` (`adaptive`/`with_graph`/`sections`/`partitions`), `recall` (docs/plans), `overview` (`report`|`tree`|`external`|`mermaid`|`lint`|`doctor`|`notes`|`skipped`), `communities`, `map` (`centrality`|`authority`|`churn`|`churn_decay`|`coupling`|`risk`), `plan_lanes`, `exemplar`, `owners`.\n\
         - Locate & Trace: `symbol`/`whereis`/`outline`, `expand(compress=true)`, `pattern` (`foo($X)` AST / `match:` / `grep:`+`and`/`not` / `regex:`), `references`, `impact`, `safe_delete`, `exercises`, `layout`, `connect`/`path_between`, `slice`, `lego`, `trace`, `batch` (up to 16).\n\
         - Review & Verify: `pr_context`, `awareness`, `affected`, `cochange`, `doc_drift`, `mentions`, `flags`, `stray`, `quality`, `verify` (`claim`|`test_gate`|`edit_check:SYM`)."
    }

    fn schema(&self) -> Value {
        schema::code_map_schema()
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let req = request::CodeMapRequest::parse(ctx, &input)?;
        req.dispatch(ctx).await
    }
}
