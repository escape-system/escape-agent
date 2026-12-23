//! JSON Schema builder for [`super::CodeMapTool`].

use serde_json::{Map, Value, json};

fn core_schema_properties() -> Map<String, Value> {
    let mut map = Map::new();
    map.insert(
        "operation".into(),
        json!({
            "type": "string",
            "enum": [
                "recommend", "git",
                "pack_task", "recall", "map", "communities", "outline", "symbol", "expand",
                "pattern", "impact", "references", "connect", "path_between", "affected",
                "awareness", "pr_context", "safe_delete", "exercises", "plan_lanes",
                "trace", "batch", "exemplar", "owners", "mentions", "whereis", "stray",
                "verify", "lego", "slice", "cochange", "doc_drift", "flags", "quality",
                "layout", "overview"
            ],
            "description": "Operation: 'recommend' (ask AI advisor + ripwire which `code_intel` call to run for your task), \
                            'git' (read-only repo inspection: 'status' | 'log[:N]' | 'diff[:ref]' | 'show:<rev>' | 'branch' without shell pipe denials), \
                            'pack_task' (budgeted context bundle; optional `partitions`, `adaptive`, `with_graph`, `sections`), \
                            'recall' (search Markdown docs/plans in full under budget), \
                            'map' (ranked map), 'communities' (module clusters), 'outline' (file/dir signatures), \
                            'symbol' (def + handle + 1-hop edges), 'expand' (symbol body), \
                            'pattern' (AST code pattern e.g. 'foo($X, ...)', 'match:<sexp>', or boolean 'grep:'/'regex:' with `and`/`not`), \
                            'impact' (blast radius), 'references' (callers + literals), \
                            'connect' (2..16 symbol subgraph), 'path_between' (`A -> B`), \
                            'affected' (tests impacted by diff/seeds), 'awareness' (situational awareness), \
                            'pr_context' (pre-PR review bundle per changed file, optional base ref), \
                            'safe_delete' (callers + blast radius + tests before deleting SYM), \
                            'exercises' (non-test symbols covered by TESTFILE), \
                            'plan_lanes' (pre-hoc N-worktree collision plan or `merge:ref1,ref2`), \
                            'trace' (stack trace map), 'batch' (up to 16 `verb:arg` lookups), \
                            'exemplar' (repo idiom before coding), 'owners' (git ownership), \
                            'mentions' (Markdown backticks), 'whereis' (all defs + refs), 'stray' (TODO/stray scan), \
                            'verify' (claim | `test_gate[:csv]` | `edit_check:SYM`), \
                            'lego' (trait/interface impls), 'slice' (variable def-use slice), \
                            'cochange' (git co-edits), 'doc_drift' (stale doc anchors), 'flags' (feature/env gates), \
                            'quality' (delta|baseline|dead_code|clones|hotspots|deps|seams), \
                            'layout' (C/C++ struct memory layout or `affinity:STRUCT`), \
                            'overview' (`report` | `tree` | `external` | `mermaid` | `lint` | `doctor` | `notes` | `skipped`)."
        }),
    );
    map.insert(
        "path".into(),
        json!({ "type": "string", "description": "File or directory to inspect. Defaults to the working directory." }),
    );
    map.insert(
        "query".into(),
        json!({ "type": "string", "description": "Task description ('recommend'/'pack_task'), git subcommand ('status'|'log[:N]'|'diff[:ref]'|'show:<rev>'|'branch'), symbol/type name, file:symbol, @file:line, handle, code pattern (`foo($X, ...)`), claim (`verify`), `kind|task` (`exemplar`), `A -> B` or CSV (`connect`/`path_between`), git base ref (`pr_context`), test path (`exercises`), `merge:ref1,ref2` (`plan_lanes`), or mode (`quality`/`overview`/`layout`)." }),
    );
    map.insert(
        "limit".into(),
        json!({ "type": "integer", "minimum": 0, "description": "Maximum number of results to return (0 or omitted uses default: 50)." }),
    );
    map.insert(
        "max_tokens".into(),
        json!({ "type": "integer", "minimum": 0, "description": "Approximate token budget for generated context/map/recall (0 or omitted uses default: 1200; otherwise >= 100)." }),
    );
    map.insert(
        "rank_by".into(),
        json!({ "type": "string", "enum": ["centrality", "authority", "churn", "churn_decay", "coupling", "risk"], "description": "Optional ranking lens for 'map': centrality (pagerank), authority, churn, churn_decay, coupling (hub), or risk (rrf)." }),
    );
    map
}

