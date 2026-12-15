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
        "code_map"
    }

    fn description(&self) -> &str {
        "Graph-backed structural code intelligence and token-budgeted context packing powered by \
         `ripwire` (+ SCIP/LSP precision & pure-Rust fallback). \
         Prefer over repeated `grep` + whole-file `read` calls: use `recall` for docs/plans in full, \
         `pack_task` (with optional `partitions`, `adaptive`, `with_graph`, `sections`) for focal signatures + callers + bodies, \
         `pattern` for AST code-shape searches (`foo($X, ...)`, `match:<sexp>`, or boolean `grep:` with `and`/`not`), \
         `map` (`centrality` | `authority` | `churn` | `churn_decay` | `coupling` | `risk`), \
         `communities`, `outline`/`symbol`/`expand`, `impact`/`references`/`connect`/`path_between`, \
         `affected`/`awareness`/`pr_context`/`safe_delete`/`exercises`/`plan_lanes`, \
         `trace`, `batch` (up to 16 mixed sub-queries), `exemplar`, `owners`, `mentions`, `whereis`, `stray`, \
         `verify` (`claim` | `test_gate[:csv]` | `edit_check:SYM`), `lego`, `slice`, `cochange`, `doc_drift`, \
         `flags`, `quality`, `layout`, and `overview` (`report`|`tree`|`external`|`mermaid`|`lint`|`doctor`)."
    }

    fn schema(&self) -> Value {
        schema::code_map_schema()
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let req = request::CodeMapRequest::parse(ctx, &input)?;
        req.dispatch(ctx).await
    }
}
