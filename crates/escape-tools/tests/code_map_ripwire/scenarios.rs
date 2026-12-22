use std::path::Path;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::{Value, json};

use escape_tools::code_map::{
    RIPWIRE_INSTALL_CMD, SemanticPrecisionOracle, SemanticRequest, collect_post_edit_radar,
    with_semantic_oracle,
};
use escape_tools::{CodeMapTool, SymbolEditTool, Tool, ToolContext};

use super::harness::ctx;

struct MockSemanticOracle;

#[async_trait]
impl SemanticPrecisionOracle for MockSemanticOracle {
    async fn query(&self, req: SemanticRequest) -> Result<Value, String> {
        match req {
            SemanticRequest::IncomingCalls { .. } => Ok(json!([
                {
                    "from": {
                        "name": "lsp_resolved_caller",
                        "uri": "file:///workspace/src/caller.rs",
                        "range": { "start": { "line": 4, "character": 0 } }
                    }
                }
            ])),
            _ => Ok(json!([])),
        }
    }
}

pub(crate) async fn run_harness_scenario(
    directory: &Path,
    scenario: &str,
) -> Result<Value, String> {
    let context = ctx(directory);
    match scenario {
        "mcp_persistent_ops" => run_mcp_persistent_scenario(&context, directory).await,
        "scip_overlay" => run_scip_overlay_scenario(&context).await,
        "missing_ripwire_all_ops" => run_missing_ripwire_scenario(&context, directory).await,
        other => Err(format!("unknown scenario: {other}")),
    }
}

async fn run_code_map(
    context: &ToolContext,
    payload: Value,
) -> Result<escape_tools::ToolResult, String> {
    CodeMapTool
        .execute(context, payload)
        .await
        .map_err(|e| e.message)
}

async fn run_mcp_persistent_scenario(
    context: &ToolContext,
    directory: &Path,
) -> Result<Value, String> {
    let empty_map = run_code_map(
        context,
        json!({ "operation": "map", "max_tokens": 1200, "limit": 50 }),
    )
    .await?;
    let map_out = empty_map.output.unwrap_or_default();
    if !map_out.contains("HttpServer") || !map_out.contains("caller_fn") {
        return Err(format!("empty map lost symbols: {map_out}"));
    }
    let focused_map = run_code_map(
        context,
        json!({ "operation": "map", "query": "server start" }),
    )
    .await?;
    if !focused_map.output.unwrap_or_default().contains("<ctx") {
        return Err("focused map missing <ctx".to_string());
    }
    let packed = run_code_map(
        context,
        json!({ "operation": "pack_task", "query": "server" }),
    )
    .await?;
    if !packed.output.unwrap_or_default().contains("<bodies>") {
        return Err("pack_task missing bodies".to_string());
    }
    let sym = run_code_map(
        context,
        json!({ "operation": "symbol", "query": "HttpServer" }),
    )
    .await?;
    if !sym.output.unwrap_or_default().contains("[struct]") {
        return Err("symbol missing normalized [struct]".to_string());
    }
    let expanded = run_code_map(
        context,
        json!({ "operation": "expand", "query": "internal_worker", "compress": true }),
    )
    .await?;
    let expanded_txt = expanded.output.unwrap_or_default();
    if expanded_txt.contains("// helper comment") || !expanded_txt.contains("println!") {
        return Err(format!("expand compression failed: {expanded_txt}"));
    }
    let refs = run_code_map(
        context,
        json!({ "operation": "references", "query": "listening" }),
    )
    .await?;
    if !refs.output.unwrap_or_default().contains("server.rs") {
        return Err("references grep fallback failed".to_string());
    }
    for simple in [
        json!({ "operation": "impact", "query": "internal_worker" }),
        json!({ "operation": "connect", "query": "caller_fn -> internal_worker" }),
        json!({ "operation": "affected", "query": "server.rs" }),
        json!({ "operation": "trace", "query": "at server.rs:8" }),
    ] {
        let _ = run_code_map(context, simple).await?;
    }
    let batch = run_code_map(
        context,
        json!({
            "operation": "batch",
            "queries": ["find_symbol:HttpServer", "impact:internal_worker"]
        }),
    )
    .await?;
    if !batch.output.unwrap_or_default().contains("<batch>") {
        return Err("batch missing <batch>".to_string());
    }

    verify_mcp_deep_ops(context).await?;
    verify_mcp_symbol_edits(context, directory).await?;

    let lsp_output = with_semantic_oracle(Some(Arc::new(MockSemanticOracle)), async {
        run_code_map(
            context,
            json!({
                "operation": "impact",
                "query": "internal_worker",
                "precision": "lsp"
            }),
        )
        .await
    })
    .await?;
    let lsp_text = lsp_output.output.unwrap_or_default();
    if !lsp_text.contains("<lsp_precision") || !lsp_text.contains("lsp_resolved_caller") {
        return Err(format!("missing LSP precision section: {lsp_text}"));
    }
    Ok(json!({ "verified": true }))
}