pub(super) fn code_map_schema() -> Value {
    let mut props = core_schema_properties();
    props.insert(
        "start_line".into(),
        json!({ "type": "integer", "minimum": 0, "description": "Optional 1-based start line relative to symbol body for 'expand' (0 or omitted means start of symbol)." }),
    );
    props.insert(
        "end_line".into(),
        json!({ "type": "integer", "minimum": 0, "description": "Optional 1-based end line relative to symbol body for 'expand' (0 or omitted means end of symbol)." }),
    );
    props.insert(
        "compress".into(),
        json!({ "type": "boolean", "description": "Strip comment-only lines and collapse blank runs in 'expand' (default: false)." }),
    );
    props.insert(
        "queries".into(),
        json!({
            "type": "array",
            "items": { "type": "string" },
            "maxItems": 16,
            "description": "List of 1..16 `verb:arg` items for 'batch', or explicit per-lane brief lines for 'plan_lanes'."
        }),
    );
    props.insert(
        "partitions".into(),
        json!({ "type": "integer", "minimum": 0, "maximum": 16, "description": "For 'pack_task' or 'plan_lanes': number of disjoint worker slices/lanes in 2..16 (0 or 1 disables partitioning)." }),
    );
    props.insert(
        "adaptive".into(),
        json!({ "type": "boolean", "description": "For 'pack_task': cut results at the relevance cliff (--adaptive, default: false)." }),
    );
    props.insert(
        "with_graph".into(),
        json!({ "type": "boolean", "description": "For 'pack_task': include a compact Mermaid flowchart of top anchors (default: false)." }),
    );
    props.insert(
        "sections".into(),
        json!({ "type": "boolean", "description": "For 'pack_task': include full `<lego>`/`<compose>` sections instead of compact stubs (default: false)." }),
    );
    props.insert(
        "and".into(),
        json!({ "type": "string", "description": "For 'pattern' (literal grep mode): require lines/files containing this literal too." }),
    );
    props.insert(
        "not".into(),
        json!({ "type": "string", "description": "For 'pattern' (literal grep mode): exclude hits containing this literal." }),
    );
    props.insert(
        "grep_in".into(),
        json!({ "type": "string", "enum": ["code", "any"], "description": "For 'pattern': match only in AST code spans ('code', default) or comments/docs too ('any')." }),
    );
    props.insert(
        "context_lines".into(),
        json!({ "type": "integer", "minimum": 0, "maximum": 10, "description": "For 'pattern': lines of source context around each match." }),
    );
    props.insert(
        "var".into(),
        json!({ "type": "string", "description": "For 'slice': variable name inside the target symbol (omit to list sliceable locals)." }),
    );
    props.insert(
        "flow".into(),
        json!({ "type": "string", "enum": ["back", "fwd", "both"], "description": "For 'slice': transitive flow direction ('back', 'fwd', or 'both')." }),
    );
    props.insert(
        "depth".into(),
        json!({ "type": "integer", "minimum": 0, "maximum": 32, "description": "For 'slice' or 'connect': BFS flow/radius hop limit in 1..32 (0 or omitted uses default)." }),
    );
    props.insert(
        "precision".into(),
        json!({ "type": "string", "enum": ["fast", "scip", "lsp", "hybrid"], "description": "Precision bridge: 'fast' (default ripwire tree-sitter graph), 'scip' (+discovered .scip overlay), 'lsp' (+live escape-lsp compiler facts), or 'hybrid' (SCIP + LSP)." }),
    );
    json!({
        "type": "object",
        "properties": Value::Object(props),
        "required": ["operation"],
        "additionalProperties": false
    })
}
