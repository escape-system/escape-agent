---
name: "Code Map and Symbol Edit Mastery"
description: "Use before searching, reading, refactoring, or reviewing any codebase. Teaches structural navigation, context packing, and atomic symbol edits via `code_map`, `symbol_edit`, and `ripwire`."
metadata:
  opencode/agent: true
---
# Code Map & Symbol Edit Playbook

## When to use

Use on any unfamiliar task, multi-file trace, interface change, bug investigation,
or symbol-level edit instead of cascading `grep` + whole-file `read` loops.

## Workflow by Stage

### 1. Orient & Architecture
- **Unfamiliar task**: `code_map(operation="pack_task", query="...")` — returns
  ranked signatures, call neighbors, and budgeted bodies in one call. Add
  `partitions: N` (2..16) when splitting work cleanly across parallel subagents.
- **Module map**: `code_map(operation="communities")` or `code_map(operation="map", rank_by="authority"|"churn_decay"|"risk"|"coupling")`.
- **Match existing style before writing new code**: `code_map(operation="exemplar", query="...")` (kind token `fn|method|class|struct|iface|var` or plain task text).
- **Ownership**: `code_map(operation="owners", query="...")`.

### 2. Targeted Lookup & Reading
- **Find symbol + edit handle**: `code_map(operation="symbol", query="Sym")` or
  `whereis` (across all defs & refs). Returns line numbers and `handle` (`sym#...` or `@FILE:LINE`).
- **Read only what matters**: `code_map(operation="expand", query="<handle>", compress=true)` strips comments and blank runs instead of pulling an entire file.
- **Multiple lookups in one turn**: `code_map(operation="batch", queries=["find_symbol:Foo", "impact:Foo", "pack_task:bar", "whereis:Baz"])` (up to 16 verbs).

### 3. Edges, Impact & Deep Lenses
- **Callers / literals**: `references` (automatically cascades `uses` -> `find_referencing_symbols` -> `grep`).
- **Blast radius before editing shared APIs**: `impact`.
- **Execution paths**: `path_between` (`A -> B` directed) or `connect` (`A, B, C` + optional `depth` radius 1..12 undirected subgraph).
- **Trait/interface implementations**: `lego(query="TraitOrInterface")`.
- **Intra-procedural data flow**: `slice(query="fn_name", var="x", flow="back"|"fwd"|"both")`.
- **Stack trace mapping**: `trace(query="<pasted stack trace>")`.
- **Precision upgrade**: pass `precision="scip"|"lsp"|"hybrid"` when resolving dynamic dispatch or workspace-wide types.

### 4. Atomic Edits & Pre-Stop Verification
- **Preview contract impact first**: `symbol_edit(operation="preview", symbol="file:Sym", content="...")`.
- **Edit atomically by symbol**: `symbol_edit(operation="replace"|"insert_before"|"insert_after", symbol="file:Sym" | "@FILE:LINE", content="...")`. Check `contract_warnings` and `tests_to_run` in the receipt.
- **Before wrapping up**:
  - `code_map(operation="awareness")` — forgotten co-change partners + tests to run.
  - `code_map(operation="affected", query="file1,file2")` — test files reaching your changes.
  - `code_map(operation="quality", query="delta"|"hotspots"|"dead_code"|"seams")`.
  - `code_map(operation="verify", query="test_gate" | "<claim>" | "edit_check:Sym")`.
  - `code_map(operation="doc_drift")` and `mentions(query="Sym")` when changing docs or public names.
