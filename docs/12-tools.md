# 12 — Tools

Every tool is a JSON Schema function. Two rules are runtime-enforced:

1. **`expectation` is required** on every call (see [08](08-goals-observer.md)).
   The runtime injects it into the schema and strips it before dispatch.
2. **Output is truncated before it reaches the model.** The limit is part of the
   contract and surfaced in `metadata`.

Tool ids, parameter names, error strings and result metadata matter: models are
prompt-tuned to them and the web client renders by name.

## Built-in registry

Registration order (upstream): `patch, edit, glob, grep, image_generate,
opencode_* , mcp resources, question, read, schedule, shell, skill, subagent,
todowrite, webfetch, websearch, write`. Definitions are sorted by effective
name before the request; that order is part of the prompt-cache key.

Effective model name = `[^A-Za-z0-9_-] → _`, prefixed `<namespace>_` when a
namespace exists. `execute` is reserved for Code Mode.

| id | Params | Semantics | Limits |
|---|---|---|---|
| `code_intel` | `operation`, `path?`, `query?`, `limit?`, `max_tokens?`, `rank_by?`, `start_line?`, `end_line?`, `compress?`, `adaptive?`, `with_graph?`, `sections?`, `queries?`, `partitions?`, `and?`, `not?`, `grep_in?`, `context_lines?`, `var?`, `flow?`, `depth?`, `precision?` | Structural & call-graph code intelligence + read-only repo inspection + AI next-step recommendations (`recommend`, `pack_task`, `recall`, `overview`, `git`, `pattern`, `map`, `communities`, `outline`, `symbol`, `expand`, `impact`, `references`, `safe_delete`, `exercises`, `layout`, `connect`, `path_between`, `affected`, `awareness`, `pr_context`, `plan_lanes`, `trace`, `batch`, `exemplar`, `owners`, `mentions`, `whereis`, `stray`, `verify`, `lego`, `slice`, `cochange`, `doc_drift`, `flags`, `quality`). Optional `precision` (`fast`\|`scip`\|`lsp`\|`hybrid`) overlays `index.scip` and/or `escape-lsp`. **Requires `ripwire` (all `native_index` fallback code removed in v0.11.0)**; auto-installs verified GitHub Release binaries into `<data_dir>/bin/ripwire` unless `ESCAPE_RIPWIRE_AUTO_INSTALL=0`. Cold daemon calls use `ESCAPE_RIPWIRE_COLD_TIMEOUT_MS` (default 120 s) while warm calls use `ESCAPE_RIPWIRE_TIMEOUT_MS` (default 30 s); `pack_task` deduplicates concurrent identical partition requests and auto-excludes detected generated `.js`/`.map` asset bundles. | 50 default `limit`; 1200-token default budget; 16 batch items; 2..16 partitions; 120 s cold / 30 s warm timeout |
| `read` | `path`, `offset?`, `limit?`, `whole?` | File (numbered lines; streaming `BufReader` when paged, >10 MiB supported) or directory listing (`file_type()` first); images/PDF as media; skips cloud-only placeholders; pseudo-file scan cap `1 MiB + 3` | 2000 lines, 50 KiB, 2000 chars/line, media ≤ 10 MiB |
| `write` | `path`, `content` | Overwrite/create, parent dirs, BOM preserved, formatter run | — |
| `edit` | `path`, `oldString`, `newString`, `replaceAll?` | Three-tier replace (exact → Unicode-normalized → line-trimmed) | 0 matches/ambiguous ⇒ error |
| `symbol_edit` | `operation`, `symbol?`, `path?`, `content?`, `edits?`, `dry_run?`, `post_check?` | Atomic AST/symbol edit (`replace` \| `insert_before` \| `insert_after` \| `preview` \| transactional multi-symbol `plan`) via `ripwire --mcp` / `ripwire --edit-plan` (`--dry-run` / `--apply`) with C/C++ + pure-Rust span-matching & atomic multi-file planner fallbacks. Preserves BOM/EOL, rejects overlapping intra-file spans before writing, emits `metadata.files` unified diffs, and optionally returns post-edit contract warnings (`edit_check`) + impacted `tests_to_run` radar (`situational_awareness`). | `MAX_FILE_BYTES` (10 MiB); unique target required |
| `patch` | `patchText` | `*** Begin Patch` envelope: add/delete/update/move, `@@` hunks | all-or-nothing per file |
| `glob` | `pattern`, `path?`, `exclude?`, `hidden?`, `no_ignore?`, `include_dirs?`, `max_depth?`, `sort_by?`, `limit?` | Parallel `ignore::WalkBuilder::build_parallel()` with bounded top-K `BinaryHeap` (`path`\|`mtime`) | 100 default, 60 s |
| `grep` | `pattern`, `path?`, `include?`, `exclude?`, `output_mode?`, `context?`, `before?`, `after?`, `literal?`, `caseSensitive?`, `hidden?`, `no_ignore?`, `max_filesize?`, `offset?`, `limit?` | Parallel `build_parallel()` with one reused `Searcher` per thread, cancellation-aware, excludes `.git` and protected secrets | 100 default, 60 s, 2000-char lines |
| `shell` | `command`, `workdir?`, `timeout?`, `background?` | Shell exec with bounded `CaptureBuffer` (10 MiB head/tail split, separate stdout/stderr, `0700` 8-slot atomic spill rotation, `10 KB` tail byte snap, `500ms` post-exit drain timeout, Windows `cmd.exe` newline guard) | 120 s foreground default; `0` = no timeout; 2000 lines/50 KiB tail |
| `todowrite` | `todos[{content,status}]` | Replace the todo list | registered only if `experimental.todo` |
| `subagent` | `agent`, `description`, `prompt`, `model?`, `sessionID?`, `background?`, `partitions?`, `partition_index?`, `partition_count?` (+ our fields) | Child session (or `partitions` 2..16 graph-partitioned parallel worker fan-out with disjoint `<partition>` + `<shared_core>`); a completed child that exhausted its step budget keeps `status: "completed"` and adds the qualifier line | depth 1 upstream; ours see [05](05-subagents.md) |
| `skill` | `id` | Load `<skill_content>` + base dir + file sample | permission `skill` |
| `question` | `questions[{question,header,options[{label,description}],multiple?}]` | Asks the user via a Form | non-empty |
| `webfetch` | `url`, `format?: text\|markdown\|html`, `timeout?` | GET → text; redirects checked | 30 s default, 120 max, byte cap |
| `websearch` | `query`, `numResults?`, `timeout?` | Zero-config web search: DuckDuckGo HTML (`https://html.duckduckgo.com/html/`) by default, unwrapping `uddg` redirects into canonical URLs; when `OC_SEARXNG_URL` is set, queries `{url}/search?format=json` first and falls back to DuckDuckGo. Returns up to N Markdown results (title, URL, snippet); `metadata {query, provider:"searxng"|"duckduckgo", count}` | 8 results default / 20 max; 20 s timeout default / 60 s max |
| `image_generate` | `prompt`, `images?[1..8]`, `model?`, `path?` | Background image job | only with an image model + `experimental.image_generate`; 20 MiB input, 30 min |
| `lsp` | `operation`, `filePath`, `line`, `character` | Definition/references/hover/symbols/call hierarchy | see [11](11-lsp.md) |
| `lsp_diagnostics` | `path` | Cached diagnostics | ours |
| `mcp_<server>_<tool>` | server schema + `expectation` | MCP call | 12 h |

