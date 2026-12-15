---
name: "Code Map and Symbol Edit Mastery"
description: "Use before searching, reading, refactoring, or reviewing any codebase. Teaches structural navigation, context packing, pattern search, lane conflict planning, and atomic symbol edits via `code_map`, `symbol_edit`, and `ripwire`."
metadata:
  opencode/agent: true
---
# Code Map & Symbol Edit Playbook

## When to use

Use on any unfamiliar task, multi-file trace, interface change, bug investigation,
or symbol-level edit instead of cascading `grep` + whole-file `read` loops.

## Workflow by Stage

### 1. Orient, Docs Recall & Architecture
- **Unfamiliar task**: `code_map(operation="pack_task", query="...")` — returns
  ranked signatures, call neighbors, and budgeted bodies in one call. Add
  `adaptive: true` (shrink/grow budget automatically), `with_graph: true` (BFS
  graph expansion), `sections: true` (lego + compose groupings), or
  `partitions: N` (2..16) when splitting work cleanly across parallel subagents.
- **Docs & design memory search**: `code_map(operation="recall", query="...")` —
  searches Markdown/docs indexed alongside code before you guess conventions.
- **Repo health & architecture snapshot**: `code_map(operation="overview", query="report"|"tree"|"external_surface"|"mermaid"|"lint"|"doctor"|"notes"|"skipped")`.
- **Module map & style match**: `communities`, `map(rank_by="authority"|"churn_decay"|"risk"|"coupling")`, `exemplar(query="...")`, and `owners(query="...")`.

### 2. Targeted Lookup, Pattern Search & Reading
- **Find symbol + edit handle**: `code_map(operation="symbol", query="Sym")` or
  `whereis` (across all defs & refs). Returns line numbers and `handle` (`sym#...` or `@FILE:LINE`).
- **Structural / compound search**: `code_map(operation="pattern", query=...)`:
  - Structural AST pattern (tree-sitter `$X` metavariables): `query="fn($A, ...)"`.
  - Raw tree-sitter S-expr: `query="match:(call_expression ...)"`.
  - Compound literal grep: `query="grep:foo(", and="bar", not="// test", grep_in="code"|"any", context_lines=2`.
  - Regex mode: `query="regex:foo.*bar"`.
- **Read only what matters**: `code_map(operation="expand", query="<handle>", compress=true)` strips comments and blank runs instead of pulling an entire file.
- **Test coverage per test file**: `code_map(operation="exercises", path="tests/foo.rs")` lists target symbols exercised by that test file.
- **Multiple lookups in one turn**: `code_map(operation="batch", queries=["find_symbol:Foo", "impact:Foo", "pack_task:bar", "whereis:Baz"])` (up to 16 verbs).

### 3. Edges, Layout, Impact & Deep Lenses
- **Callers / literals**: `references` (automatically cascades `uses` -> `find_referencing_symbols` -> `grep`).
- **Blast radius & deletion guard**: `impact(query="Sym")` and `safe_delete(query="Sym")` before removing or breaking shared definitions.
- **Data/struct layout & affinity**: `layout(query="<Struct>" | "affinity[:Struct]")` for memory layout and field-cluster cohesion.
- **Execution paths & traits**: `path_between` (`A -> B`), `connect` (`A, B, C` + `depth`), `lego(query="TraitOrInterface")`, `slice(query="fn_name", var="x", flow="back"|"fwd"|"both")`, and `trace(query="<stack trace>")`.
- **Precision upgrade**: pass `precision="scip"|"lsp"|"hybrid"` when resolving dynamic dispatch or workspace-wide types.

### 4. Multi-Lane Planning, Atomic Edits & Pre-Stop Verification
- **Multi-agent lane conflict prediction**: `code_map(operation="plan_lanes", query="goal", partitions=3)` or `plan_lanes(queries=["lane 1 brief", "lane 2 brief"])` or `plan_lanes(query="merge:main..HEAD")` predicts file/contract collisions before launching subagents.
- **Preview contract impact first**: `symbol_edit(operation="preview", symbol="file:Sym", content="...")`.
- **Edit atomically by symbol**: `symbol_edit(operation="replace"|"insert_before"|"insert_after", symbol="file:Sym" | "@FILE:LINE", content="...")`.
- **Transactional multi-symbol plan**: `symbol_edit(operation="plan", dry_run=true|false, edits=[{operation, symbol, path, content}, ...])` validates or atomically applies cross-file edits via `ripwire --edit-plan` (with pure-Rust overlap protection fallback).
- **Before wrapping up**:
  - `code_map(operation="pr_context", query="main")` — blast radius + review context for current branch diff.
  - `code_map(operation="awareness")` — forgotten co-change partners + tests to run.
  - `code_map(operation="affected", query="file1,file2")` — test files reaching your changes.
  - `code_map(operation="quality", query="delta"|"hotspots"|"dead_code"|"seams")`.
  - `code_map(operation="verify", query="test_gate" | "<claim>" | "edit_check:Sym")`.
  - `code_map(operation="doc_drift")` and `mentions(query="Sym")` when changing docs or public names.