async fn verify_mcp_deep_ops(context: &ToolContext) -> Result<(), String> {
    let partitioned = run_code_map(
        context,
        json!({
            "operation": "pack_task",
            "query": "server",
            "partitions": 2
        }),
    )
    .await?;
    if !partitioned
        .output
        .unwrap_or_default()
        .contains("<ctx-partitions")
    {
        return Err("pack_task partitions missing <ctx-partitions".to_string());
    }

    for op_payload in [
        json!({ "operation": "lego", "query": "Handler" }),
        json!({ "operation": "slice", "query": "internal_worker", "var": "port", "flow": "both", "depth": 4 }),
        json!({ "operation": "cochange", "query": "server.rs" }),
        json!({ "operation": "doc_drift" }),
        json!({ "operation": "flags" }),
        json!({ "operation": "quality", "query": "delta" }),
        json!({ "operation": "quality", "query": "baseline" }),
        json!({ "operation": "map", "rank_by": "authority" }),
        json!({ "operation": "map", "rank_by": "churn" }),
        json!({ "operation": "map", "rank_by": "churn_decay" }),
        json!({ "operation": "exemplar", "query": "fn" }),
        json!({ "operation": "owners", "query": "HttpServer" }),
        json!({ "operation": "mentions", "query": "HttpServer" }),
        json!({ "operation": "whereis", "query": "HttpServer" }),
        json!({ "operation": "stray" }),
        json!({ "operation": "awareness", "query": "server.rs" }),
        json!({ "operation": "path_between", "query": "caller_fn -> internal_worker" }),
        json!({ "operation": "verify", "query": "internal_worker exists" }),
        json!({ "operation": "verify", "query": "test_gate:server.rs" }),
        json!({ "operation": "symbol", "query": "DefsListTarget" }),
        json!({ "operation": "references", "query": "RefTarget" }),
        json!({ "operation": "batch", "queries": ["find_symbol:HttpServer", "pack_task:server", "whereis:HttpServer"] }),
    ] {
        let outcome = run_code_map(context, op_payload.clone()).await?;
        let text = outcome.output.unwrap_or_default();
        if text.trim().is_empty() {
            return Err(format!("empty output for {op_payload}"));
        }
        if op_payload["operation"] == "batch" && text.contains("ok=\"0\"") {
            return Err(format!("mixed batch emitted ok=0: {text}"));
        }
    }
    Ok(())
}

async fn verify_mcp_symbol_edits(context: &ToolContext, directory: &Path) -> Result<(), String> {
    let preview = SymbolEditTool
        .execute(
            context,
            json!({ "operation": "preview", "symbol": "HttpServer", "path": "server.rs", "content": "pub struct HttpServer;" }),
        )
        .await
        .map_err(|e| e.message)?;
    if preview
        .metadata
        .as_ref()
        .and_then(|m| m["operation"].as_str())
        != Some("preview")
    {
        return Err("symbol_edit preview metadata mismatch".to_string());
    }
    for edit_payload in [
        json!({ "operation": "replace", "symbol": "internal_worker", "path": "server.rs", "content": "fn internal_worker() {}" }),
        json!({ "operation": "insert_before", "symbol": "internal_worker", "path": "server.rs", "content": "// header", "post_check": false }),
        json!({ "operation": "insert_after", "symbol": "internal_worker", "path": "server.rs", "content": "// footer" }),
    ] {
        let outcome = SymbolEditTool
            .execute(context, edit_payload.clone())
            .await
            .map_err(|e| e.message)?;
        let text = outcome.output.unwrap_or_default();
        let meta = outcome.metadata.unwrap_or(Value::Null);
        if meta["files"].as_array().is_none_or(Vec::is_empty) {
            return Err(format!(
                "symbol_edit missing diff receipt for {edit_payload}"
            ));
        }
        if meta["tests_to_run"] != json!(["tests/api_test.rs"]) {
            return Err(format!("tests_to_run receipt mismatch: {meta}"));
        }
        if !text.contains("(lines 1-3)") || meta.get("contract_warnings").is_some() {
            return Err(format!(
                "ripwire 0.6.8 unchanged receipt mishandled: text={text}, meta={meta}"
            ));
        }
    }

    let breaking = SymbolEditTool
        .execute(
            context,
            json!({ "operation": "replace", "symbol": "ContractBreak", "path": "server.rs", "content": "fn ContractBreak() {}" }),
        )
        .await
        .map_err(|e| e.message)?;
    let breaking_meta = breaking.metadata.unwrap_or(Value::Null);
    if breaking_meta["contract_warnings"]
        .as_array()
        .is_none_or(|arr| {
            !arr.iter()
                .any(|v| v.as_str().unwrap_or("").contains("extra.rs:2"))
        })
    {
        return Err(format!(
            "contract-change incompatible sites missing: {breaking_meta}"
        ));
    }

    let radar = collect_post_edit_radar(directory, &["server.rs".to_string()], true).await;
    if !radar.is_actionable()
        || !radar.suggested_tests.iter().any(|t| t == "tests/unit_a.rs")
        || !radar.suggested_tests.iter().any(|t| t == "tests/unit_b.rs")
        || radar.forgotten_partners.is_empty()
        || radar.regressions.is_empty()
    {
        return Err(format!("MCP post-edit radar missed signals: {radar:?}"));
    }
    Ok(())
}

