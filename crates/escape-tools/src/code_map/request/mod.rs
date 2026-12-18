//! Parsed request validation and dispatch routing for [`super::CodeMapTool`].

mod dispatch;

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::precision::PrecisionMode;
use super::{DEFAULT_LIMIT, DEFAULT_MAX_TOKENS};
use crate::{ToolContext, ToolError, util};

pub(super) struct PackFlags {
    pub(super) adaptive: bool,
    pub(super) with_graph: bool,
    pub(super) sections: bool,
}

pub(super) struct CodeMapRequest {
    operation: String,
    target_path: PathBuf,
    query: Option<String>,
    limit: usize,
    max_tokens: usize,
    rank_by: Option<String>,
    start_line: Option<usize>,
    end_line: Option<usize>,
    compress: bool,
    pack: PackFlags,
    queries: Option<Vec<String>>,
    partitions: Option<usize>,
    and: Option<String>,
    not: Option<String>,
    grep_in: Option<String>,
    context_lines: Option<usize>,
    var: Option<String>,
    flow: Option<String>,
    depth: Option<usize>,
    precision: PrecisionMode,
}

impl CodeMapRequest {
    pub(super) fn parse(ctx: &ToolContext, input: &Value) -> Result<Self, ToolError> {
        let operation = util::required_string(input, "operation")?;
        let rel_path = util::optional_string(input, "path")?;
        let query = util::optional_string(input, "query")?;
        let limit = util::optional_u64(input, "limit")?.map_or(DEFAULT_LIMIT, util::to_usize);
        let max_tokens =
            util::optional_u64(input, "max_tokens")?.map_or(DEFAULT_MAX_TOKENS, util::to_usize);
        let rank_by = util::optional_string(input, "rank_by")?;
        let start_line = util::optional_u64(input, "start_line")?
            .map(util::to_usize)
            .filter(|v| *v >= 1);
        let end_line = util::optional_u64(input, "end_line")?
            .map(util::to_usize)
            .filter(|v| *v >= 1);
        let compress = util::optional_bool(input, "compress")?.unwrap_or(false);
        let pack = PackFlags {
            adaptive: util::optional_bool(input, "adaptive")?.unwrap_or(false),
            with_graph: util::optional_bool(input, "with_graph")?.unwrap_or(false),
            sections: util::optional_bool(input, "sections")?.unwrap_or(false),
        };
        let queries = optional_string_list(input, "queries")?;
        let partitions = util::optional_u64(input, "partitions")?.map(util::to_usize);
        let and = util::optional_string(input, "and")?;
        let not = util::optional_string(input, "not")?;
        let grep_in = util::optional_string(input, "grep_in")?;
        let context_lines = util::optional_u64(input, "context_lines")?.map(util::to_usize);
        let var = util::optional_string(input, "var")?;
        let flow = util::optional_string(input, "flow")?;
        let depth = util::optional_u64(input, "depth")?.map(util::to_usize);
        let precision =
            PrecisionMode::parse(util::optional_string(input, "precision")?.as_deref())?;

        validate_request_options(
            limit,
            max_tokens,
            start_line,
            end_line,
            context_lines,
            partitions,
            depth,
            flow.as_deref(),
            grep_in.as_deref(),
            rank_by.as_deref(),
        )?;

        let target_path = resolve_target_path(ctx, rel_path.as_deref())?;

        Ok(Self {
            operation,
            target_path,
            query,
            limit,
            max_tokens,
            rank_by,
            start_line,
            end_line,
            compress,
            pack,
            queries,
            partitions,
            and,
            not,
            grep_in,
            context_lines,
            var,
            flow,
            depth,
            precision,
        })
    }
}