Code Mode (when enabled): `execute {code}` with a JS sandbox and a catalog of
`tools.*`; `opencode_session_rename`, `opencode_session_move`,
`opencode_worktree_{create,list,remove}`, `opencode_models`,
`opencode_list_mcp_resources`, `opencode_read_mcp_resource`,
`opencode_schedule_*` (gated by `experimental.schedules`). `evaluate` is not a
tool; Code Mode is a tool transport, not an extra loop.

Our additions: `subagent_model`, `talk`, `roster`, `session_write`, `digest`
(supports `raw: true`, `offset`, `limit` without a scribe model), `key_health`
(supports `query`, `curated_only`, `currentSession`, `subagentModelOverrides`),
`box_*`, `goal_*`, `job`, `skill_write`, `skill_lint`, `code_intel` (alias
`code_map`), `symbol_edit` — see their docs ([05](05-subagents.md), [33](33-jobs.md)).

**P2 shipped additions (Wave D):** the `job` tool gains an optional `deploy`
action (`serviceID` required; `repoID?`, `recipeID?`, `artifactPath?`,
`targetPath?`, `version?`, `dryRun?`, `sessionID?`; camelCase primary with
snake_case aliases) gated by the single PDP (profile `deploy` grant + configured
workspace manifest service). Workspace manifest `livePaths`, top-level/repo
`protectedPaths` and default `*.db`/`*.db-wal`/`*.db-shm` patterns deny ordinary
side-effect tools (`write`/`edit`/`patch`/`symbol_edit`/`shell`/`job`) with
`reasonCode: "live_path_protected"` (`source: "manifest_live_path"`, alternative
`{kind:"tool", tool:"job", description:"Use Safe deploy (job deploy)."}`) and a
durable `policy.denied`; reads stay allowed and only a deploy job may write live
paths. See [14](14-config-permissions.md) and [34](34-mission-runtime.md) §6.1.