async fn run_scip_overlay_scenario(context: &ToolContext) -> Result<Value, String> {
    let outcome = run_code_map(
        context,
        json!({
            "operation": "impact",
            "query": "internal_worker",
            "precision": "scip"
        }),
    )
    .await?;
    let meta = outcome.metadata.unwrap_or(Value::Null);
    if meta["scip_overlay"] != json!(true) {
        return Err(format!("expected scip_overlay=true in metadata: {meta}"));
    }
    Ok(json!({ "verified": true }))
}

async fn run_missing_ripwire_scenario(
    context: &ToolContext,
    directory: &Path,
) -> Result<Value, String> {
    for payload in [
        json!({ "operation": "pack_task", "query": "api_entry" }),
        json!({ "operation": "pack_task", "query": "api_entry", "partitions": 2 }),
        json!({ "operation": "map" }),
        json!({ "operation": "map", "query": "api_entry", "rank_by": "coupling" }),
        json!({ "operation": "communities" }),
        json!({ "operation": "outline", "path": "src" }),
        json!({ "operation": "symbol", "query": "api_entry" }),
        json!({ "operation": "expand", "query": "api_entry", "compress": true }),
        json!({ "operation": "impact", "query": "internal_worker" }),
        json!({ "operation": "references", "query": "listening" }),
        json!({ "operation": "connect", "query": "api_entry -> internal_worker" }),
        json!({ "operation": "affected", "query": "internal_worker" }),
        json!({ "operation": "trace", "query": "src/caller.rs:3" }),
        json!({ "operation": "batch", "queries": ["symbol:api_entry", "impact:internal_worker"] }),
        json!({ "operation": "lego", "query": "HttpServer" }),
        json!({ "operation": "slice", "query": "api_entry" }),
        json!({ "operation": "cochange", "query": "src/caller.rs" }),
        json!({ "operation": "doc_drift" }),
        json!({ "operation": "flags" }),
        json!({ "operation": "quality", "query": "delta" }),
        json!({ "operation": "exemplar", "query": "api_entry" }),
        json!({ "operation": "owners" }),
        json!({ "operation": "mentions", "query": "HttpServer" }),
        json!({ "operation": "whereis", "query": "internal_worker" }),
        json!({ "operation": "stray" }),
        json!({ "operation": "awareness", "query": "src/caller.rs" }),
        json!({ "operation": "path_between", "query": "api_entry -> internal_worker" }),
        json!({ "operation": "recall", "query": "api_entry" }),
        json!({ "operation": "pattern", "query": "grep:api_entry" }),
        json!({ "operation": "safe_delete", "query": "internal_worker" }),
        json!({ "operation": "pr_context" }),
        json!({ "operation": "plan_lanes", "query": "split" }),
        json!({ "operation": "exercises", "path": "tests/api_test.rs" }),
        json!({ "operation": "layout", "query": "HttpServer" }),
        json!({ "operation": "overview", "query": "tree" }),
        json!({ "operation": "verify", "query": "test_gate:src/caller.rs" }),
    ] {
        let err = CodeMapTool
            .execute(context, payload.clone())
            .await
            .expect_err("op must require ripwire when auto-install is disabled");
        let meta = err.metadata.clone().unwrap_or(Value::Null);
        if meta["ripwire_install_command"] != json!(RIPWIRE_INSTALL_CMD) {
            return Err(format!(
                "missing ripwire_install_command metadata for {payload}: err={err}, meta={meta}"
            ));
        }
        if meta["ripwire_install_error"] != json!("auto_install_disabled") {
            return Err(format!(
                "expected auto_install_disabled for {payload}: err={err}, meta={meta}"
            ));
        }
    }

    // Recommend still works without ripwire.
    let rec = run_code_map(
        context,
        json!({ "operation": "recommend", "query": "find impact" }),
    )
    .await?;
    if !rec.output.unwrap_or_default().contains("code_intel(") {
        return Err("recommend failed without ripwire".to_owned());
    }

    // Post-edit radar stays silent and fast when ripwire is absent.
    let radar = collect_post_edit_radar(directory, &["src/caller.rs".to_string()], false).await;
    if radar.is_actionable() || !radar.blast_radius_files.is_empty() {
        return Err(format!(
            "radar must return empty default without ripwire: {radar:?}"
        ));
    }

    let cpp_syms = escape_tools::code_map::parse_symbols(
        "class Engine {\n};\nstatic int helper(int x) {\n return x;\n}\nint main() { return 0; }\n",
        "cpp",
    );
    let cpp_names: Vec<&str> = cpp_syms.iter().map(|s| s.name.as_str()).collect();
    if !cpp_names.contains(&"Engine")
        || !cpp_names.contains(&"helper")
        || !cpp_names.contains(&"main")
    {
        return Err(format!(
            "C/C++ parser missed functions/classes: {cpp_names:?}"
        ));
    }

    Ok(json!({ "verified": true }))
}