#[expect(
    clippy::too_many_arguments,
    reason = "Validates all parsed numeric/enum request options together."
)]
fn validate_request_options(
    limit: usize,
    max_tokens: usize,
    start_line: Option<usize>,
    end_line: Option<usize>,
    context_lines: Option<usize>,
    partitions: Option<usize>,
    depth: Option<usize>,
    flow: Option<&str>,
    grep_in: Option<&str>,
    rank_by: Option<&str>,
) -> Result<(), ToolError> {
    if limit < 1 {
        return Err(ToolError::new(
            "Invalid `limit` '0'. Expected an integer >= 1.",
        ));
    }
    if max_tokens < 100 {
        return Err(ToolError::new(format!(
            "Invalid `max_tokens` '{max_tokens}'. Expected an integer >= 100."
        )));
    }
    if let (Some(s), Some(e)) = (start_line, end_line)
        && s > e
    {
        return Err(ToolError::new(format!(
            "Invalid line range: start_line ({s}) must be <= end_line ({e})."
        )));
    }
    if let Some(c) = context_lines
        && c > 10
    {
        return Err(ToolError::new(format!(
            "Invalid `context_lines` '{c}'. Expected an integer between 0 and 10."
        )));
    }
    if let Some(p) = partitions
        && !(2..=16).contains(&p)
    {
        return Err(ToolError::new(format!(
            "Invalid `partitions` '{p}'. Expected an integer between 2 and 16."
        )));
    }
    if let Some(d) = depth
        && !(1..=32).contains(&d)
    {
        return Err(ToolError::new(format!(
            "Invalid `depth` '{d}'. Expected an integer between 1 and 32."
        )));
    }
    if let Some(f) = flow
        && !matches!(f.trim(), "back" | "fwd" | "both")
    {
        return Err(ToolError::new(format!(
            "Invalid `flow` '{f}'. Expected 'back', 'fwd', or 'both'."
        )));
    }
    if let Some(span) = grep_in
        && !matches!(span.trim(), "code" | "any")
    {
        return Err(ToolError::new(format!(
            "Invalid `grep_in` '{span}'. Expected 'code' or 'any'."
        )));
    }
    if let Some(mode) = rank_by
        && !matches!(
            mode,
            "centrality"
                | "authority"
                | "churn"
                | "churn_decay"
                | "churn-decay"
                | "coupling"
                | "risk"
        )
    {
        return Err(ToolError::new(format!(
            "Invalid `rank_by` '{mode}'. Expected 'centrality', 'authority', 'churn', 'churn_decay', 'coupling', or 'risk'."
        )));
    }
    Ok(())
}

fn resolve_target_path(ctx: &ToolContext, rel_path: Option<&str>) -> Result<PathBuf, ToolError> {
    let target_path = if let Some(path_str) = rel_path {
        let p = Path::new(path_str);
        if p.is_absolute() {
            p.to_path_buf()
        } else {
            ctx.directory.join(p)
        }
    } else {
        ctx.directory.clone()
    };
    if !target_path.exists() {
        return Err(ToolError::new(format!(
            "Path does not exist: {}",
            target_path.display()
        )));
    }
    Ok(target_path)
}

fn require_query(query: Option<String>, op: &str) -> Result<String, ToolError> {
    query
        .map(|q| q.trim().to_string())
        .filter(|q| !q.is_empty())
        .ok_or_else(|| {
            ToolError::new(format!(
                "Parameter `query` is required for operation '{op}'"
            ))
        })
}

fn optional_string_list(input: &Value, key: &str) -> Result<Option<Vec<String>>, ToolError> {
    let Some(raw) = input.get(key) else {
        return Ok(None);
    };
    if raw.is_null() {
        return Ok(None);
    }
    let arr = raw.as_array().ok_or_else(|| {
        ToolError::new(format!(
            "Invalid arguments: `{key}` must be an array of strings"
        ))
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let s = item.as_str().ok_or_else(|| {
            ToolError::new(format!(
                "Invalid arguments: `{key}` must contain only strings"
            ))
        })?;
        out.push(s.to_string());
    }
    Ok(Some(out))
}