## Input repair and validation

Before schema validation and authorization, a centralized schema-guided repair
pass (`crates/escape-runtime/src/turn/tools/repair.rs`, max depth 6) coerces
stringified objects/arrays, `"20"→20`, `"true"→true`, drops optional `null` and
empty-string `""` placeholders (preserving meaningful empty edit replacements),
prunes empty strings inside optional string arrays (`[""]→[]`), and neutralizes
strict/grammar-decoder all-keys filler payloads (such as `partitions: 2,
partition_index: 0, partition_count: 2` on `subagent` continuation/fresh spawn,
or `role: "worker"` / `spawn.allow: false` when spawning coordinators). Then
validation. On failure the model gets:

```
Invalid arguments for tool "<t>":
- <path>: <message>          (max 5 issues)

Arguments provided:
<JSON>

Update the arguments and call the tool again.
```

Never a 500, never a silent default.

## Result shape

```jsonc
{
  "output": "text for the model",
  "content": [{"type":"text","text":"…"} | {"type":"file","uri":"…","mime":"…"}],
  "metadata": {"truncated": true, "outputPath": "…", "exit": 1}
}
```

- If `content` is absent/empty, the runtime uses `{"type":"text","text":<output>}`.
- Declared output schema violations are `Tool.Error`, not a success.
- `Tool.Error {message, error?, metadata?}` → `session.tool.failed`; provider
  sees `is_error:true` and JSON `{error, content}`.
- Metadata keys the UI reads: read `{truncated}`, shell
  `{status,truncated,exit?,signal?,timeout?,shellID?}`, glob `{count,truncated}`,
  grep `{matches,truncated}`, edit/patch `{files:[{file,patch,status,additions,
  deletions}]}`, subagent `{sessionID,status,stepLimit?,steps?}`, execute
  `{toolCalls,error?}`.

## Truncation

Generic: text ≤ 2000 lines and ≤ 50 KiB. If over, the full text is written to
`<data>/tool-output/tool_<id>`, the model sees the first N lines and:

```
[showing lines 1-N of M; full output saved to <path>]
```

`metadata {truncated:true, outputPath}`. If `metadata.truncated` is already set,
the generic pass is skipped. Config `tool_output {max_lines, max_bytes}`.

Shell uses the **tail** (last N lines), not the head: compiler/test errors are
at the end. MCP results cap at 1 MiB; media at 15 MiB per part.

## File tools

`read` output:

```
Read file <path>, lines A-B
<n>: <line>
```

Whole-file path only when ≤ 50 KiB and no offset/limit. Directories are listed
sorted, dirs first, `name/` suffix. Binary detection is a NUL byte in the
consumed range. `offset` is 1-based; `limit` is capped at 2000.

`edit` matching:

1. identical old/new → error;
2. empty old → error;
3. raw byte match (preserves CRLF);
4. LF-normalized exact match;
5. Unicode-normalized (quotes, dashes, spaces);
6. line-based `trimEnd()` match.

Offsets are remapped to the source; replacements use the matched region's line
endings (LCS alignment). 0 matches and >1-without-`replaceAll` are errors with
the upstream wording.

`patch` grammar: `*** Begin Patch` … `*** Add File: p` / `*** Delete File: p` /
`*** Update File: p` (+`*** Move to:`) / `*** End Patch`, `@@` context hunks.
All files are locked before apply; a partial failure reports what completed.

