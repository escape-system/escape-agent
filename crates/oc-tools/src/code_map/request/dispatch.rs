use super::super::CodeMapTool;
use super::{CodeMapRequest, require_query};
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapRequest {
    pub(in super::super) async fn dispatch(
        self,
        ctx: &ToolContext,
    ) -> Result<ToolResult, ToolError> {
        let op = self.operation.clone();
        let query = self.query.clone();
        let p = self.target_path.clone();
        let result = match self.operation.as_str() {
            "recommend" => {
                let q = require_query(self.query, "recommend")?;
                CodeMapTool::execute_recommend(ctx, &p, &q).await?
            }
            "git" => {
                CodeMapTool::execute_git(
                    ctx,
                    &p,
                    self.query.as_deref(),
                    self.limit,
                    self.max_tokens,
                )
                .await?
            }
            "pack_task" => {
                let q = require_query(self.query, "pack_task")?;
                CodeMapTool::execute_pack_task(
                    ctx,
                    &p,
                    &q,
                    self.max_tokens,
                    self.limit,
                    self.partitions,
                    self.pack.adaptive,
                    self.pack.with_graph,
                    self.pack.sections,
                    self.precision,
                )
                .await?
            }
            "recall" => {
                let q = require_query(self.query, "recall")?;
                CodeMapTool::execute_recall(ctx, &p, &q, self.max_tokens, self.limit).await?
            }
            "map" => {
                let q = self.query.as_deref().unwrap_or_default();
                CodeMapTool::execute_map(
                    ctx,
                    &p,
                    q,
                    self.rank_by.as_deref(),
                    self.max_tokens,
                    self.limit,
                    self.precision,
                )
                .await?
            }
            "communities" => {
                CodeMapTool::execute_communities(
                    ctx,
                    &p,
                    self.query.as_deref(),
                    self.max_tokens,
                    self.limit,
                )
                .await?
            }
            "outline" => {
                let ctx_owned = ctx.clone();
                let p_owned = p.clone();
                let limit = self.limit;
                tokio::task::spawn_blocking(move || {
                    CodeMapTool::execute_outline(&ctx_owned, &p_owned, limit)
                })
                .await
                .map_err(|e| ToolError::new(format!("Outline task failed: {e}")))??
            }
            "symbol" | "expand" | "pattern" | "impact" | "references" | "connect" => {
                self.dispatch_graph_links(ctx).await?
            }
            _ => self.dispatch_batch_and_deep(ctx).await?,
        };
        Ok(super::super::graph_ops::attach_ai_advice(
            &op,
            query.as_deref(),
            result,
        ))
    }

    async fn dispatch_graph_links(self, ctx: &ToolContext) -> Result<ToolResult, ToolError> {
        let p = self.target_path;
        match self.operation.as_str() {
            "symbol" => {
                let q = require_query(self.query, "symbol")?;
                CodeMapTool::execute_symbol(ctx, &p, &q, self.limit, self.precision).await
            }
            "expand" => {
                let q = require_query(self.query, "expand")?;
                CodeMapTool::execute_expand(
                    ctx,
                    &p,
                    &q,
                    self.start_line,
                    self.end_line,
                    self.compress,
                    self.precision,
                )
                .await
            }
            "pattern" => {
                let q = require_query(self.query, "pattern")?;
                CodeMapTool::execute_pattern(
                    ctx,
                    &p,
                    &q,
                    self.and.as_deref(),
                    self.not.as_deref(),
                    self.grep_in.as_deref(),
                    self.context_lines,
                    self.limit,
                    self.max_tokens,
                )
                .await
            }
            "impact" => {
                let q = require_query(self.query, "impact")?;
                CodeMapTool::execute_impact(ctx, &p, &q, self.limit, self.precision).await
            }
            "references" => {
                let q = require_query(self.query, "references")?;
                CodeMapTool::execute_references(ctx, &p, &q, self.limit, self.precision).await
            }
            "connect" => {
                let q = require_query(self.query, "connect")?;
                CodeMapTool::execute_connect(ctx, &p, &q, self.depth, self.precision).await
            }
            _ => unreachable!("checked by caller"),
        }
    }

    async fn dispatch_batch_and_deep(self, ctx: &ToolContext) -> Result<ToolResult, ToolError> {
        let p = &self.target_path;
        match self.operation.as_str() {
            "batch" => {
                let items = self.queries.ok_or_else(|| {
                    ToolError::new("Parameter `queries` is required for operation 'batch'")
                })?;
                CodeMapTool::execute_batch(
                    ctx,
                    p,
                    &items,
                    self.max_tokens,
                    self.limit,
                    self.compress,
                )
                .await
            }
            "path_between" => {
                let q = require_query(self.query, "path_between")?;
                CodeMapTool::execute_path_between(ctx, p, &q, self.precision).await
            }
            "affected" => {
                CodeMapTool::execute_affected(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.limit,
                    self.precision,
                )
                .await
            }
            "awareness" => {
                CodeMapTool::execute_awareness(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.limit,
                    self.precision,
                )
                .await
            }
            "pr_context" => {
                CodeMapTool::execute_pr_context(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.max_tokens,
                    self.limit,
                    self.precision,
                )
                .await
            }
            "safe_delete" => {
                let q = require_query(self.query, "safe_delete")?;
                CodeMapTool::execute_safe_delete(ctx, p, &q, self.limit, self.precision).await
            }
            "exercises" => {
                let test_file = match self
                    .query
                    .map(|q| q.trim().to_string())
                    .filter(|q| !q.is_empty())
                {
                    Some(q) => q,
                    None if p.is_file() => super::super::relative_to(&ctx.directory, p),
                    None => {
                        return Err(ToolError::new(
                            "Parameter `query` (or a file `path`) is required for operation 'exercises'",
                        ));
                    }
                };
                CodeMapTool::execute_exercises(ctx, p, &test_file, self.limit).await
            }
            "plan_lanes" => {
                CodeMapTool::execute_plan_lanes(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.partitions,
                    self.queries.as_deref(),
                    self.max_tokens,
                    self.precision,
                )
                .await
            }
            _ => self.dispatch_flow_and_graph(ctx).await,
        }
    }

    async fn dispatch_flow_and_graph(self, ctx: &ToolContext) -> Result<ToolResult, ToolError> {
        let p = &self.target_path;
        match self.operation.as_str() {
            "trace" => {
                let q = require_query(self.query, "trace")?;
                CodeMapTool::execute_trace(ctx, p, &q, self.max_tokens, self.precision).await
            }
            "lego" => {
                let q = require_query(self.query, "lego")?;
                CodeMapTool::execute_lego(ctx, p, &q, self.limit, self.precision).await
            }
            "slice" => {
                let q = require_query(self.query, "slice")?;
                CodeMapTool::execute_slice(
                    ctx,
                    p,
                    &q,
                    self.var.as_deref(),
                    self.flow.as_deref(),
                    self.depth,
                    self.precision,
                )
                .await
            }
            "cochange" => {
                CodeMapTool::execute_cochange(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.limit,
                    self.precision,
                )
                .await
            }
            "doc_drift" => {
                CodeMapTool::execute_doc_drift(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.limit,
                    self.precision,
                )
                .await
            }
            "flags" => {
                CodeMapTool::execute_flags(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.limit,
                    self.precision,
                )
                .await
            }
            _ => self.dispatch_discovery(ctx).await,
        }
    }

    async fn dispatch_discovery(self, ctx: &ToolContext) -> Result<ToolResult, ToolError> {
        let p = &self.target_path;
        match self.operation.as_str() {
            "exemplar" => {
                let q = require_query(self.query, "exemplar")?;
                CodeMapTool::execute_exemplar(
                    ctx,
                    p,
                    &q,
                    self.max_tokens,
                    self.limit,
                    self.precision,
                )
                .await
            }
            "owners" => {
                CodeMapTool::execute_owners(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.limit,
                    self.precision,
                )
                .await
            }
            "mentions" => {
                let q = require_query(self.query, "mentions")?;
                CodeMapTool::execute_mentions(ctx, p, &q, self.limit, self.precision).await
            }
            "whereis" => {
                let q = require_query(self.query, "whereis")?;
                CodeMapTool::execute_whereis(ctx, p, &q, self.limit, self.precision).await
            }
            "stray" => {
                CodeMapTool::execute_stray(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.limit,
                    self.precision,
                )
                .await
            }
            "verify" => {
                CodeMapTool::execute_verify(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.max_tokens,
                    self.precision,
                )
                .await
            }
            "quality" => {
                CodeMapTool::execute_quality(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.max_tokens,
                    self.limit,
                    self.precision,
                )
                .await
            }
            "layout" => {
                let q = require_query(self.query, "layout")?;
                CodeMapTool::execute_layout(ctx, p, &q).await
            }
            "overview" => {
                CodeMapTool::execute_overview(
                    ctx,
                    p,
                    self.query.as_deref(),
                    self.max_tokens,
                    self.limit,
                )
                .await
            }
            other => Err(ToolError::new(format!(
                "Unsupported operation '{other}'. Expected one of: recommend, git, pack_task, recall, map, communities, outline, symbol, expand, pattern, impact, references, connect, path_between, affected, awareness, pr_context, safe_delete, exercises, plan_lanes, trace, batch, exemplar, owners, mentions, whereis, stray, verify, lego, slice, cochange, doc_drift, flags, quality, layout, overview."
            ))),
        }
    }
}