Per-model selection: if the model id contains `gpt-`, is not `oss`, and is not
`gpt-4`, expose `patch` and hide `edit`/`write`; otherwise the reverse.

## Shell

- Parse with `shell-words`; if the command is a simple argv form, execute
  directly; otherwise use the configured shell with `-c`.
- Shell selection: `bash|sh|zsh|ksh` (login) on Unix; `pwsh → powershell →
  git-bash → COMSPEC` on Windows. fish/nu are denied.
- `workdir` must be a directory inside the location unless
  `external_directory` is allowed.
- Env: session env, then `TERM=xterm-256color`, `OPENCODE_TERMINAL=1`,
  `AGENT=1`, `OPENCODE=1`, `AI_AGENT||=opencode`, `OPENCODE_SESSION_ID`.
- No PTY by default; `background:true` returns a shell id and streams
  `session.shell.*`; foreground streams chunks and publishes progress every 2 s.
- Cancel: `SIGTERM`, then `SIGKILL` after 3 s; process group/Job Object.
- File-backed output is capped as above; the full file is referenced in
  metadata and usable by `digest`.

## Subagent output

Foreground completes with:

```jsonc
{"sessionID":"ses_…","status":"completed","output":"final text only"}
```

Model content:

```
<subagent sessionID="ses_…" state="completed">
final text
</subagent>
```

Background returns `status:"running"` and a do-not-poll instruction. The parent
never receives the child's tool log; `digest` is the pull path.

## Dynamic descriptions

Descriptions are static per tool except:

- `shell` rewrites its description with the selected shell and OS;
- `subagent` appends the available subagent roster;
- `websearch` removes itself when disabled;
- `patch` toggles `edit`/`write`.

These are computed per request from the step snapshot. A plugin transform that
changes the tool set triggers `instructions.updated` and a new snapshot; an
in-flight request is never mutated.

## Permission actions

`read, edit, glob, grep, shell, code_intel, subagent, skill, webfetch, websearch,
todowrite, question, image_generate, external_directory, list_mcp_resources,
read_mcp_resource, lsp, box:read, box:write, goal, lane, skill:write`, plus the full
MCP tool name. Legacy/V1 aliases (`bash→shell`, `task→subagent`,
`write|patch|symbol_edit→edit`, `code_map→code_intel`) are accepted in config and never emitted. (`symbol_edit` preview uses `read`.)
Pipe-target output-shaping filters (`head`, `tail`, `wc`, `sort`, `uniq`, `cut`, `tr`) with no file/path operands following an already-permitted upstream shell segment (such as `git log ... | head -n 50`) are exempt from `push_shell_search_denies` on read-only workers, while standalone search/file commands (`rg`, `grep`, `find`, `cat`, `head <file>`, `ls`) remain denied.

Every file tool asserts `external_directory` before its own action when the
path escapes the location.

## Build lanes (ours)

`shell` classifies build/test commands (`cargo`, `npm/pnpm/bun/yarn`, `go`,
`pytest`, `dotnet`, `gradle`, `mvn`) and routes them through `LaneService`.
The unclassified path executes inline; a classified call enqueues a ticket,
then blocks in `lane.wait` with the caller's timeout (5 min default) and returns
the ticket's output tail once it settles. A coalesced call joins the existing
run first, so identical work is awaited once. The `lane` tool is the coordinator
surface: `queue`, `order`, `status`, `wait`, `cancel`, `notify`.
`lane.queue` accepts an optional `tree_rev` (opaque caller-supplied tree state)
and returns `{id, subscribed}`: identical `(lane, command, cwd, tree_rev)`
submissions reuse the active ticket and add the caller as a subscriber.
`lane.wait {ticket, timeout_ms?}` blocks until the ticket is terminal and
returns `{ticket}`, the same view `status` gives. On timeout it returns
`{ticket, timedOut: true}` with the current state and no error, and never
cancels the run; `timeout_ms` defaults to 300000 (5 min) and `0` waits until
terminal. A subscriber that stops waiting calls `unsubscribe(id,
caller_session)`: the run continues for its owner and every other subscriber,
and only the last interested party stops it. `cancel` is explicit and no
timeout path calls it.
Safety does not depend on the model: the lane semaphore is enforced in Rust.
See [05](05-subagents.md).
