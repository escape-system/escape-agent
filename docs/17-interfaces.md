# 17 — Phase 1/2 interface contracts (agent coordination)

## PTY Protocol v2, Static/SSE Streaming & Interactive Git API (additive)

- **PTY WebSocket (`/api/pty/{id}/connect`)**:
  - Supports `?protocol=2`: Text frames carry JSON control payloads (`{"cursor": n, "truncated"?: true}`) and Binary frames carry 100% pure raw PTY bytes (no `0x00` prefix collision). Legacy callers omitting `protocol` keep `0x00`-prefixed binary control frames.
  - Per-terminal `watch::Receiver<(u64, bool)>` (`PtyManager::watch_output`) avoids global broadcast lag and unnecessary byte copies; `PtyOutput.truncated` + `utf8_chunk_end` + `PtyManager::nudge_redraw` (`SIGWINCH` bounce) prevent mid-escape corruption on ring eviction; `COLORTERM=truecolor` is set by default; dedicated bounded writer thread keeps writes off Tokio workers; 20 s WebSocket Ping keepalive and bounded outbound queue prevent slow clients from blocking `q`/`Ctrl-C`.
- **Interactive Git / VCS routes (`/api/vcs/*`, additive)**:
  - `GET /api/vcs/summary` (rich `--porcelain=v2 --branch -z`: `branch?`, `upstream?`, `headOid?`, `state?`, `detached`, `ahead`, `behind`, `conflicted[]`, `staged[]`, `unstaged[]`, `untracked[]`)
  - `GET /api/vcs/diff/file?path=&mode=&base=&context=` (single-file diff, default full context)
  - `POST /api/vcs/{stage,unstage,discard,hunk,commit,branch/checkout,fetch,pull,push,conflict/resolve,abort,stash}`
  - `POST /api/vcs/branch`, `DELETE /api/vcs/branch`, `GET /api/vcs/commit/last`, `GET /api/vcs/commit/{oid}`, `GET /api/vcs/remote`, `GET /api/vcs/log`, `GET /api/vcs/conflicts`, `GET /api/vcs/stash`, `POST /api/vcs/stash/{index}/{apply,pop}`, `DELETE /api/vcs/stash/{index}`, `GET /api/vcs/stash/{index}/diff`, `GET /api/vcs/blame`
  - Location-scoped `.git/` watcher emits ephemeral SSE `vcs.branch.updated` and `vcs.status.updated` without spawning `git` when unchanged.
  - Fixes silent 16 KiB/32 KiB truncation in `status`, preserves complete chunks on >10 MiB diff caps, caps inline untracked `diff --no-index` calls to 40 per bulk diff, and passes `--no-optional-locks -c core.fsmonitor=false -c core.longpaths=true`.
- **HTTP Streaming & Static Assets**:
  - `TCP_NODELAY` enabled on served TCP listeners; `TraceLayer` scoped to API routes only.
  - `static_files` uses `RwLock` LRU (2 MiB per-file, 24 MiB total), skips `metadata` syscalls on immutable `_assets/*` hits, serves zero-copy `Body::from(...)` with exact `Content-Length` and optional `.br` pre-compressed sidecars, streams >2 MiB files via 64 KiB async chunks, and runs hashing/gzip off Tokio workers.
  - `sse` tracks `last_activity` instead of resetting the Tokio timer wheel per token; `GET /api/session/{sid}/log` streams replay batches incrementally via `stream::unfold`, closes on broadcast lag, and honors `Last-Event-ID`.
  - `GET /api/fs/read/*` streams Range and >1 MiB reads from disk without full-file buffering.
  - `escape-store` enables `PRAGMA mmap_size=134217728` and `journal_size_limit=67108864`, and uses `try_lock` slot selection in `ReadPool`.

This file exists so parallel workstreams do not invent conflicting APIs. It is
authoritative for names and ownership; implementations may add methods but must
not rename these. If an implementation must deviate, it reports the deviation
in its handoff and updates this file.

> [!IMPORTANT]
> **Escape Agent v2** — All workspace crates are renamed `oc-*` → `escape-*`
> (`crates/escape-*`), binary is `escape-agent`, env vars are `ESCAPE_*`, HTTP
> headers are `x-escape-*` (`x-escape-directory`, `x-escape-capabilities`,
> `x-escape-ticket`, `x-escape-path`, `x-escape-config-reloaded`), and canonical
> config is `~/.config/escape-agent/escape.jsonc` (project `.escape-agent/`).
> Default permission effect is `Allow` (`permissions_policy.shell_search_policy`
> defaults to `"allow"`), and `tools.search.{include_gitignored,include_hidden}`
> default to `true`. `ConfigService` hot-reloads atomically via
> `RwLock<Arc<ConfigSnapshot>>` + 1.5s polling watcher + ephemeral SSE
> `config.updated`. Live config control-plane routes (no restart):
> `GET`/`PATCH /api/config`, `PATCH /api/experimental/config` (compat alias),
> `GET /api/config/{state,schema,raw,history}`, `PUT /api/config/raw`,
> `POST /api/config/{reload,reset,rollback,migrate-legacy,evaluate}`.
> Schema `FieldKind::Model` accepts either a model ref string
> (`provider/model[#variant]`) or normalized `{ providerID, model, variant? }`.
> External LLM providers `opencode-go` / `opencode` (Zen) remain supported.
> Historical sections below retain original `oc-*` names where unchanged.

## Landed APIs — source is normative after landing

These crates are implemented and green. The signatures below are the actual
public surface; `cargo doc -p <crate> --no-deps` is the reference.

### `escape-types`
- Wire modules: `session`, `message`, `inbox`, `permission`, `agent`, `file`,
  `config`, `payload` (+ existing `id`, `event`, `location`, `info`, `error`).
- `MessageBody::Assistant(Box<AssistantMessage>)` and
  `AssistantPart::Tool(Box<ToolPart>)` (boxed to keep the enum small; serde is
  unchanged on the wire).
- `SessionInfo.location` is `SessionLocation { directory, workspaceID? }`
  (exact `Session.Info`); `LocationInfo` also exists for envelopes.
- `InboxItem` carries `sessionID` and `time` in addition to the doc fields.
- `ConfigPatch.shell: Option<String>` cannot express unset; use a dedicated
  clear path later.
- Typed payloads implement `EventPayload` (`TYPE`, `DURABLE`, `VERSION`,
  `data()`, `into_envelope(location)`).
- Compaction lifecycle payloads are durable v1 events published after the
  matching commit: `SessionCompactionStarted`/`Ended`/`Failed`
  (`session.compaction.started|ended|failed`), plus the advisory
  `SessionCompactionSuggested` (`session.compaction.suggested`, durable v1);
  ephemeral `session.compaction.delta` is not implemented, though the vendored
  UI still carries a dead handler for it. `CompactionTrigger`
  (`guard|overflow|manual|observer|command`) is the authoritative cause; the
  legacy `reason` string stays for compatibility and no longer carries the
  trigger (see *Peer messages and deterministic compaction* below).
- `Tokens.input` is **non-cached**; `Tokens::prompt_tokens()`
  (`input + cache.read + cache.write`) is the inclusive prompt size used for
  context/compaction math (a fully cached step can report `input == 0`).
- `Session.Info.tokens` is **cumulative** for the whole session;
  `session.usage.updated.tokens` is **per-step** current-context usage and is
  ephemeral (not durable, not replayed).
- `SessionExecutionStepLimit` (`session.execution.step_limit`, durable v1,
  `{sessionID, steps}`) plus the public helpers `STEP_LIMIT_PREFIX`,
  `step_limit_reason(n)` (`"step limit reached after {n} steps"`) and the strict
  `parse_step_limit(&str) -> Option<u64>` are re-exported from the crate root.
  The payload is the **qualifier of a succeeded terminal**: it is published
  after `session.execution.succeeded`, never as a terminal itself, and `steps`
  is the exhausted budget.
- Mission runtime P1 (shipped): root-exported `CapabilityAction` (dotted wire
  strings), `CapabilityGrant`, `CapabilityProfile`, `MissionStatus`,
  `PlanNodeStatus`, `RecipeScope`, `VerificationRecipe`
  (`DEFAULT_RECIPE_TIMEOUT_MS = 1_800_000`, `timeout_ms_or_default()`); payloads
  in `payload/{mission,plan,verification,wait}.rs` — full list and durability in
  `## Mission Runtime` below.

### `escape-store`
- `Store::{open, open_memory}`, `Store: Clone`; bodies are wire `Value`.
- Sessions: `create_session`, `get_session`, `list_sessions`, `patch_session`,
  `delete_session`; `SessionPatch` fields `title/agent/model/metadata/
  permissions/directory/path/revert/archived`.
- Messages: `append_message`, `get_message`, `list_messages`,
  `update_message`; `MessageQuery::new`.
- Inbox: `enqueue`, `enqueue_steer`, `enqueue_materialized`,
  `list_inbox`, `promote_inbox`, `cancel_inbox`, `consume_inbox`,
  `mark_peer_cancelled`, `set_delivery`; duplicate id → `Conflict`.
  `enqueue_steer` is additive: one transaction commits the `steer` inbox row
  and its message row (payload + `time.created`), so a failed admission leaves
  no executable row behind; `queue` delivery and unknown kinds are `Invalid`.
  `enqueue_materialized(&NewInbox) -> (InboxRow, MessageId)` does the same for
  any materialisable kind (`peer`/`observer`/`user`/`synthetic`): inbox row and
  `synthetic` transcript row commit in one transaction, the message carries
  `metadata.inboxID` plus the merged peer metadata, and the message `seq` comes
  from the normal session sequence at admission time. Control kinds (`move`,
  `compaction`) have no transcript row and are `Invalid`.
  `consume_inbox(session_id, id)` deletes only the pending row (doorbell case,
  never touches `session_message`); `mark_peer_cancelled(session_id, id)` sets
  `metadata.cancelled` on an existing peer row and never deletes it.
- Inbox wire types: `peer` and `observer` are additive inbox kinds promoted
  (and reported by `list_inbox`/`enqueue_steer`) as `synthetic`, because the
  message union carries no such type; the sender identity stays in the payload
  (`metadata.source`, `from`, `agent`, `kind`). Promotion still happens before
  `session.inbox.delivered` is published, so the durable event order is
  unchanged.
- Events: `append_event` (persists + projects + dense seq in one transaction),
  `events_after`.
- `promote_inbox` promotes two row shapes: a plain `enqueue` row gets a fresh
  `seq`, the inbox row is deleted and the message inserted; an already
  materialised row (`metadata.inboxID` present on the message) is flipped in
  place instead — `metadata.delivered = true` (+ `deliveredAt`) on the existing
  message, inbox row removed, original `seq`/`time_created` kept. Returns the
  message; `None` for absent/control items.
- `create_session` auto-creates the owning `project` row.
- Legacy memory (`memory`, `memory_fts`, `write_memory`, etc.) was removed in
  migration `0015`; cross-session knowledge uses `project`-scoped Context Boxes
  (`docs/25-context-boxes.md`) with secret validation (`ensure_no_secret`).
- Tree/subagent: `create_session_with_tree`, `set_session_policy`,
  `session_node`, `children`, `peers`, `session_tree`, `increment_child_count`.
  `SessionNodeRow.peer_id` is extracted from `metadata.peerID` without a schema
  migration; `session_tree` and `delete_session` traverse both `parent_id` and
  `metadata.peerID` links. `list_sessions` excludes `metadata.peerID` rows when
  filtering roots (`parent_id = Some(None)`) and includes them under
  `parent_id = Some(Some(id))`.
- Agentic: `set_goal`/`get_goal`/`update_goal`/`list_goals`,
  `record_observation`/`settle_observation`/`list_observations`,
  `record_repair`/`list_repairs`.
- Forms: `create_form(NewForm)`, `list_forms(Option<&str>)`,
  `get_form(session_id, id)`, `reply_form(session_id, id, reply)`,
  `cancel_form`/`cancel_form_with_message`. Duplicate id → `Conflict`, a
  settled form → `Conflict`, missing session → `NotFound`.
- Saved permissions: `save_permission_rule`, `list_saved_permissions`,
  `update_saved_permission`, `delete_saved_permission`.
- Instructions: `instruction_entries`, `set_instruction_entry` (the store
  deletes the row when the value is `None`).
- Session maintenance: `message_seq`, `truncate_session(session_id, seq)`
  (deletes messages and inbox rows at/after `seq` in one transaction).
  `time_viewed` is written only by the `session.viewed` projector
  (`append_event`), which keeps it monotonic.
- Jobs & conveyor history (`oc_store::job`): `save_job(&Value)`, `list_jobs(limit)`,
  `jobs_all()` (no page limit, `queued` ascending) for boot restore, plus compat
  migration reading any prior `lane_ticket` rows alongside `job`.
- Legacy lane history: `save_lane_ticket(&Value)`, `lane_tickets(limit)`,
  `lane_tickets_all()` kept as table compat during migration to `job`.
- Projects: `list_projects(archived)`, `get_project`, `update_project`.
- Credentials: `create_credential(NewCredential)`, `list_credentials()`,
  `get_credential(id)`, `update_credential(id, CredentialPatch)`,
  `delete_credential(id)`, `activate_credential(id) -> Result<Value,
  StoreError>`. `NewCredential`/`CredentialPatch` are public (serde camelCase).
  Value must be `{type: "oauth"|"key"|"external", …}`; at most one active
  credential per integration, cleared atomically in the same transaction.
- Worktrees: `list_worktrees(project_id: Option<&str>)`,
  `create_worktree(NewWorktree)`, `get_worktree(id)`, `delete_worktree(id)`.
  `NewWorktree` is public. Rows emit only `Worktree.Info = {directory}`;
  `(project_id, directory)` duplicates are a `Conflict`.
- Schedules: `create_schedule(NewSchedule)`, `list_schedules(Option<&str>)`,
  `get_schedule(id)`, `update_schedule(id, SchedulePatch)`,
  `delete_schedule(id)`, `pause_schedule(id)`, `resume_schedule(id)`,
  `due_schedules(now_ms, limit)`, `mark_schedule_fired(id, ScheduleOutcome,
  next_due_at, run_count)`. Public types: `ScheduleWhen` (tagged
  `in|at|every|cron` + optional `tz`), `ScheduleAction` (`prompt`),
  `ScheduleEnds` (`after?|at?|times?`), `ScheduleOutcome`
  (`fired|late|skipped|disabled|failed`), `NewSchedule`, `SchedulePatch`, and
  `duration_ms(&str)`. `ScheduleWhen::first_due`/`next_after` own the timing
  math: relative triggers use epoch arithmetic, `at` accepts RFC 3339 or epoch
  ms, `every` is ≥ 1 minute and keeps its phase, cron is five-field. Zones are
  `UTC` or numeric `±HH:MM`; IANA names are `Invalid` (never coerced to UTC).
- Snapshots: `NewSnapshot` and `SnapshotRow` are public. Methods:
  `insert_snapshot(NewSnapshot)`, `snapshots_after(session_id, seq)`,
  `earliest_snapshots_after(session_id, seq)` (one row per path, minimum
  `seq`/`id`) and `delete_snapshots_after(session_id, seq)`. All boundaries are
  inclusive (`seq >= boundary`) because a pre-write capture belongs to the
  message it precedes. Rows carry `message_id`, `tool_call_id`, absolute `path`,
  `existed`, `skipped`, optional pre-image `content`, and `time_created`.
- Mission ledger P1 (shipped, migration `0020_mission_ledger`,
  `src/mission/{mod,types,repo,events,plan,audit}.rs`, projections
  `src/event/project_mission.rs`): `MissionRow`/`NewMission`/`MissionUpdate`,
  `MissionEventRow`/`NewMissionEvent`, `PlanNodeRow`/`NewPlanNode`,
  `PolicyDeniedRow`, `MissionDeliveryRow`; methods `create_mission`,
  `get_mission`, `active_mission`, `latest_mission`, `update_mission`,
  `append_mission_event`, `mission_events`, `upsert_plan_node`,
  `set_plan_node_status`, `list_plan_nodes`, `insert_policy_denied`,
  `list_policy_denied`, `claim_delivery`, `list_deliveries`,
  `count_delivery_prefix` — details in `## Mission Runtime` below.

### `escape-config`
- `ConfigService::load(LoadOptions { directory, env })`; `entries()`
  (`ConfigEntry`, use `to_value()` for the wire), `merged()`, `agents()`,
  `agent(id)`, `evaluate(agent, action, resource)`, `skills_roots()`,
  `mcp_servers()`, `shell()`, `model()`, `diagnostics()`, `default_agent()`.
- Skills: `skills()` and `skill(id)` are the load-time global snapshot;
  `rescan_skills()` re-walks the same roots without updating it. Turns and the
  `skill`/`skill_write`/`skill_lint` tools resolve through
  `skills_for(directory) -> Arc<Vec<SkillInfo>>`, which scopes discovery to the
  session directory: project-scope roots outside it are dropped and its own
  `.opencode` ancestors are scanned instead, while global config roots,
  `skills[]` directories and the per-user `.claude`/`.agents` roots stay
  visible. An empty `directory` returns the snapshot; a relative one resolves
  against the load directory. The result is cached per directory until
  `invalidate_skills()`, which keeps the snapshot and drops the per-directory
  entries after a `SKILL.md` write.
- Instructions: `instructions()` is the load-time snapshot (the walk up from the
  `ConfigService::load` directory, outermost first). Turns resolve through
  `instructions_for(directory) -> Arc<Vec<InstructionFile>>`, which re-walks
  that directory's ancestor chain for `AGENTS.md`, `CLAUDE.md` and
  `.opencode/AGENTS.md`, outermost (most-shared) first, so a session never
  inherits the server repository's files. An empty `directory` returns the
  snapshot; a relative one resolves against the load directory. The result is
  cached per directory until `invalidate_instructions()`, which keeps the
  snapshot and drops the per-directory entries; edited contents are re-read
  every turn, so only added or removed files need the invalidation.
- Workspace recipes (P1 shipped): `load_workspace_recipes(start) ->
  Result<WorkspaceRecipes, WorkspaceError>` (`src/workspace.rs`; JSONC
  `.escape-agent/workspace.json` at `start` or nearest ancestor, absent → empty
  default; shapes `WorkspaceRecipes { manifest_path, root, repos, verification }`,
  `WorkspaceRepoRecipes { id, root, verification }`; top-level `verification` and
  `repos[].verification` parse into `oc_types::VerificationRecipe`; validation
  rejects duplicate repo/recipe ids, empty id/command and `version != 1`;
  helpers `recipes_for_repo_root` (matching repo else top-level fallback),
  `recipes_for_repo_id`, `is_empty`). The full P2 manifest (protected/live
  paths, services, budgets) is parsed strictly by `load_workspace_manifest`
  below while this lenient P1 recipe view stays compatible.
- Malformed files are diagnostics, not load failures.
- `serde_json` `preserve_order` is enabled by this crate.

### `escape-llm`
- `Catalog::{embedded, from_snapshot, from_snapshot_with_config, apply_config,
  models, providers, providers_iter, models_iter, first_model, provider_models,
  model_count, provider_count, resolve, upsert_provider, upsert_provider_models}`;
  embedded upstream snapshot (7.9 MB).
- `LlmClient::{new, stream, http_client, rate_limits, record_rate_limit,
  with_hook, set_hook, hook, with_retry_policy, with_timeouts}` and
  `SharedLlmClient::{new, http_client, rate_limits, set_hook, hook,
  resolve_model, dynamic_models}`. There is no `new_with_hook`: `with_hook` is
  the builder on `LlmClient`, `set_hook` the setter on `SharedLlmClient`.
- `LlmTransportHook` (`handles`, `stream -> HookStreamFuture`,
  `resolve_model`, `dynamic_models`) in `hook.rs` lets an OAuth gateway own
  transport while the shared client keeps one HTTP pool and rate-limit log.
- `quota`: `QuotaCapability`, `provider_quota_capability`,
  `ProviderRateLimit`, `extract_rate_limit`, `ProviderQuotaTarget`,
  `QuotaWindow`, `ProviderBalanceSummary`, `ProviderApiSpend`,
  `ProviderQuotaProbeResult`, `fetch_provider_quota`,
  `fetch_provider_quotas`, `parse_reset_timestamp` are re-exported at the
  crate root; `parse_rfc3339_ms`, `default_http_client` and `now_epoch_ms` are
  public but only as `oc_llm::quota::*`.
- `catalog::discovery` (provider-independent discovery, landed):
  `DiscoveryApi`/`DiscoveryAuth`/`DiscoveryTarget`/`DiscoveredModels`/
  `DiscoveryApplied`, `fetch_discovery`, `parse_discovery_body`,
  `apply_discovered_models`, `is_plausible_discovery`, `discovery_cache_path`,
  `discovery_cache_path_for`, `MAX_DISCOVERY_PAGES`, `DEFAULT_ANTHROPIC_PACKAGE`/
  `DEFAULT_GEMINI_PACKAGE`/`DEFAULT_OPENROUTER_PACKAGE`. Discovery is additive and never prunes; the
  contract is in the `## escape-llm` section below.
- `LlmEvent`/`LlmMessage`/`ToolDef`/`LlmOptions`/`Usage` in `event.rs`;
  `Protocol::Unsupported` for providers not yet implemented.
- Retries 2s→10s, 10 attempts, jitter ±25% on the exponential term only;
  `RetryPolicy::max_retry_after` defaults to **60 s** (was 15 min). The
  provider's `retry-after` is a documented **floor**:
  `delay() = max(backoff, min(hint, max_retry_after))` with a final
  `.min(max(max, max_retry_after))` clamp (`crates/escape-llm/src/retry.rs:81-82`),
  so jitter can spread our own backoff but never shortens the wait the provider
  asked for. The outer clamp never binds with the shipped defaults
  (`max` 10 s, `max_retry_after` 60 s): the inner term is already ≤ 60 s, so it
  is a defensive ceiling, not a behaviour. Mid-stream failures emit
  `ProviderError` (no replay).
- `oc_llm::parse_retry_after(&str) -> Option<Duration>` accepts `delta-seconds`
  (fractional tolerated for test servers) and IMF-fixdate. It never panics:
  unparsable, negative, non-finite or out-of-range input returns `None`, so the
  caller falls back to exponential backoff. A past HTTP-date is `Some(ZERO)`
  ("retry now"); a hint beyond the cap is clamped by the policy, not here.
  Signature unchanged; `LlmError` stays `Debug`-only, so nothing new is
  serialized.

### `escape-tools`
- `Tool` trait (async, `name/description/schema/execute`), `ToolContext`,
  `ToolResult`, `ToolError`, `ToolRegistry::with_defaults` + sorted
  `definitions()`. `ToolContext` carries `session_id`, `directory`, `cwd` and
  an optional `cancel: Option<CancellationToken>`; the runtime cancels that
  token when the execution is interrupted, and tools that spawn detached
  helpers (the foreground subagent wait) use it to stop them instead of
  orphaning work when the tool future is dropped. Built-ins: `code_map`, `read`,
  `write`, `edit`, `symbol_edit`, `patch`, `glob`, `grep`, `shell`, `todowrite`,
  `webfetch`, `websearch`; no permission/expectation logic (the runtime adds it).
- Capability parse helpers (P1 shipped, `src/capability*`, re-exported from
  `oc_tools::capability`): `parse_shell_command`/`ParsedShell`/`ShellInvocation`,
  `strip_command_wrappers`, `split_shell_pipeline_segments`, `strip_inert_heredocs`,
  `tokenize_shell`, `nested_shell_commands`, `is_piped_stream_shaper`,
  `git_subcommand_kind`/`GitCommandKind`/`BinKind`/`classify_bin`,
  `patch_target_paths`, `symbol_edit_target_paths`, `normalize_path`/
  `canonical_path`/`path_matches_any`/`path_matches_glob`.

### `escape-lsp`
- `LspSupervisor::diagnostics(&self, file: &Path)` and
  `LspSupervisor::diagnostics_report(&self, file: &Path) -> DiagnosticsReport`
  (`diagnostics`, `server_state`: `"ready"|"not_configured"|"binary_missing"|"backoff"|"disabled"|"error"`,
  `note: Option<String>`), preserving `RpcError::Closed` and gating `deno` on
  explicit root markers plus rapid (< 30 s) post-init crash backoff.

### `escape-mcp`
- `McpConfig::from_value`, `McpClient::{connect, list_tools, call_tool,
  read_resource, get_prompt, ping, shutdown}`, `McpTool` (schema already
  patched with `expectation`, execute strips it), `map_call_result`,
  `sanitize/effective_name` (deterministically hashes `<server>_<tool>` above
  `MAX_EFFECTIVE_NAME_LEN = 64` chars so LLM APIs never reject long MCP names),
  `McpStatus`.
- Transports: stdio + streamable HTTP (+ external `Transport` trait for future
  WS attach). Legacy HTTP+SSE is not implemented. OAuth PKCE helpers exist;
  the host supplies the browser callback and injects credentials.

### `escape-plugin`
- `Plugin` trait, `PluginRegistry` (tiers/order/duplicates/guards/panic
  catch), `Domain`, `Hook` + `HookEvent`/`TransformDoc` JSON envelopes,
  `PluginInfo`, `RpcNamespace`, `plugin_inventory`.
- `Sidecar` speaks newline JSON-RPC over stdio, 8 MiB frames, 5 s request
  timeout, crash detection, `HostServices` callbacks. Shutdown kills only the
  direct child (`kill_on_drop`); grandchildren are not tracked. Fake sidecar
  binary for tests. Unsupported live-object hooks (`aisdk.*`, `experimental.ws.*`)
  are rejected at load.

### `escape-observer`
- `ObserverEngine`, `ObserverModel`, `RepairExecutor`, `ObserverNotifier`,
  `ObserverNotice`, `ObserverRun`, `RepairOutcome`, `SkipReason`,
  `TargetBudget`; `GoalPolicy`/`GoalSnapshot`/`apply_verdict`.
- `ObserverConfig` gains `repair_ack_timeout_ms: i64` (default `5000`; `0` =
  wait forever). It is a **configuration-only** field: `#[serde(default)]` on
  the struct, never wire-serialized by the server, so it is omitted rather
  than sent as `null`.
- `RepairExecutor::apply` signature is unchanged
  (`fn apply<'a>(&'a self, verdict: &'a ObserverVerdict) -> BoxFuture<'a, Result<RepairOutcome, ObserverError>>`)
  but its contract is now normative and documented on the trait: resolve only
  when the outcome is known; `applied = true` means performed; `applied =
  false` plus `detail` is a refusal (unknown model, nothing to cancel,
  unimplemented kind); `Err(Executor)` is failed/unimplemented. The engine
  bounds the wait by `repair_ack_timeout_ms` and treats **no answer as
  failure, never success**. A host that queues and resolves immediately can no
  longer publish a success it cannot back up.
- `ObserverRun` records a refusal as `Rejected` and an unconfirmed repair as
  `Unavailable`. Neither is serialized, and no wire field changed; the effect
  is that repair rows flip from `ok` to `error` for both, which is the intended
  truth. A refusal stays charged to the budget (an impossible repair must
  escalate instead of being re-proposed every tick) but clears the compaction
  cooldown; an unconfirmed one returns its reservation.

### `escape-runtime`
- Primitives: `Expectation::{normalize,derived}`, `inject`, `extract`,
  `InstructionSet`/`render`/`hash_text`, `tokens::*`, compaction template.
- Session engine: `Runtime::{new,new_with_model_client,start,notify,interrupt,
  wait_idle,active,shutdown}`, `RuntimeConfig`, `EventSink`,
  `PermissionHandler`, `PermissionAsk/Decision`, `ModelClient`,
  `LlmClientAdapter`, `prompt::{default_system_prompt,MAX_STEPS_PROMPT}`.
- Observer/scribe/subagent extensions: `ObserverBinding` + `RepairChannel` +
  `StoreGoalStore`, `ScribeModel` (`digest`), `SubagentTools`, `BoxTools`.
- Host tool source: `Runtime::add_tool_provider(Arc<dyn ToolProvider>)`; the
  turn loop calls every provider once per execution and merges the result
  after `RuntimeConfig::tools` and before the runtime's own tool sets, so a
  provider can shadow a built-in by name.
- Runtime-owned tool sets, merged into every execution:
  - `GoalTools::new(runtime).registry()` → `goal_set`, `goal_update`,
    `goal_complete`, `goal_status`; `goal_complete` records evidence and bumps
    rounds, it never sets `done` (the observer owns that).
  - `SkillTools::new(runtime).registry()` → `skill`, `skill_write`,
    `skill_lint`; `skill_write` targets `<scope>/.opencode/skill/<id>/SKILL.md`
    or the global skill dir and marks the file `metadata.opencode/agent: true`.
  - `LaneTools::new(runtime).registry()` → `lane` plus a `shell` replacement
    (`ShellLaneTool`) that classifies cargo/test commands into lanes and
    delegates everything else to `oc_tools::ShellTool`.
  - `BoxTools::new(runtime).registry()` → `box_list`, `box_read`, `box_write`,
    `box_edit`, `box_search`, `box_meta`, `box_delete`, `compact_context`
    (`docs/25-context-boxes.md`).
    `box_read`/`box_list`/`box_search` map to `box:read`,
    `box_write`/`box_edit`/`box_meta`/`box_delete` to `box:write` with the box
    key as the resource; `compact_context` maps to action `compaction`,
    resource `*`. `compact_context(note)` always targets
    the CALLER's own session, never a supplied id. It never compacts inline:
    it commits an inbox row (`kind = "compaction"`, `delivery = Queue`,
    `reason = "manual"`), notifies the actor and returns `scheduled`; the
    compaction runs at the next turn boundary. Agents are expected to compact
    their own session around 60-70% of the model context window. `explore`
    agents do not get the tool (their `deny("*","*")` covers action
    `compaction`).
- `CompactionConfig` (`crate::compaction`) is the runtime view of the merged
  `compaction` document: `{ auto, keep_tokens, buffer, ceiling_tokens }`.
  `auto` defaults to `false`; the threshold path is nevertheless **armed** when
  `auto` is true **or** `ceiling_tokens` is set, so an explicit ceiling is a
  hard guard on its own. `CompactionConfig::from_merged(&Value)` is the only
  constructor; `Runtime::compaction_config()` calls it.
- `tokens::ceiling(context_window, configured) -> u64` computes
  `context_window − max(15%, 16k)`; a configured `compaction.ceiling_tokens`
  may only lower it (`min`). The former hard-coded 150k cap is gone.
- `tokens::effective_buffer(requested, context_window) -> u64` returns
  `requested` when non-zero and `max(8_000, context_window / 10)` otherwise;
  `tokens::trigger(ceiling, context_window, buffer) -> u64` is
  `ceiling − effective_buffer(...)`, saturating at 0. The turn loop compares
  the estimate against `trigger`, never against the ceiling directly.
- `Runtime::context_pressure(session)` (crate-private) returns
  `Result<Option<ContextPressure>, RuntimeError>` with
  `ContextPressure { estimated, ceiling, trigger }` — the same
  anchor-aware estimate and the same `tokens::ceiling`/`tokens::trigger`
  values the turn loop uses, so observers and compaction use the same
  formulas; the loop snapshots its compaction config once at turn start, so
  only a mid-turn config reload can make the two differ.
  `None` for an unknown session, an unresolvable model, or a window of 0.
  `Runtime::advise_context_pressure(&[String])` (crate-private, host-side, in
  `observer/advice.rs`) is the adviser built on it; thresholds and cooldown
  are specified in `docs/08`. It skips entirely when the runtime already
  protects the session (`compaction.auto` on **or** `compaction.ceiling_tokens`
  set) or when no ceiling can be computed.
- `observer.advised` is a durable v1 event
  `{sessionID, estimateTokens, ceilingTokens, triggerTokens}` published by that
  adviser next to its durable `observer` inbox row. Its payload type
  (`ObserverAdvised`) is **runtime-local** (`escape-runtime/src/observer/advice.rs`)
  and is **not** declared in `escape-types`; `escape-types` owns only the inbox kind
  (`InboxKind::Observer`).
- Turn settlement (`turn::settle`, crate-private): the internal
  `ExecutionOutcome` has four variants — `Succeeded`,
  `StepLimited { steps }`, `Failed(StructuredError)` and
  `Interrupted(InterruptReason)`. `StepLimited` is the internal variant
  (`StepLimited { steps }`), stored as `idle_outcome = "step_limit"` plus its
  reason, and mapped to the wire terminal `session.execution.succeeded`; the
  `session.execution.step_limit {sessionID, steps}` event follows it, never as
  a terminal. `SessionOutcome` stays exactly
  `succeeded|failed|interrupted`: `project_session` (list, get, export `info`)
  omits the key for any stored value outside the enum — never `null`, never
  remapped — so the three known literals pass through.
- Consuming an outcome: `succeeded` alone does not mean the turn completed.
  Check for the `session.execution.step_limit` qualifier (or the store-level
  `idle_reason` grammar, `docs/03-storage.md`). A parent subagent envelope
  for a step-limited child keeps `state: "completed"` but adds
  `metadata.stepLimit = true`, `metadata.steps = N` and one trailing line
  `[step budget exhausted after N steps; result may be incomplete]`.
- `InstructionContext.project_boxes: Option<&[Value]>` feeds
  `SourceKind::ProjectBoxes` (`oc/project-boxes`) **only** at initial epoch start
  for root sessions (`depth == 0`), never auto-injected into subagents and never
  emitting per-step `<system-reminder>` tail supplements (`InstructionSet::epoch_supplement`
  covers `oc/boxes` and `oc/goal` only). `InstructionContext.boxes: Option<&[Value]>`
  feeds `SourceKind::Boxes` (`oc/boxes`, `tree` + `session` scopes) before `oc/goal`.
  Mid-turn box/goal mutations, `promote_steers`, and compactions refresh `turn.system`
  and `turn.epoch_supplement` before the next step.
- `Renderers`: `context_box::render_box_index(root_id, rows, limit)` and
  `context_box::render_project_box_index(project_id, rows, limit)` render
  key/kind/scope/size/description only (never content); `BOX_INDEX_MAX = 100`,
  `MAX_BOX_WRITE_CHARS = 60_000`, `BOX_READ_CHUNK = 20_000`.
- `Runtime::with_jobs(Arc<JobService>)` attaches the job conveyor scheduler (`jobs()` returns it; compat `with_lanes` / `lanes()` aliases map to the same service).
- `ProcessJobRunner` implements `JobRunner`: `new(tokens)`, `unbound()` +
  `bind(&service)` + `bind_context(config, store)`, `for_service(&service)`. It
  spawns the platform shell in `job.cwd` (honoring `tools.{sandbox,writable_paths,scrub_secrets}`
  and `session.metadata.environment`), shares one temp file for stdout+stderr under
  `<temp>/opencode-jobs`, and returns `RunnerResult::output_path`.
- Pre-write snapshots: the turn loop calls the crate-private
  `crate::snapshot::capture_before_tool(runtime, session_id, message_id,
  tool_name, tool_call_id, input, directory)` immediately before
  `tool.execute`. It captures only `write`/`edit` (`input.path`) and `patch`
  (`input.patchText` targets), resolves each path against the session directory
  (rejecting lexical and symlink escapes), records missing files with
  `existed=false` (so a revert deletes them), marks unreadable, non-regular or
  over-5-MiB (`CONTENT_CAP`) files as `skipped`, and logs/ignores any store
  failure — a tool call never fails because a snapshot failed. Snapshot ids are
  `snap_…`.
- `escape_runtime::is_orchestration_mcp_tool(&str) -> bool` (re-exported from
  `turn/mod.rs` and `lib.rs`) is the single allowlist for true orchestration MCP
  tools (`subagent`, `subagent_model`, `talk`, `roster`, `session_write`,
  `digest`, `key_health`, `goal_*`, `box_*`, `compact_context`, `skill*`,
  `automation_*`); direct workspace/execution tools (`read`, `glob`, `grep`,
  `code_intel`, `edit`, `patch`, `symbol_edit`, `write`, `shell`, `job`, `lane`)
  are never orchestration-auto-allowed.
- Mission runtime P1 (shipped): `oc_runtime::mission` (`default_capability_profile`,
  `default_budget`, `MissionRepoState`; mission lifecycle/plan/wait/checkpoint/
  mutation APIs), `oc_runtime::capability` (`EffectiveCapabilityProfile`,
  `effective_capability_profile(_for_agent)`, single PDP, computed tools),
  async verification pipeline (`QueuedVerification`, `enqueue_verification_recipe`,
  `auto_enqueue_verification`, `has_pending_verification`, boot reattach),
  recovery/resume (`recover/{mission,verify}.rs`), continuity/retry
  (`session.execution.mission_step_extended`, compaction `missionState`,
  durable `runtime:auto_retry`) — contracts and tests in `## Mission Runtime`
  below.

### `escape-subagents`
- `SessionNode`, `Role`, `NodeState`, `Limits` (defaults depth 3, children 8,
  siblings 20 messages/min, 20 writes/min), `Policy::{spawn,can_message,
  can_write,resolve_model}`, `TreeLookup`/`SessionTree`, `SpawnBudget`,
  `SiblingBudget`, `WriteBudget::try_write(now_ms) -> Result<(), BudgetError>`
  (60 s fixed window per sender, in memory), affine `CostBudget` (non-`Clone`,
  non-`Copy`, micro-cents `1 uc = $0.00001`: `reserve`, `settle`, `split`,
  `reclaim`), typed errors.
  `Limits::unrestricted()` sets every cap to `u32::MAX`; a configured
  `max_writes_per_min: 0` denies every write instead of meaning unlimited.
  The runtime reads `subagents.siblings.max_writes_per_min` (default 20) and
  refuses with `BudgetError: rate limit reached (max {N}/min); retry after
  {ms} ms` before any enqueue or interrupt.
- Coordinator scope = logical parent (`peer_id` or `parent_id`) + siblings +
  their descendants; sibling↔sibling talk is default-denied and requires an
  explicit organizer `allow_peers` grant stored as `subagent.allowPeers` (see
  `## Mission Runtime` harness rules); writes are descendants/self/scope.
  Non-coordinator callers default `Role::Coordinator` spawns to
  `spawn.attach = "peer"` (`parent_id = caller.parent_id`,
  `depth = caller.depth`, `metadata.peerID = caller`), while coordinators default
  worker spawns to `spawn.attach = "parent"` onto that logical parent with
  `metadata.coordinatorID`.

### `escape-jobs` (supersedes `oc-lanes`, see [33](33-jobs.md))
- `classify(command, cwd) -> Option<JobLaneRequest>` for cargo/rustc/node/go/
  pytest/dotnet/gradle/mvn; workspace-aware lane keys.
- `JobService::{enqueue,enqueue_detailed,enqueue_with_metadata,schedule,status,
  job,jobs,cancel,hold,release,merge_jobs,split_job,reorder,wait,watch,
  set_metadata,request_restart,take_restart_wakeups,shutdown}` with priority FIFO
  per lane, semaphores, timers/cron/dependencies, `JobRunner`/`JobEvents`/
  `RestartHook`/`Clock` traits; `tokens()` exposes cancellation tokens.
  `JobService::watch(id) -> Result<JobWatch, JobError>` (`JobWatch::{current,
  snapshot, changed}` follows `Merged { target_id }` chains);
  `set_metadata(id, Value) -> Job` updates persisted `job.metadata` and emits
  `events.changed`; `enqueue_with_metadata(lane, NewJob, Value)` attaches
  metadata atomically at insert.
- `JobKind::{Command, Prompt, Restart}` and `JobState::{Scheduled, WaitingDep, Held,
  Queued, Running, PendingRestart, Succeeded, Failed, Cancelled, Merged}`.
- Coalescing key `(lane, normalized command, cwd, tree_rev)` reuses active command jobs;
  `unsubscribe` cancels only when no owner/subscriber remains.
- Boot semantics (`JobService::restore`): loads from `Store::jobs_all()` + prior `lane_ticket`
  rows; `pending_restart` jobs transition to `Succeeded` and enqueue `RestartWakeup`s
  delivered into `notify_session_id` after `Runtime::start()`; `running` command jobs
  become `Failed { exit: -1 }` with interruption notice; `scheduled`/`held`/`queued`/`waiting_dep`
  jobs resume automatically; next id always exceeds all restored numeric suffixes.

### `escape-antigravity`
- `AntigravityService::{open, in_memory_for_test, start_oauth, poll_oauth,
  cancel_oauth, complete_oauth, list_accounts_status, select_account,
  set_account_enabled, remove_account, remove_by_credential_id,
  select_by_credential_id, usable_account_count, has_usable_accounts,
  overlay_catalog, antigravity_model_infos, refresh_quotas_and_models,
  spawn_background_version_check}`.
- Implements `oc_llm::LlmTransportHook` in `gateway.rs` for `google`
  Antigravity models and active Antigravity-backed OAuth credentials.
- Exposes `GoogleSearchTool` (`google_search`, `oc_tools::Tool`) and V4
  `antigravity-accounts.json` persistence with V1–V3 migration. See
  [doc 26](26-antigravity-auth.md).
- ACP control plane (`acp`, ToS-safe path, see [doc 31](31-antigravity-acp.md)):
  - `RuntimeDiscovery::resolve() -> AntigravityRuntime` (configured path →
    managed runtime → `agy` on PATH, `--version` gate at `MIN_RUNTIME` 1.5.1,
    `RECOMMENDED_RUNTIME` 1.5.22), `managed_child_env` (strips leaked cloud/key
    env vars, resolves Linux `SSL_CERT_FILE`), `client_info`.
  - `RuntimeProcess::{spawn, shutdown, kill}` (process group, EOF → SIGTERM →
    SIGKILL).
  - `AcpClient::{connect, connect_with_options, capabilities, auth_methods,
    subscribe, authenticate, logout, new_session, load_session, resume_session,
    list_sessions, set_mode, prompt, prompt_with_idle_timeout, cancel,
    close_session, set_config_option, shutdown}` returning typed responses
    (`write_text_file: false` default for Antigravity so `agy` preserves diff
    edits; `prompt` sends `session/cancel` + `$/cancel_request` on timeout, and
    `prompt_with_idle_timeout` resets on matching `session/update`/agent
    requests and pauses while interactive prompts await replies;
    `AcpConnection::{request_with_cancel, request_with_idle_timeout}` remove
    dropped requests via `PendingGuard`).
  - `AcpClientHandler` trait with `DenyAllClient` (fail-closed default) and
    `AutoApproveClient`; symlink-aware `confine_path` canonicalizes deepest
    existing ancestor under session roots; 8 MiB regular-file read cap.
  - Profile, auth, installer, quirk normalizer, outcome watcher, quota &
    manager layers: `profile` (isolated `--gemini-dir`/`--app-data-dir`,
    `AGY_ACP_FORCE_FILE_STORAGE=1`, `SSH_CONNECTION` loopback pin, `BROWSER`
    suppression, `~/.gemini` config linking, `GetMcpServerStates` polling,
    `agy acp --login` & OAuth URL validation), `archive` & `install` (explicit
    Google manifest SHA-512 installer with real ACP Registry fallback
    (`ACP_REGISTRY_URL`, agent id `antigravity-acp` + legacy `antigravity`,
    `registry_target()` mapping, mandatory SHA-256/SHA-512 digest), 1,250 MiB
    disk check (Unix `df`, Windows PowerShell `DriveInfo` probe), WinINET+env
    proxy plan, native+webpki TLS roots + `SSL_CERT_FILE`, 3-attempt retries,
    full error chain + Windows hint, `ESCAPE_ANTIGRAVITY_CLI_MANIFEST_BASE` /
    `ESCAPE_ANTIGRAVITY_CLI_STORAGE_BASE` mirror overrides, zip-slip/symlink
    safe extract, Unix-only read-only locking, Windows profile junction/copy
    links), `normalize` &
    `edit_location` (`ReadRepair`, `update_steps` → plan, non-zero `run_command`
    → `failed`, `interaction_*`/`ask_question`, pre-edit hunk placement,
    `strip_inline_data_uris` + `ToolCall.content` media/blob/diff/array bounding,
    `raw_input`/`raw_output` JSON depth/entry caps),
    `outcome` & `usage` (read-only `conversations/<id>.db` error classification,
    `agy usage --json`), and `AntigravityAcpManager` (multi-session reuse,
    persisted `session/load`/`session/resume` continuity with replay suppression,
    `acpPolicySignature` matching, broadcast lag recovery, permission/question
    round-trips with per-session cleanup on timeout/cancel/close, configurable
    `AntigravityAcpConfig.prompt_idle_timeout` defaulting to 600s idle rather
    than wall-clock, stale-running-prompt `-32603` recovery via `session/cancel`
    and `STALE_RUNNING_PROMPT` `Broken` fallback, frame-safe attachment caps
    aligned to `MAX_FRAME_BYTES`, `escape-agent mcp` bridge).
  - Custom agent profile (Wave 2): `acp` re-exports `CUSTOM_AGENT_NAME =
    "escape-agent-harness"` and `CUSTOM_AGENT_MIN_VERSION = 1.2.1`
    (`acp/mod.rs`, `acp/profile/mod.rs`). `AntigravityProfile::prepare()` writes
    `<gemini_home>/config/agents/escape-agent-harness.md` with frontmatter
    `mainAgent: true`, `subagent: false`, `excludeDefaultComponents: true`,
    `inheritMcp: true` and H1-delimited body `# Escape Agent Harness`, plus a
    hash marker under `acp_dir/escape-agent-harness.hash`. `acp_args_for_version`
    adds `--agent escape-agent-harness` only when the detected `agy` version is
    `>= 1.2.1`; older runtimes fall back without `--agent`. `LiveRuntime` tracks
    the custom-agent hash and reuses the child only when the hash and on-disk
    agent file match, otherwise respawning; `prepare_chat_session_with_policy`
    folds `agent=escape-agent-harness:<hash>` into the policy key and resets the
    ACP session when an existing agent hash/file differs.
  - Installer public API additions (Windows compatibility): `InstallerConfig.registry_url`
    (default `ACP_REGISTRY_URL`), re-exported `registry_target`, and exported
    `ANTIGRAVITY_CLI_MANIFEST_BASE_ENV` / `ANTIGRAVITY_CLI_STORAGE_BASE_ENV`
    for mirror overrides; Windows path/process contracts are in
    [35](35-windows-compatibility.md).

### `escape-server` route modules
Every route group is a module under `crates/escape-server/src/data/` exposing

```rust
pub fn routes() -> axum::Router<crate::AppState>;
```

plus its handlers. `lib.rs` builds one protected router and `.merge()`s the
modules (`session_ext`, `shells`, `experimental`, `mcp`, `lsp`, `plugin`,
`lane`, `observer`, `integration`, `antigravity`, `antigravity_acp`, `quotas`, `worktree`), then
applies the auth middleware. Rules:

- a route is registered exactly once; a module never owns a stateful router;
- handlers return `Result<_, ErrorResponse>`/`Json<...>` and use the shared
  helpers (`require_store`, `require_config`, `no_content`, `schema_error`,
  `query_error`, `session_not_found`, `runtime_unavailable`);
- core routes whose handler needs no manager stay in `lib.rs` (sessions,
  messages, config, models, fs, vcs, project, lists);
- anything not implemented answers a truthful `501`/`503` with the documented
  error tag — never an empty success.

Landed groups: project/VCS, session CRUD + prompt/command/synthetic/compact,
messages/inbox/log, permissions (request + saved), forms, fork/revert/context/
diff/view/environment, export/import/stats/instructions/skill activation,
shell manager + session terminals + persistent PTY, fs + experimental
write/watch, MCP (list/resource/connect/disconnect/PUT/DELETE config),
LSP (status/diagnostics/reload), plugin (inventory/check/update/RPC),
experimental boxes/goal/observer/subagent/lane/schedule, credentials +
integrations, worktrees, PTY, WebSocket upgrades. Shipped P1 adds the session
mission routes in `data/session/mission.rs` (`GET /mission`, `POST
/mission/checkpoint`).

`GET /api/fs/list` and `GET /api/fs/find` serve an additive superset of the
authoritative `FileSystem.Entry` (generated `FileSystemEntry`), which is only
`{path, type}`: this server returns `{name, path, absolute, type, size,
modified}`, compatible because JSON clients ignore unknown fields. `path` is
relative to the requested location root, `/`-separated, even when `path=`
targets a nested directory; a picker directory outside the location has no
relative form, so `path` falls back to the absolute text. `absolute` is always
serialized with the resolved path; `modified` is epoch ms. `type` is always
`file` or `directory`: a symlink is normalized from its resolved target, and an
entry whose link target is missing (or is not a file/directory) is skipped.

### `AppState` (server)
- One cloneable struct; every heavy field is `Option<Arc<…>>` and has a
  `with_*` builder plus accessor: `store`, `config`, `catalog`, `runtime`,
  `observer`, `permissions`, `pty`, `mcp`, `lsp`, `plugins`,
  `lanes`, `tickets`, `antigravity` (`with_antigravity`/`antigravity`),
  `antigravity_acp` (`with_antigravity_acp`/`antigravity_acp`), `llm`
  (`with_llm`/`llm`, the shared `SharedLlmClient` whose HTTP pool and captured
  rate-limit headers feed `/api/quotas`). `quota_cache` is not optional: it is
  an always-present `Arc<RwLock<QuotaCache>>` with a crate-private accessor.
- `jobs` is the attached `oc_jobs::JobService`; `/api/job/*` and compat
  `/api/experimental/lane*` routes answer `503 ServiceUnavailableError` when absent.
- `with_lsp` also bridges the supervisor's diagnostics stream onto the SSE bus.
- `bus()` is the `broadcast::Sender<Arc<EventEnvelope>>` (capacity 4096);
  `publish` is the only way routes emit events.

### MCP manager cache
- `data::mcp::McpManager` owns one `McpClient` per configured server and a
  `tool_cache: RwLock<Vec<(Arc<McpClient>, McpTool)>>`.
- `connected_tools()` is synchronous and returns the cached snapshot;
  connect/disconnect and `refresh_tool_cache()` rebuild it after the client
  set changes. `McpToolProvider` (in `data::mcp_tools`) reads that snapshot per
  execution, so connecting a server takes effect on the next turn without a
  restart.

### Observer model resolution (`escape-server`)
- `observer_host::build_for_state` resolves the judge through
  `SharedLlmClient::resolve_model`, so an attached `LlmTransportHook` (for
  example the Antigravity gateway) can own a model the startup catalog
  snapshot does not contain; it does not use `Catalog::resolve` directly.
- First non-empty candidate wins after trimming: `observer.model`,
  `observer.digest_model`, `subagents.digest_model`, the root `model`. No
  candidate, a failed resolution, or an `Unsupported` protocol disables the
  observer and logs one line; credentials are resolved per request, so a
  missing env var alone does not disable it.

### Schedule runner (`escape-cli`)
- `spawn_schedule_runner(AppState, CancellationToken)` starts after the runtime
  owns the store; it returns `None` when either is absent. It ticks every
  second (`SCHEDULE_TICK`), reads `due_schedules(now, 16)`
  (`SCHEDULE_BATCH`), and fires them sequentially.
- A firing computes the next due instant with `ScheduleWhen::next_after`,
  refuses archived/missing sessions, admits the prompt into the inbox as a
  `user` item with the stable id `msg_<scheduleID>_<runCount>` (duplicate ⇒
  conflict, so a crash cannot double-fire), records
  `mark_schedule_fired(outcome, next, run_count)`, publishes ephemeral
  `schedule.fired` `{scheduleID,sessionID,outcome}`, then `runtime.notify`.
- Outcome is `late` when ≥ 60 s behind (`SCHEDULE_LATE_AFTER_MS`), else
  `fired`; failures record `failed` so the same due instant is not retried on
  every tick.

### Provider auth (`escape-cli`)
- `escape-agent auth {login,list,status,quota,use,enable,disable,remove,models}`
  covers Google Antigravity OAuth (loopback or manual code) and plain provider
  API keys; the global flags are `-C/--directory`, `--db` and `--json`
  (structured output). `status`/`models` accept `--refresh`, `quota` accepts
  `--cached`.
- Interactive chat exposes the same pool through `/ag` (alias
  `/antigravity`): `status`, `quota [cached]`, `use|enable|disable <account>`,
  `models [refresh]`.

## Peer messages and deterministic compaction

Additive only: no event type, payload field, route or store method above was
renamed or narrowed. Optional fields are **omitted, never `null`**; timestamps
are epoch ms.

### Event `session.compaction.suggested` (`escape-types`)

```rust
// crates/escape-types/src/payload/compaction.rs
pub struct SessionCompactionSuggested { session_id, trigger: CompactionTrigger,
                                        estimate_tokens: u64, trigger_tokens: u64,
                                        ceiling_tokens: Option<u64> }
impl_event_payload!(SessionCompactionSuggested, "session.compaction.suggested", true, 1);
```

Payload fields: `sessionID`, `trigger` (`observer` today), `estimateTokens`,
`triggerTokens`, `ceilingTokens?`. Durable v1, published when the host-side
compaction adviser recommends a compaction — before its advisory inbox row is
delivered. It is advice, not a command: it reserves no turn and consumes no
tokens, and the UI renders it as one advisory row with a **Compact now**
action. `ceilingTokens` is omitted when no ceiling can be computed.

### New optional fields on the existing compaction events

| Event | Added (all optional, omitted when absent) |
|---|---|
| `session.compaction.started` | `inboxID`, `trigger`, `estimateTokens`, `triggerTokens`, `ceilingTokens` |
| `session.compaction.ended` | `inboxID`, `trigger`, `beforeTokens`, `afterTokens` |
| `session.compaction.failed` | `inboxID`, `trigger` |

- `inboxID` is the **inbox row id** that admitted the compaction, i.e. the
  `session_inbox.id` the client already holds from `session.inbox.enqueued`.
  It is **not** the compaction message id that `inputID` carries. Clients retire
  a queued badge by matching `inboxID`; matching `inputID` against a pending row
  is what produced a permanent "queued + running" row before this change.
- `trigger` is the authoritative cause
  (`guard|overflow|manual|observer|command`, `CompactionTrigger` in
  `escape-types`). `reason` is retained for compatibility and **must not** be used
  to infer the cause: the legacy encoder collapsed every non-manual run into
  `auto`, which is exactly the information loss this field fixes.
  `CompactionTrigger::from_reason` maps a legacy string when available and
  returns `None` for `auto`/unknown, so a caller holding an old value supplies
  the real cause instead of inheriting the collapse.
- `beforeTokens`/`afterTokens` are the runtime's own context estimates around
  the run; `estimateTokens`/`triggerTokens`/`ceilingTokens` are the values that
  crossed the threshold at admission. They are measurements, never budgets.

### `session.inbox.delivered` for a consumed compaction row

`session.inbox.delivered` (`{sessionID, inboxID}`, durable v1) is now also
published when the runtime consumes a queued **`compaction`** inbox row, not
only for `user`/`synthetic` promotion. A client can therefore retire the queued
badge deterministically from the event stream alone, instead of inferring it
from a vanished snapshot entry. `session.inbox.cancelled` remains the
cancellation counter-event, and `session.compaction.started` carrying the same
`inboxID` retires the badge too.

Recovery honours the same contract: `repair_compaction` commits the failed
compaction row and publishes `session.compaction.failed` after that commit, so a
kill -9 during a compaction leaves a terminal event rather than a row that
silently flips to `failed` on the next boot.

Coalescing: admitting a compaction (`POST /compact`, `POST /compress`, the
`compact_context` tool) is idempotent per session. While a pending `compaction`
inbox row exists, the admission returns that same `inboxID` and emits nothing
new.

### Peer tool parity (`escape-runtime`)

- `talk` input adds optional `reply_to` (message id of the peer message being
  answered). It is echoed into the payload metadata as `metadata.replyTo`.
- `session_write` input adds optional `kind` (`note|question|answer`, default
  `note`) and now emits the ephemeral `subagent.peer.message` notification like
  `talk`, so a write is no longer second-class in the drawer.
- Both persist through `Store::enqueue_materialized` at **enqueue** time: one
  `synthetic` transcript row per peer message carrying
  `metadata.source = "peer"`, `metadata.inboxID`, `metadata.delivered`
  (`false` until promotion flips it), `metadata.cancelled` (set instead of
  deleting the row) and `metadata.replyTo` when a reply target exists. A queued
  peer message is therefore visible in history before it is delivered, and a
  cancelled one stays visible as cancelled.

## Model control plane

Additive only: no existing payload, route or type was renamed or narrowed; every
change below is a new name. Wire sources stay authoritative (header of this
file).

### Event `session.model.fallback` (`escape-types`)

```rust
// crates/escape-types/src/payload/meta.rs
pub struct SessionModelFallback { session_id, from: ModelRef, to: ModelRef,
                                 kind: String, attempt: Option<u32> }
impl_event_payload!(SessionModelFallback, "session.model.fallback", true, 1);
```

Payload fields: `sessionID`, `from {providerID,id,variant?}`, `to
{providerID,id,variant?}`, `kind` (`empty_response|transport|rate_limit|quota`),
`attempt?` (1-based hop). `variant` and `attempt` are omitted when absent —
never `null`. `durable = true`, `version = 1`, and
`escape-store/src/event.rs:178` becomes a projection arm writing the durable model
for the event. It mirrors the existing `session.model.selected` payload; the
fallback record is the event log, not a new table.

### `LlmError::Failure` + `FailureKind` (`escape-llm`)

```rust
pub enum FailureKind { EmptyResponse, Transport, RateLimit, Quota, Auth, InvalidRequest, Unknown }
pub enum LlmError { /* existing variants unchanged, */ Failure { kind: FailureKind, message: String } }
```

Additive variant: every existing `LlmError` arm keeps its name and shape, so
matches that were exhaustive before only gain one arm. `is_retryable` truth
table:

| kind | `is_retryable()` |
|---|---|
| `EmptyResponse` | true |
| `Transport` | true |
| `RateLimit` | true |
| `Quota` | true |
| `Auth` | false |
| `InvalidRequest` | false |
| `ModelUnavailable` | false |
| `Unknown` | false |

Retryable = `EmptyResponse` | `Transport` | `RateLimit` | `Quota`; not
retryable = `Auth` | `InvalidRequest` | `ModelUnavailable` | `Unknown`.

Automatic turn model fallback is disabled: `FallbackPolicy::allows` always
returns `false` and turns never switch models mid-step when a provider call
fails after same-model key rotation. `models.fallback.on` and
`models.fallback.max_hops` remain accepted in configuration and wire payloads
for compatibility (`max_hops` defaults to `0`). `Http { status: 429 }` keeps its
transport retry (including `"rate limit exceeded"` responses, while billing/quota
messages remain non-retryable).

`oc_llm::classify_provider_message(&str) -> FailureKind` turns an opaque provider
message into one of these kinds (lowercase substring rules, first group wins:
model unavailable → quota → rate limit → auth → invalid request → `unknown`), and
the runtime raises `LlmError::Failure { kind, message }` instead of
`LlmError::Provider` for a known kind. `oc_llm::ModelHealth` remains shared
with `AppState::model_health()` for explicit control-plane reporting. Additionally,
HTTP `402` (empty balance) maps to `QuotaTerminal` without transport retries or
reset-window rate-limit records (rotating across backup keys only via `KeyPool`),
and `oc_llm::sniff_image_mime` / `is_svg_mime` identify real `png`/`jpeg`/`gif`/`webp`
magic bytes so mismatched extensions or SVG payloads never trigger upstream 400s.

### Event `session.request.envelope` (`escape-types`, `escape-runtime`)

Log-only durable event publishing the exact model request of one step. It
exists because the request was **not** a pure function of the session log:
`crates/escape-runtime/src/runtime/state.rs:209-215` derives base messages from
`session_message` rows, but `crates/escape-runtime/src/turn/run.rs:275-353` then
appends six model-visible splices that were unlogged before this wave (epoch
supplement, output-limit continuation, verify nudge, stall notice,
context-pressure notice, step-budget warning / final call). Each splice now has
a `RequestInjection` kind at the push site, so the uncomputable half of the
request is recorded instead of lost.

```rust
// crates/escape-types/src/payload/request.rs
pub struct SessionRequestEnvelope {
    pub session_id: SessionId,
    pub assistant_message_id: MessageId,
    pub step: u32,
    pub provider: String,
    pub model: String,
    pub tools: Vec<String>,          // exact order sent
    pub system_digest: String,       // digest of joined system text; text not duplicated
    pub base_messages: u32,          // count derived from session_message
    pub base_digest: String,         // digest over base message texts, in order
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub injections: Vec<RequestInjection>,
    pub created: i64,                // epoch ms
}

pub struct RequestInjection {
    pub kind: String,   // epoch-supplement | output-continuation | verify-nudge
                        // | stall-notice | context-pressure | step-budget
                        // | max-steps | final-call
    pub text: String,   // the exact appended text
}
```

Event type `session.request.envelope`, `DURABLE = true`, `VERSION = 1`;
`injections` is omitted when empty, never `null`. It is **log-only**: it writes
no `session_message` row, never enters the transcript, and does not affect
`keepID`, token estimates or `last_user_text`. That is the whole point —
persisting the splices as message rows would (a) inflate
`estimate_turn_tokens` and cause premature compaction, (b) make each splice a
`keepID` candidate so its text is replayed every turn, (c) corrupt
`last_user_text` (`crates/escape-runtime/src/prompt/transcript.rs:256`) and hence
`stats.user_text`, and (d) perturb the length-based gates
`context.len() >= 6` and `last_compacted_len`. Recording the request beside the
transcript instead of in it makes the request reconstructable by replay (the
splices, which are not recomputable) plus recomputation (the base messages,
which are).

**Status:** **landed and verified 2026-11-23.** The payload is
`crates/escape-types/src/payload/request.rs`
(`impl_event_payload!(SessionRequestEnvelope, "session.request.envelope", true, 1)`
at `:169`), re-exported from `payload/mod.rs:104` and `lib.rs:57`. The emitter is
`crates/escape-runtime/src/turn/request_envelope.rs` (the seed and the canonical
renderer) plus `crates/escape-runtime/src/turn/stream.rs:467-490`, which emits the
event after `session.step.started` and before the first byte is requested. Four
tests in `crates/escape-runtime/tests/runtime/request_envelope.rs`:
`request_envelope_is_durable_and_writes_no_message_row` (durable, zero
`session_message` rows), `request_envelope_reconstructs_the_request_from_the_log`
(an *independent* renderer recomputes `baseDigest` from the rows, and
`base + injections` equals the request the provider actually received),
`hook_probe_sees_the_real_request_and_owns_the_credential_pool`, and
`step_streamed_is_published_only_after_the_stamp_is_committed`. The block above
was re-checked against the landed struct: field names, `serde(rename_all =
"camelCase")`, `skip_serializing_if = "Vec::is_empty"` on `injections`,
`DURABLE = true` and `VERSION = 1` all match.

### `resolve_model_with` + `CandidateFilter` (`escape-subagents`)

```rust
pub struct CandidateFilter<'a> { pub chain: &'a [String], pub deny: &'a [String] }
pub fn resolve_model_with(.., filter: Option<&CandidateFilter<'_>>) -> Result<ModelChoice, ModelError>;
```

Signature-compatible: `resolve_model` keeps its arguments and delegates with
`None`. `chain` is a preference order inserted at position 2 (after the call
model, before the agent rows) and `deny` removes models variant-insensitively
(quota is per `provider/id`). Resolution never aborts on a bad candidate:
`ModelChoice { reference, source, skipped }` carries the winner plus every
`ModelSkip { reference, source, reason }` (`reason`:
`malformed | not_available | denied`). An empty list is
`ModelError::NoCandidate { chain }`; a non-empty list with nothing usable is
`ModelError::NoUsableCandidate { chain, skipped }` (replacing
`InvalidReference`/`Unavailable`), whose `Display` names every skip with reason
and source. `ModelSource` values are `Call | Chain | Agent | Default | Parent`
(`as_str()`: `call | chain | agent | default | parent`; `Fallback` was renamed to
`Chain`), so a chain pick is
distinguishable in the tool result (`docs/05`).

### `oc_store::usage::model_usage` (`escape-store`)

```rust
// crates/escape-store/src/usage.rs (new)
pub struct ModelUsageRow { provider_id, model_id, requests,
                           tokens_in, tokens_out, tokens_reasoning, cost: f64 }
pub async fn model_usage(..) -> Result<Vec<ModelUsageRow>, StoreError>;
```

Read-only rollup over `session_message.data` filtered by the `type` column; no
table, no migration, no write path. SQL and index plan are in
[docs/03](03-storage.md).

### Server modules

`GET /api/models/registry` lives in `crates/escape-server/src/data/models_registry.rs`
and `GET /api/experimental/usage/models` in
`crates/escape-server/src/data/usage_models.rs`; both expose `routes()` like every
other group (`docs/17` "escape-server route modules"). `PUT /api/config/models`
stays in `data/config_patch.rs` next to the existing allowlist, and `lib.rs`
route registration is the integration owner's edit only.

Model acquisition is orchestrated in `crates/escape-server/src/data/model/`: that
module owns the catalog swap. `prepare_refreshed_catalog` (module-private)
assembles one generation in the documented order — the `opencode-go`/`nous`
membership feeds, then generic discovery, then the config `providers` overlay,
then the Antigravity overlay — and `finalize_refreshed_catalog` (module-private)
publishes it through `CatalogCell::replace` plus `models-dev.refreshed`.
`POST /api/model/refresh` goes through that pair, so a discovered id stays
additive and a manual `providers.<id>.models` entry still wins.

Discovery is exported from the same module with these signatures:

```rust
pub struct ProviderDiscoveryReport {
    pub provider_id: String,      // catalog provider the poll targeted
    pub added: usize,             // ids the catalog did not serve and now does
    pub skipped_existing: usize,  // ids already served, left untouched
    pub error: Option<String>,    // why the poll produced nothing; catalog unchanged
}
pub async fn discover_provider_models(state: &AppState, catalog: &mut Catalog,
    use_cache_only: bool) -> Vec<ProviderDiscoveryReport>;
pub async fn apply_discovery_targets(catalog: &mut Catalog, credentials: &[Value],
    config: Option<&oc_config::ConfigService>, use_cache_only: bool)
    -> Vec<ProviderDiscoveryReport>;
pub async fn apply_discovery_targets_skipping(catalog: &mut Catalog,
    credentials: &[Value], config: Option<&oc_config::ConfigService>,
    use_cache_only: bool, skip: &BTreeSet<String>)
    -> Vec<ProviderDiscoveryReport>;
```

`discover_provider_models` is the stateful wrapper: it loads the credential rows,
adds `google` to `skip` while an Antigravity service is attached (that account
pool owns the provider), then delegates. `apply_discovery_targets` is the
stateless form the CLI uses; `apply_discovery_targets_skipping` is the shared
body, and `prepare_refreshed_catalog` is its in-server caller. One provider's
failure becomes that provider's `error` report and never
touches the catalog or stops the next target; `use_cache_only` reads the
per-provider cache and never opens a socket. The rules live in module-private
helpers: `discovery_targets`, `discovery_target_for`, `discovery_api`,
`discovery_base_url`, `config_disables_provider`, `discovery_provider_available`
and `apply_cached_discovery`.

`SPECIALIZED_DISCOVERY_PROVIDERS` (private) lists `opencode`, `opencode-go` and
`nous`: their feeds are authoritative for membership and do their own pruning, so
generic discovery never polls them. Two more exceptions: `google-vertex` is
skipped because its base URL carries `${project}`/`${location}` placeholders the
discovery path appends to verbatim, and `google` is skipped whenever an
Antigravity service is attached. A provider is targeted only when a `providers`
entry, a stored credential row or a non-empty environment variable proves it
reachable, and neither the catalog activation nor the config document disables it.
Endpoint shape comes from the provider id and its SDK package, the base URL from
`providers.<id>.settings.baseURL`/`options.baseURL`, then the catalog, then a
small well-known table; a keyless poll is attempted only for a local endpoint or
`openrouter`.

`add_subscription_alias` (private, same module) makes `opencode` and
`opencode-go` availability mirror each other: the auth flow writes
`integrationID = "opencode-go"`, so without the alias `GET /api/model` would drop
every `opencode/*` row and `GET /api/provider/opencode` would answer 404 for a
connected subscription. The alias only adds a provider that exists in the catalog
and is not `Disabled`, so it can neither resurrect a disabled provider nor invent
one; it is not a config key and writes nothing.

Credential material stays in `escape-server`; `escape-llm` only receives `DiscoveryAuth`
whose `Debug` is redacted. The CLI drives the pass twice
(`crates/escape-cli/src/bootstrap/`): cache-only inside `open_services` with an
empty credential slice, so boot never touches the network, and live inside
`refresh_catalog_once`, which `spawn_catalog_refresh_loop` runs 30 s after boot
(`refresh::BOOT_DELAY`) and then every 5 min while the catalog endpoint serves
an `ETag` (`refresh::CONDITIONAL_REFRESH_INTERVAL`), falling back to
`refresh::REFRESH_INTERVAL` (6 h) for full-body polls when it does not; a full
refresh still runs every 6 h regardless so provider-side-only discovery is not
starved; only the live pass loads the credential rows. Re-applying the config
overlay is not a fetch, so a `PUT /api/config/models` never triggers discovery.
A failed fetch, parse, `401` or `429` skips that provider: the previous catalog
keeps being served, no new wire event is defined, and only a successful swap
publishes `models-dev.refreshed`.

`Session.Metadata` is the only open object on the upstream wire
(`types.ts:65`, `openapi.json:22808-22809`; `Session.Info` itself is closed at
`openapi.json:21926-21927`). Locally defined keys live there and are documented
here so no crate invents a competing encoding:

- `subagentMode`, `maxDepth` (`escape-server/src/data/session/prompt.rs:76-77`),
  `environment` (`escape-server/src/data/session_ext/view.rs:37-51`), `lane`
  (spawn hint, `escape-runtime/src/subagent/spawn.rs:203`).
- `group` — an optional **non-empty string** label used to mark sessions that
  belong to the same logical wave across coordinators. Omitted when absent,
  never `null`; `""` is invalid and readers treat it as absent. It is
  descriptive only: no permission, policy, routing or lifecycle effect, not
  globally unique. There is **no** server-side `group` filter (the upstream
  `session.list` parameter list is fixed, `openapi.json:919-1068`;
  `SessionListInput` is `types.ts:3180-3190`), and no new wire field, column or
  table. See `docs/21-grouping.md`.

Because `PATCH /api/session/:sid` replaces the whole metadata object
(`escape-server/src/data/session/crud.rs:176-186`, `escape-store/src/session.rs:547-550`),
callers adding a local key must send the merged object.

## Mission Runtime (P0/P1/P2 shipped)

> **Status: P0 interfaces are shipped in Wave B (commits
> `4501e7b`..`fa9d04a`); P1 interfaces are shipped in Wave C (commits
> `bf21f8a`, `00e41f3`, `423510c`, `0ecaf34`, `f79e716`, `9970e89`, `4821bab`,
> plus harness rules `1a20e88`); P2 interfaces are shipped in Wave D (commits
> `ea74265`, `d81fa37`, `99d5257`, `94a1b95`, `5f7360a`, `2a36eec`).** Names,
> ids, payloads and routes are frozen by [34](34-mission-runtime.md). Existing
> routes, events and fields are preserved; new fields are optional and omitted
> when absent (never `null`), timestamps are epoch ms, ids are prefixed opaque
> strings. The sibling generated wire types/openapi (`../opencode/...`) were
> not modified in Wave D (that tree is absent in this checkout); P2 shapes are
> the root-exported `escape-types` contracts below. Residual follow-ups are noted
> where they exist (for example no UI deploy-phase renderer, no `200` adopted
> deploy-job branch, manifest fail-open for runtime tool auth).

### `escape-types` additions

- **Shipped P0 ids/types:** `MissionId = mis_`, `WaitId = wait_`,
  `CheckpointId = chk_`, `VerificationId = ver_`, `PlanNodeId = pln_` are
  defined in `oc_types::id`; existing prefixes (`evt_`, `ses_`, `msg_`, `per_`,
  `job_`, `snap_`, …) are unchanged. Wire types: `WaitInfo {id, sessionID,
  toolCallID, kind, targetID, canBackground, status, created, detached?,
  settled?, reason?}`, `WaitKind` (`shell|subagent|other`), `WaitStatus`
  (`foreground|detached|completed|failed|cancelled|timeout`, with
  `is_active`/`is_terminal`), `PolicyAlternative {kind, description, tool?,
  agent?}` (helpers `tool`/`delegate`/`permission`/`none`), `PolicyDenial
  {reasonCode, action, resource, tool?, alternative, message, source}`
  (`new`/`with_tool`), `VerifyScope` (`root|subtree|paths`), `VerifyStatus`
  (`queued|running|passed|failed|timeout|cancelled`; P0 emits
  passed/failed/timeout/cancelled, P1 adds queued/running).
- **Shipped P1 types/enums (root-exported):** `CapabilityAction` (dotted wire
  strings `fs.read`, `fs.search`, `fs.write`, `process.exec`, `git.read`,
  `verify`, `delegate`, `deploy`, `network`; `as_str`/`FromStr`),
  `CapabilityGrant {action, paths?, commands?}`, `CapabilityProfile {version:
  1, grants, protectedPaths?}`, `MissionStatus` (`active|paused|blocked|
  completed|failed|cancelled`, `is_terminal`, `can_transition_to`),
  `PlanNodeStatus` (`pending|ready|in_progress|blocked|done|failed|cancelled`),
  `RecipeScope` (`root|subtree|{"paths":[...]}`), `VerificationRecipe {id,
  command, cwd?, scope, timeoutMs?, env?, async (default true, always
  serialized), services?}` with `DEFAULT_RECIPE_TIMEOUT_MS = 1_800_000` and
  `VerificationRecipe::timeout_ms_or_default()`.
- **Shipped P2 types (root-exported):** `DeployPhase` (`oc_types::deploy`;
  `Pending, Staging, Staged, Swapping, Restarting, Verifying, Succeeded, Failed,
  RollingBack, RolledBack, RollbackFailed`; serde snake_case `rolling_back` etc;
  `as_str`, `FromStr`, `is_terminal`, `is_open`, `ALL` (11), `OPEN` (7
  non-terminal)); Session Audit report types (`oc_types::audit`):
  `SessionAuditReport {sessionID, scope, generated, policy, verify, background,
  observer, jobs, usage, resources, warnings}`, `PolicyAudit {denials,
  byReason: BTreeMap<String,u64>, recent}`, `PolicyRecentAudit {reasonCode,
  action, resource, tool?, alternative?, created}`, `VerifyAudit {nudges,
  loops, unverified, recent}`, `VerificationRecentAudit {id?, repoRoot,
  snapshotHash, recipeID?, command, status, exitCode?, durationMs?, created}`,
  `UnverifiedAudit {repoRoot, snapshotHash, files,
  failedVerifications?: Vec<VerificationRecentAudit>}`,
  `BackgroundAudit {requests, noopRequests, detachedWaits, foregroundWaits}`,
  `ObserverAudit {cancellations, repairs, checkpoints}`,
  `ObserverRepairsAudit {notify, steer, requeue, checkpoint, cancelTool,
  restartSubagent, interrupt}`, `JobAudit {queued, running, failed, succeeded,
  lockWaitMs: {total,max,p95}, longestWait? {jobID, lane, waitedMs}}`,
  `UsageAudit {steps: {total, perSession, extensions, limitHits}, tokens:
  {input, output, bySession: {sid: {input, output}}}, context: {compactions,
  peakTokens}}`, `ResourceAudit {diskFreeBytes?, ramAvailableBytes?,
  activeTargetDirs?}` (omitted when empty), `AuditWarning {code, severity:
  "warn"|"critical", message, count?}`, `AuditSeverity {Warn, Critical}`,
  `AuditThresholds {verifyNudgeLoop=3, policyDenialPattern=3,
  jobLockWaitMs=60_000}` (`Default` + `with_*` builders) and consts
  `DEFAULT_AUDIT_VERIFY_NUDGE_LOOP`, `DEFAULT_AUDIT_POLICY_DENIAL_PATTERN`,
  `DEFAULT_AUDIT_JOB_LOCK_WAIT_MS`. All camelCase; optional fields omitted;
  every map is `BTreeMap` for deterministic rendering.
- **Shipped durable v1 payloads** via `impl_event_payload!`:
  `verification.recorded {sessionID, id, repoRoot, snapshotHash, scope, paths?,
  command, recipeID?, jobID?, toolCallID?, source, status, exitCode?,
  durationMs?, failureSignature?}`, `verification.nudge {sessionID, repoRoot,
  snapshotHash, blockerKey, count}`, `verification.queued` and
  `verification.started {sessionID, id, repoRoot, snapshotHash, scope, paths?,
  recipeID?, jobID?}` (P1), `policy.denied {sessionID, assistantMessageID?,
  toolCallID?, tool, action, resource, reasonCode, alternative, message,
  source, missionID?}`, `checkpoint.created {sessionID, checkpointID,
  missionID?, trigger, step?, state}`, `mutation.recorded {sessionID,
  actorSessionID?, toolCallID?, tool, action, repoRoot, snapshotHash, files,
  missionID?}`.
- **Shipped P1 ledger-only payloads (`durable=false` v1, appended directly to
  `mission_event`, never emitted to the session event log):** `payload/mission.rs`
  `mission.created {missionID, rootSessionID, parentMissionID?, status,
  objective, constraints, capabilityProfile, budget}`,
  `mission.status.changed {missionID, from, to, reason?}`,
  `mission.goal.updated {missionID, objective}`,
  `mission.constraints.updated {missionID, constraints}`,
  `mission.capability.updated {missionID, capabilityProfile}`,
  `mission.capability.delegated {missionID, sessionID, sourceSessionID?,
  grants}`, `mission.budget.updated {missionID, budget}`; `payload/plan.rs`
  `plan.node.upserted {missionID, nodeID, title, status, dependsOn,
  ownerSessionID?, parentID?}`, `plan.node.status.changed {missionID, nodeID,
  status}`; `payload/wait.rs` `wait.registered`/`wait.detached`/`wait.settled
  {sessionID, wait}`, `wait.background_requested {sessionID,
  detachedWaitIDs, noop}`.
- **Shipped ephemeral v1:** `session.wait.updated {sessionID, wait}`.
- **Shipped P2 payload:** `payload/deploy.rs` `DeployPhasePayload {jobID,
  serviceID, phase, error?}` with `impl_event_payload!(..., "deploy.phase",
  false, 1)` — `EventPayload::TYPE = "deploy.phase"`, `DURABLE = false`,
  `VERSION = 1`. It is appended to `mission_event` as ledger-only `deploy.phase`
  when a session/active mission resolves; the same payload shape is published as
  the ephemeral SSE event kind `job.deploy.phase` (not persisted to `event`).
- Frozen denial `reasonCode` values: P0 ships `permission_rule_denied`,
  `user_denied`, `shell_search_builtin_deny`, `protected_artifact`,
  `shell_guard_denied`, `external_directory_denied`,
  `complex_side_effect_denied`, `complex_orchestrator_tool_denied`
  (`turn/permissions/denial.rs`, `capability/denial.rs`); P1 broker ships
  `capability_not_in_profile` (`capability/denial.rs`); P1/updated harness ships
  `organizer_nesting_denied`, `organizer_level_required`, `foreman_disabled`,
  `foreman_nesting_denied`, `peer_messaging_denied`, `foreman_direct_denied`,
  `conveyor_topic_required` (`subagent/rules.rs`); P2 ships `live_path_protected` (manifest live/protected
  path or DB sidecar; source `manifest_live_path`; alternative
  `{kind:"tool", tool:"job", description:"Use Safe deploy (job deploy)."}`).

### `escape-store` additions (migrations `0019` + `0020` + `0021` shipped)

Append-only migrations after `0018_goal_wait_until`; prior migrations and
`0001_wire` are untouched; projections update in the same SQLite transaction as
their event and are rebuildable. Current head: `0021_deploy_audit`.

- **`0019_verification_ledger` (P0 — shipped):**
  - `verification_record(id ver_ PK, created, session_id, actor_agent?,
    repo_root, snapshot_hash, scope, paths_json?, command, recipe_id?, job_id?,
    tool_call_id?, source, status, exit_code?, duration_ms?,
    failure_signature?, event_id UNIQUE, mission_id?)`, indexes
    `(repo_root, snapshot_hash, created)`, `(session_id, created)`,
    `(mission_id)`.
  - `verify_nudge(session_id, repo_root, snapshot_hash, blocker_key, count,
    first_at, last_at, PK(session_id, repo_root, snapshot_hash, blocker_key))`.
  - `mission_checkpoint(id chk_ PK, mission_id, session_id, trigger, step?,
    state_json, created)`, index `(mission_id, created)` (P0 stores root/session
    id in `mission_id`; P1 stores resolved `mis_...` id).
  - `mutation_record(event_id evt_ PK, mission_id, session_id, actor_session_id,
    tool_call_id, tool, action, repo_root, snapshot_hash, files_json, created)`,
    indexes `(mission_id, repo_root, created)` and `(repo_root, snapshot_hash)`
    (P0 fallbacks: `mission_id`/`actor_session_id` → session id,
    `tool_call_id` → `""`; P1 resolves mission and real tool call id).
  - `crates/escape-store/src/event/project.rs` dispatches projections (P1 helpers in
    `event/project_mission.rs`) in the event transaction (`INSERT OR REPLACE`/
    upsert; duplicate event conflict, dense seq, ephemeral writes nothing).
  - Shipped rows/queries in `crates/escape-store/src/verification.rs`:
    `VerificationRecordRow`, `MutationRecordRow`, `StoredCheckpoint`;
    `Store::{list_verifications(repo_root?, snapshot_hash?, session_id?, limit),
    nudge_count, bump_nudge, list_mutations(repo_root, limit),
    insert_checkpoint, latest_checkpoint(mission_id),
    checkpoints_for_session(session_id, limit)}`; list caps ≤ 500; duplicate
    checkpoint id → `Conflict`; `bump_nudge` is an absolute upsert preserving
    `first_at`.
- **`0020_mission_ledger` (P1 — shipped, `bf21f8a`, `column_guard: None`):**
  creates `mission` (+ unique partial `mission_root_active(root_session_id)
  WHERE status = 'active'`, `mission_parent`), `mission_event` (dense
  `UNIQUE(mission_id, seq)`, `mission_event_mission_created`,
  `mission_event_kind_created`), `mission_plan_node`
  (`mission_plan_mission_status`), `policy_denied`
  (`policy_denied_session_created`, `policy_denied_mission_reason`),
  `mission_delivery` (`mission_delivery_mission`); reuses the 0019 tables
  `verification_record`, `verify_nudge`, `mission_checkpoint`,
  `mutation_record` as-is. Store modules
  `escape-store/src/mission/{mod,types,repo,events,plan,audit}.rs` export
  `MissionRow`/`NewMission`/`MissionUpdate`, `MissionEventRow`/
  `NewMissionEvent`, `PlanNodeRow`/`NewPlanNode`, `PolicyDeniedRow`,
  `MissionDeliveryRow`; repos `create_mission`, `get_mission`, `active_mission`,
  `latest_mission`, `update_mission`, `append_mission_event` (dense
  `MAX(seq)+1` + kind projections in one tx), `mission_events`,
  `upsert_plan_node` (acyclic DAG validation, forward deps allowed, appends
  `plan.node.upserted`), `set_plan_node_status`, `list_plan_nodes`,
  `insert_policy_denied`, `list_policy_denied(session_id?, mission_id?, limit)`,
  `claim_delivery(idempotency_key, mission_id, direction, session_id?, ref_id,
  created) -> Result<bool, StoreError>` (`INSERT OR IGNORE`; true new / false
  duplicate), `list_deliveries`, `count_delivery_prefix(prefix)` (literal
  `substr` match). Projections in `event/project_mission.rs`: mission resolution
  uses payload `missionID` else active mission for session root; mirrors into
  `mission_event` (same event id/dense seq, duplicate ignored);
  `verification.queued`/`.started` upsert rows (`status` queued/running, source
  `recipe`, existing command preserved); `policy.denied` inserts audit row;
  `verification.recorded`/`.nudge`, `checkpoint.created`, `mutation.recorded`
  update/mirror mission id. Tests: `escape-store/tests/store/mission_*.rs`.
  Derived unverified state is computed in `escape-runtime`
  (`turn/verify/derive.rs::derived_unverified_states`).
- **`0021_deploy_audit` (P2 — shipped, `ea74265`, `column_guard: None`):**
  creates `deploy_run(id TEXT PRIMARY KEY, service_id TEXT NOT NULL, repo_id
  TEXT NOT NULL, artifact_path TEXT NOT NULL, target_path TEXT NOT NULL,
  artifact_digest TEXT NOT NULL, previous_target_path TEXT, rollback_path TEXT,
  phase TEXT NOT NULL, error TEXT, created INTEGER NOT NULL, updated INTEGER
  NOT NULL)` (exact 12 columns; `artifact_digest` empty until `staged`, then
  raw sha256 hex; no `version`/`dry_run` columns — both live in job
  metadata/payload), indexes `deploy_run_service_created(service_id, created)`,
  `deploy_run_phase(phase)`, and the corrected audit support indexes
  `job_audit_lane_queued ON job(lane, queued)` and
  `event_session_kind_created ON event(aggregate_id, type, created)`
  (`job` stores `queued` epoch ms; started time is in `payload_json`
  `startedMs`; `event` stores kind in `type` as `<kind>.<version>`). The
  0020→0021 upgrade preserves earlier checksums/job rows and reopens
  idempotently. Store repo `crates/escape-store/src/deploy.rs` (root-exported
  `DeployRunRow`, `DeployPhaseUpdate`): `save_deploy_run(run)` (validates
  non-empty id/service_id/repo_id/artifact_path/target_path; upsert),
  `get_deploy_run(&id) -> Option<DeployRunRow>`, `update_deploy_phase(id,
  DeployPhaseUpdate) -> Option<DeployRunRow>` (phase/error/updated always
  written; `previous_target_path`/`rollback_path`/`artifact_digest` only
  overwrite when `Some`; `None` when missing), `open_deploy_runs()` (7 open
  phases ordered `created ASC, id ASC`), `list_deploy_runs(service_id?, limit)`
  (newest first, default 50, cap 500). Tests
  `escape-store/tests/store/deploy_run{,_migrations}.rs`.
- **Audit queries (P2 — shipped, `crates/escape-store/src/audit.rs` +
  `src/audit/{verify,jobs,usage}.rs`, root-exported `PolicyAuditData`,
  `PolicyPatternCount`):** `Store::audit_policy(session_ids, since)`,
  `audit_verify(session_ids, since, nudge_threshold)`,
  `audit_background(session_ids, since)`, `audit_observer(session_ids, since)`,
  `audit_jobs(session_ids, since)`, `audit_usage(session_ids)` (bounded queries
  described in docs/34 §6.3; recent ≤ 20, job/observer/mutation/verification
  scans ≤ 500 newest, per-session usage events ≤ 500 newest).

### `escape-config` additions (P0 context + P1 recipe loader + P2 full manifest shipped)

- **Shipped P0 local permission context:** Complex Level ≥ 2 restricts only
  side-effecting mutation tools (`write`, `edit`, `patch`, `symbol_edit`) at the
  primary root with structured `complex_side_effect_denied` (delegate
  `organizer`); `read`, `glob`, `grep`, `code_intel`, `code_map`, `shell`, `job`,
  `lane` and orchestration/plan/verify/coordinate tools remain
  (`turn/session/instructions.rs::is_complex_root_restricted_tool`). Builtin
  shell-search denies stay for `explore` and `heavy` with the documented
  rationale on `push_shell_search_denies` (`crates/escape-config/src/agents/mod.rs`);
  piped stream shapers after an allowed command stay allowed and a session
  override can allow. Tool-list filtering keeps resource-scoped allows visible
  (e.g. `organizer` `job`/`lane`).
- **Shipped P1 harness flags:** `ORGANIZER_MIN_COMPLEX_LEVEL = 4` and
  `ComplexFlag::allows_organizer()` (`crates/escape-config/src/flags.rs`); organizer
  spawn/continue/partition requires `flags.complex.enabled && level >= 4`.
- **Shipped P1 recipe loader:** `load_workspace_recipes(start) ->
  Result<WorkspaceRecipes, WorkspaceError>` (`crates/escape-config/src/workspace.rs`,
  exported from `escape-config`): `.escape-agent/workspace.json` JSONC at start or
  nearest ancestor, absent → empty default; `WorkspaceRecipes {manifest_path,
  root, repos, verification}`, `WorkspaceRepoRecipes {id, root, verification}`;
  top-level `verification` and `repos[].verification` parse into
  `oc_types::VerificationRecipe`; `WorkspaceError::Validation` for malformed
  JSONC/schema, duplicate repo/recipe ids, empty id/command, `version != 1`;
  repo roots resolve relative to manifest root (default `"."`);
  `recipes_for_repo_root` (repo entry with non-empty recipes else top-level
  fallback), `recipes_for_repo_id`, `is_empty`. Tests
  `escape-config/tests/workspace_recipes.rs`.
- **P2 full manifest (shipped, `ea74265`, strict loader in
  `crates/escape-config/src/workspace_manifest.rs` + `workspace.rs`):** root-exported
  `WorkspaceManifest`, `WorkspaceRepo`, `WorkspaceService`, `ServiceHealth`,
  `ServiceHooks`, `WorkspaceBudgets`, consts `DEFAULT_HEALTH_TIMEOUT_MS = 5000`,
  `DEFAULT_HEALTH_RETRIES = 5`, `load_workspace_manifest(start) ->
  Result<WorkspaceManifest, WorkspaceError>`, `WorkspaceError::{Io,Validation}`.
  JSONC `.escape-agent/workspace.json` discovered at start/nearest ancestor:
  `version?` (absent=1, present must be 1), `repos[]` (`id`, `root`, `languages?`,
  `verification`, `protectedPaths?`, `services?`), top-level `verification?`,
  `protectedPaths`, `livePaths`, `services[]` (`id`, `repoID`, `livePath`,
  `artifactPath?`, `health? {command?, url?, timeoutMs?, retries?}`,
  `restart? {stop?, start?}`, `stop?`, `start?`; `restart.*` wins per field over
  flat aliases via `effective_hooks()`), `budgets {diskMinFreeGb?,
  ramMinFreeMb?, maxParallelHeavyJobs?, maxParallelCargoTargets?, targetDir?}`.
  Strict validation: version, unique non-empty repo/service ids and per-array
  recipe ids, `repo.services`/`service.repoID`/`recipes[].services` references,
  repo roots/service livePath/artifactPath/budgets.targetDir containment inside
  workspace root (lexical + canonical symlink), globs non-empty/no NUL/no `..`
  segment/balanced brackets, health requires non-empty command or url, hooks
  non-empty. Unknown fields ignored; no `depends_on` field/cycle validation
  exists. `load_workspace_recipes` remains the lenient P1 view. `Serialized`
  `WorkspaceManifest` is the `GET /api/workspace` summary envelope
  (`present, manifestPath?, root, version:1, repos, verification?,
  protectedPaths, livePaths, services, budgets`; absent -> `present:false` with
  empty arrays/object). Helpers: `present`, `manifest_root`,
  `resolve_workspace_path`, `repo`, `service`, `resolve_repo_root`,
  `repo_for_path` (longest prefix), `effective_service_hooks`,
  `effective_recipes_for_repo`, `resolve_service_live_path`. Tests
  `escape-config/tests/workspace_manifest{,_hooks,_paths,_validation}.rs`.

### `escape-runtime` additions (P0 + P1 shipped)

- **WaitManager** (P0 — shipped, `crates/escape-runtime/src/runtime/waits.rs`):
  per-session in-memory `WaitManager` (`WaitHandle`, per-wait
  `tokio::sync::watch` detach channel, drop guard) with atomic first-wins
  transitions (`foreground -> detached|completed|failed|cancelled|timeout`,
  `detached -> completed|failed|cancelled`), terminal removal and
  `Runtime::waits_snapshot(session_id) -> Vec<WaitInfo>` (active waits in
  creation order). `Runtime::request_background(session_id) ->
  Result<bool, RuntimeError>` shim (`runtime/lifecycle.rs`) detaches all
  backgroundable foreground waits idempotently and returns `true` iff at least
  one detached. `ActorHandle.background` and its helpers are removed.
  Register/detach/settle publish ephemeral `session.wait.updated` v1 via
  `Runtime::publish_ephemeral`. Foreground shell detach returns content
  `{job, ticket, lane, status:"running", background:true, notify:true, waitID}`
  and metadata `{waitID, job, ticket, lane, status:"running", background:true,
  notify:true, subscribed:true}`; foreground subagent detach keeps watcher
  handoff metadata `{waitID, sessionID, status:"running", background:true}`.
  Explicit background waits register `detached` with `canBackground:false`.
  Shipped P1 mirrors `wait.registered`/`wait.detached`/`wait.settled` and
  `wait.background_requested {sessionID, detachedWaitIDs, noop}` into
  `mission_event` (`mission/waits.rs`) and checkpoints include `activeWaits`.
- **Verification** (P0 — shipped, `crates/escape-runtime/src/turn/verify/`):
  `shell_parse` wrappers (`flock`, `timeout`, `env`, `nice`, `bash|sh|zsh|dash
  -c` clusters, `xargs`), scripts/pipelines/cargo variants in `shell_verify` +
  `shell_scripts`; `verification_override` and
  `verify::command_is_verification` honor metadata `{verification:true|object,
  repoRoot?, snapshotHash?, scope?, paths?, recipeID?}`; `repo::resolve_repo_root`
  never falls back to bare `/root` and `snapshot_hash` is SHA-256 over sorted
  `(repo-relative path, content digest)`; `derive` emits durable
  `mutation.recorded`, `verification.recorded`, `verification.nudge`, computes
  derived unverified state per `(root, repo_root)` across tree sessions, and
  caps nudges at 2 per `(session, repo_root, snapshot_hash, blocker_key)`.
  Wiring: `turn/tools/run/post_edit.rs`, `turn/tools/run/verification.rs`,
  `turn/run/after.rs`; radar scope in `escape-tools/src/code_map/radar/mod.rs`;
  `turn/stats.rs` keeps only `tool_calls`/`tool_text`.
- **Async verification pipeline** (P1 — shipped `f79e716`,
  `crates/escape-runtime/src/turn/verify/{async_pipeline,watcher,recipe,reattach}.rs`,
  re-export `oc_runtime::QueuedVerification`): `Runtime::verification_snapshot_hash(&Path)`,
  `has_pending_verification(repo_root, snapshot_hash)`,
  `enqueue_verification_recipe(session, repo_root, &VerificationRecipe,
  snapshot_hash) -> Result<Option<QueuedVerification>, RuntimeError>` (claims
  `mission_delivery` key `verify:{missionID}:{repoRoot}:{snapshotHash}:{recipeID}`,
  duplicate → `Ok(None)`, enqueues/coalesces `JobKind::Command` label
  `verify:<recipe>` with metadata `{"verification":{repoRoot,snapshotHash,
  scope,paths?,recipeID,id,timeoutMs,command,managed:true}}`, `tree_rev:
  Some(snapshotHash)`, `notify_on_finish: false`, emits durable
  `verification.queued`, spawns watcher from current registry), and
  `auto_enqueue_verification(session, repo_root, snapshot_hash) ->
  Result<Vec<QueuedVerification>, RuntimeError>` (configured `async:true`
  recipes). Watcher emits `verification.started` once and terminal
  `verification.recorded` with same `ver_` id; mapping `succeeded→passed`,
  `failed→failed` (timeout message → `timeout`, restart message →
  `cancelled` signature `restart:verification_interrupted`),
  `cancelled|merged→cancelled`, watcher-enforced `timeoutMs` cancels the job and
  records `timeout`; records `exitCode`/`durationMs`/`failureSignature`
  `{status}:exit={exit|none}:cmd={short command}`/`source: "recipe"`/captured
  repo+snapshot+scope+paths+recipeID+jobID+original recipe command. Stale
  snapshot evidence never clears newer edits. `verify_on_stop` suppresses nudge
  when pending or newly auto-enqueued; sync recipes (`async:false`) keep
  nudge-cap path; `managed:true` skips foreground double-record. Boot
  `reattach_verification_watchers` (`recover/boot.rs`) reattaches queued/running
  rows to restored/live jobs (spec rebuilt from row + job metadata; skips
  missing/terminal jobs; `started_emitted = row.status == "running"`; registry
  dedupe). Residual: failed enqueue after claim leaves the claim consumed.
- **Capability/PDP** (P0 shipped structured denials; P1 broker shipped
  `0ecaf34`): P0 `turn/permissions/denial.rs` builds structured `PolicyDenial`
  for the seven P0 codes; failed tool parts carry `metadata.policy` and the
  message gets `[reason_code=<code>; <alternative.description>]`; durable
  `policy.denied` is emitted once per denied call. P1 modules
  `crates/escape-runtime/src/capability/{types,profile,pdp,rules,plan,target,denial,parse,delegation,acp,tools}.rs`
  + `escape-tools/src/capability*`: `Runtime::effective_capability_profile(session)
  -> Result<EffectiveCapabilityProfile>` and
  `effective_capability_profile_for_agent(session, Option<agent>)`;
  `EffectiveCapabilityProfile {session_id, root_session_id, mission_id?, base,
  layers: Vec<CapabilityDelegationLayer>, grants, protected_paths, has_mission,
  is_primary}`. Base = active mission `capability_profile_json` (malformed →
  default full); ancestor chain root→session; latest `mission.capability.delegated`
  per ancestor is a strict-intersection layer (action + paths/commands); primary
  core actions `fs.read`/`fs.search`/`git.read`/`verify`/`delegate` are exempt
  (`check_intent`) when `is_primary`; non-primary children are constrained.
  P2 manifest policy (`capability/manifest.rs` `WorkspaceManifestPolicy`, added
  to `EffectiveCapabilityProfile.workspace` and loaded from the session
  directory; invalid manifest warns and uses an empty policy — fail-open for
  tool auth): manifest `livePaths` + service `livePath`/`livePath/**` +
  top-level/repo `protectedPaths` + default `*.db`/`*.db-wal`/`*.db-shm` deny
  side-effect intents with `live_path_protected` (source `manifest_live_path`,
  action/resource/tool, alternative job deploy, `metadata.policy`, durable
  `policy.denied` + `policy_denied` row); read-only core stays allowed. Deploy
  (`CapabilityAction::Deploy`, job action `deploy`) passes iff profile grants
  `deploy` AND manifest configures ≥1 service, else `capability_not_in_profile`
  (source `capability_profile`, delegate organizer; message names configured
  workspace manifest service). Network is profile-gated + permission rules;
  mission-profile `protectedPaths` keep `capability_not_in_profile`
  (`source: capability_profile`). Single PDP
  `PolicyContext`/`PdpDecision {Allow|Ask{external,checks}|Deny(PolicyDenial)}`/
  `evaluate_pdp` with precedence sandbox protected → profile non-core →
  agent/builtin/session rule (last-match-wins) → Complex → shell guard/Ask;
  `authorize_tool_call` wires execution + MCP bridge and maps error kind
  (`complex→ComplexModePolicyError`, protected/shell_guard→`PolicyGuardError`,
  else `PermissionDeniedError`). Parsing covers shell segments/pipelines/
  heredoc strip + `cat > file`→`tee`, wrappers `env`/`timeout`/`nice`/`nohup`/
  `command`/`flock`/`bash|sh -c`/`eval`/`xargs`, command substitutions, path
  operands/redirection, git read vs write/network, verification classification,
  file/network bins, patch/`symbol_edit` targets, network URLs, job commands/
  deploy, unknown→`process.exec`, `~`/`$HOME`/symlink/`**` matching. Denial
  shape `capability_not_in_profile`/`capability_profile`/dotted action/delegate
  organizer; one durable `policy.denied` + `metadata.policy` + `policy_denied`
  audit row. `subagent` input `capabilities` (dotted actions or
  `{action, paths?, commands?}`; empty = no delegation; partitions inherit)
  records `mission.capability.delegated` before child prompt and can update on
  continue; invalid → `InvalidToolInput`; escalation denied structured. Computed
  tool lists `build_session_tools_with_profile`/`render_session_tools` +
  `tool_visible_with_profile` wired refresh/compaction inbox/pressure/MCP
  bridge. ACP turn hook (`data/antigravity_acp/turn_hook/permissions.rs`)
  evaluates profile before Complex with tracing reject (native hook has no
  runtime handle: no durable `policy.denied` — residual); MCP bridge emits
  durable `policy.denied` once.
- **Mission ledger & coordinator** (P1 — shipped `bf21f8a`/`00e41f3`/`423510c`):
  `oc_runtime::mission::{default_capability_profile, default_budget,
  MissionRepoState}`; `Runtime` methods `active_mission`,
  `mission_for_session`, `ensure_active_mission`, `set_mission_status`,
  `sync_mission_from_goal`, `mission_checkpoint`, `append_mission_event`,
  `mission_events`, `update_mission_{goal,constraints,capability,budget,
  watermarks}`, `delegate_capabilities`, `upsert_plan_node`,
  `set_plan_node_status`, `list_plan_nodes`, `mission_unverified_states`. Root
  turns/tool paths auto-create or reuse the active mission (objective from
  prompt max 400 chars + `…`, else root title, else `"Untitled mission"`);
  paused latest resumes; terminal/blocked latest opens a new epoch with
  `parent_mission_id`; transitions enforce §9.2 (`can_transition_to`; same
  status no-op, invalid `StoreError::Invalid`); mutation capture wired in
  `turn/tools/run/{post_edit,execution}.rs` with real tool call id; wait
  transitions and `wait.background_requested` mirror into `mission_event`.
  Checkpoints (`mission/checkpoint_state.rs`, `runtime/checkpoint.rs`) include
  `schemaVersion`, `trigger`, optional `step`/`lastCommittedStep`/`goal`/
  `activeChildren`/`openJobs`/`inboxWatermark`/`outboxWatermark`, plus
  `constraints`, `plan {nodes, currentNodeID?}`, `capabilityProfile`, `budget
  {stepsUsed, stepCap, extensionsRemaining}`, `repos`, `activeWaits`; triggers
  `turn.settle`, `step_limit`, `observer.repair`, `compaction`, `recovery`,
  `status`, `manual` (deploy persists `deploy_run` phases/`deploy.phase`
  ledger events, not mission checkpoints); `missionID` is resolved `mis_...` or `None`
  with P0 session-id fallback. `write_checkpoint` awaits commit and returns
  `CheckpointInfo {id, created}`. Recovery: `Runtime::recover()` returns
  `RecoveryOutcome {interrupted, missions, inbox_woken}`; `recover/verify.rs`
  terminalizes interrupted `running` verification rows with the same `ver_` id
  (`cancelled`/`failed` signature `restart:verification_interrupted`, `passed`
  for succeeded); `recover/mission.rs` rehydrates active missions (root session
  + plan nodes + latest non-`recovery` checkpoint across tree), gates on
  interrupted/active/not-archived/not-user-stopped/`inbox_woken`/no live wakeup
  (`runtime:recovery_resume`/`runtime:auto_retry`/same-mission
  `runtime:mission_resume`)/actor not running/no deliverable inbox row (skipped
  paths consume no key), caps at 3 via
  `count_delivery_prefix("resume:{mission_id}:")` (blocks with
  `set_mission_status(Blocked, "boot recovery crash loop cap reached")`), claims
  `resume:{mission_id}:{anchor}` before enqueuing `JobKind::Prompt` label
  `runtime:mission_resume`, reason `Mission recovery resume ({key})`, priority
  100, delay 1500 ms, owner/notify root, then writes checkpoint trigger
  `recovery` at the anchor step (excluded from anchor selection). Production
  detached-shell `<job-completed>` host bridge race fixed in
  `oc-cli/src/job/delivery.rs` (tested e2e in
  `oc-cli/tests/detached_shell_notification.rs`).
- **Liveness/repair** (P0 — shipped): `Runtime::note_progress(session_id,
  call_id)` (`runtime/liveness.rs`, throttled ≤ 1/s, no DB writes) feeds
  `ObserverEngine::note_progress`; `FlightStrip.last_progress_ms` (default
  `None`) makes `is_overdue`/deadlines progress-aware; `ObserverConfig` adds
  `hard_no_progress_s` and `hard_deadline_s`; repair ladder
  `RepairKind::{Notify,Steer,Requeue,Checkpoint}` then destructive
  `CancelTool`/`RestartSubagent`/`CompactContext` (runtime `RepairCommand`
  adds `Notify`, `Steer`, `Requeue`, `Checkpoint`; legacy `RetryTool` maps to
  requeue). Runtime `destructive_guard` rejects duplicates and active-descendant
  parent cancels/interrupts, requires a prior non-destructive attempt, and
  commits `Runtime::write_checkpoint` (`runtime/checkpoint.rs`,
  `CheckpointInfo {id, created}` exported at the crate root, trigger
  `observer.repair`) before acting; checkpoint failure (`inject_checkpoint_failure`
  test seam) aborts and falls back to durable `Notify`.
- **Continuity** (P1 — shipped `9970e89`/`4821bab`): mission-aware step budget
  emits runtime-local durable `session.execution.mission_step_extended
  {sessionID, missionID, steps, totalSteps, grantIndex, reason}` when base
  policy denies, cap ≥ `min_cap` and an active mission has an open plan node;
  `budget::evaluate_mission_extension` enforces `maxAutoExtensions`
  (default/fallback 2, 0 disables), optional `maxSteps`, no thrash/recent
  success; replay `turn/step_grants.rs` accepts only active mission grants up to
  caps fail-closed. Hard cap (`turn/settle.rs`) writes checkpoint trigger
  `step_limit` step=cap, skips `turn.settle` checkpoint, claims
  `continue:{mission_id}:{checkpoint_id}` (capped `MAX_MISSION_STEP_LIMIT_CONTINUES
  = 3`) and enqueues Prompt label `runtime:mission_resume` reason `Mission
  step-limit continuation ({key})` delay 1500 ms (or yields visibly). Compaction
  `turn/compaction/mission_state.rs` builds bounded `missionState`; pre/post
  checkpoints trigger `compaction`; `<mission-state>` block via
  `compaction_summary_instruction_with_mission_state`; one
  `started→ended|failed` pair with authoritative trigger; completed-row
  instructions invalidated and `refresh_turn_instructions` rehydrates
  profile/tools/system from ledger. Provider 429/503 keeps no model fallback;
  `MAX_TURN_AUTO_RETRIES = 4`, backoff `[10s,25s,60s,120s]`; `runtime:auto_retry`
  Prompt job via `enqueue_with_metadata` metadata `{"retry":{attempt,maxAttempts,
  scheduledAt,atMs,delayMs,sessionID,assistantMessageID,message,error,
  idempotencyKey,model?,missionID?}}`, delivery key
  `retry:{session_id}:{attempt}:{assistant_message_id}`, explicit Retry-After
  preserved (clamp 2s..180s, `restore_retry_after_hint`), runtime
  sync-persists Scheduled/Cancelled snapshot (`Store::save_job`), boot
  `restore_pending_retries` rehydrates/cleans consumed/duplicate jobs; residual
  tiny at-least-once prompt wakeup window (deterministic `msg_{job}_{run}`).

- **Safe deploy executor (P2 — shipped `94a1b95`,
  `crates/escape-runtime/src/job/deploy/**`):** root-exported `DeployRequest`
  (camelCase `serviceID`, `repoID?`, `recipeID?`, `artifactPath?`, `targetPath?`,
  `version?`, `dryRun?`, `sessionID?`), `DeployPlan`, `DeployPlanError
  {ServiceNotFound(String), RepoNotFound(String), Invalid(String)}`,
  `DeployExecutor {new(store, sink), without_sink(store),
  with_resource_probe(Arc<dyn ResourceProbe>), with_rollback_failure(bool)}`,
  `ensure_deploy_executor(&Arc<JobService>, Arc<Store>, Arc<dyn EventSink>)`,
  `recover_deploy_runs(store, Option<&dyn EventSink>, Option<&JobService>)`,
  `mark_deploy_run`, `validate_version(&str)` (1–128 chars `[A-Za-z0-9._+-]`),
  `request_from_job`, `session_for_job`, `is_database_path`, re-export
  `DeployPhase`. `resolve_deploy_plan(&WorkspaceManifest, &DeployRequest)`
  validates manifest presence, service/repo match, livePath/livePaths
  containment, DB suffix rejection (`.db/.db-wal/.db-shm/.sqlite/.sqlite-wal/
  .sqlite-shm`), artifact containment, recipe lookup, version and effective
  hooks/health. Executor phases `pending -> staging -> staged -> swapping ->
  restarting? -> verifying -> succeeded` (`dryRun`: `pending -> staging ->
  staged -> verifying -> succeeded`; `failed` pre-swap; `rolling_back ->
  rolled_back|rollback_failed` post-swap). Each transition persists
  `Store::update_deploy_phase`, then appends ledger-only `mission_event`
  `deploy.phase` (`DeployPhasePayload`, `durable=false`, when session/active
  mission resolves) and publishes ephemeral SSE `job.deploy.phase`. Staging
  root `<workspace>/.escape-agent/deploy-staging/<job_id>`; backup sibling
  `.<name>.deploy-rollback-<job_id>`; raw sha256 hex digest (64 chars); hooks
  60 s via `sh -c`; health command/URL with timeout default 5000 ms / retries
  default 5 / bounded backoff; post-deploy recipes exclude the staging recipe;
  backup retained on success; DB/WAL/SHM excluded/rejected everywhere. Boot
  recovery (`recover/boot.rs` after verification/retry steps, before mission
  rehydration; `recover.rs`) turns `pending/staging/staged` into `failed`
  (staging cleaned; live untouched) and `swapping/restarting/verifying/
  rolling_back` into `rolling_back -> rolled_back|rollback_failed` restoring
  backup (or removing newly swapped target without prior target), idempotent
  on terminal rows and syncing job message via `JobService::fail_job`. `job`
  tool action `deploy` (`job/tool/deploy.rs`, schema accepts camelCase +
  snake_case aliases, requires `serviceID`, session-tree check, held enqueue +
  synchronous `deploy_run` pending + release, auto-registers executor, returns
  `{job, subscribed:true}`). Tests `escape-runtime/tests/runtime/deploy{,_faults,
  _crash,_tool}.rs`.
- **Session Audit (P2 — shipped `5f7360a`, `crates/escape-runtime/src/audit/**`):**
  root/`oc_runtime::audit` `AuditScope {Tree, Session}` (default Tree),
  `SessionAuditOptions {scope, since: Option<i64>, thresholds: AuditThresholds,
  generated: Option<i64>}` (Default = production), `AUDIT_TREE_SESSION_LIMIT =
  200`, re-export `ResourceProbe`/`ResourceAvailability`;
  `Runtime::session_audit_report(session_id, scope, since) ->
  Result<SessionAuditReport, RuntimeError>` and
  `session_audit_report_with(session_id, &SessionAuditOptions, &dyn
  ResourceProbe)`, plus `build_session_audit_report(store, directory,
  session_id, &options, probe)`. Tree scope resolves
  `session_node(session_id).root_id` then `session_tree(root, 200)`; session
  scope is `[sid]`. Builds sections from `Store::audit_*`, loads manifest from
  session directory (invalid manifest logs warn and uses default budgets),
  samples disk/RAM via probe at resolved `targetDir` when existing else manifest
  root/session dir, reports `activeTargetDirs` (raw manifest `targetDir` +
  `CARGO_TARGET_DIR`), and derives warnings in deterministic order
  `verify_nudge_loop`, `background_noop`, `observer_cancellations`,
  `policy_denial_pattern` (one per `(reasonCode, tool)` >= threshold),
  `job_lock_wait`, `resources_low` (critical, one per breached disk/ram),
  `unverified_changes`, `step_limit_hits`. Thresholds default 3/3/60000 ms;
  runtime options/builder allow overrides; server always uses defaults +
  `SystemResourceProbe`. Tests `tests/runtime/audit_warnings.rs`.

### `escape-server` / `escape-jobs` additions (P0 + P1 + P2 shipped)

| Route / event | Phase | Contract |
|---|---|---|
| `GET /api/session/{sid}/waits` | P0 (shipped; `data/session/waits.rs`) | `200 {"waits":[WaitInfo...]}` active waits in creation order; `404`, `503` |
| `POST /api/session/{sid}/background` | P0 (preserved) | `204` empty success/no-op, `404`, `503`; idempotent; detaches every backgroundable foreground wait and returns only after those foreground tool parts have left `running` |
| `session.wait.updated` (SSE, ephemeral v1) | P0 (shipped) | `{sessionID, wait: WaitInfo}` on register/detach/settle |
| `policy.denied` (durable v1) | P0 (shipped) | `{sessionID, assistantMessageID?, toolCallID?, tool, action, resource, reasonCode, alternative, message, source, missionID?}` |
| `verification.recorded` / `verification.nudge` (durable v1) | P0 (shipped) | payloads in `docs/34` §4.3 |
| `verification.queued` / `verification.started` (durable v1) | P1 (shipped) | `{sessionID, id, repoRoot, snapshotHash, scope, paths?, recipeID?, jobID?}` |
| `checkpoint.created` (durable v1) | P0 (shipped) | `{sessionID, checkpointID, missionID?, trigger, step?, state}` |
| `mutation.recorded` (durable v1) | P0 (shipped) | `{sessionID, actorSessionID?, toolCallID?, tool, action, repoRoot, snapshotHash, files, missionID?}` |
| `GET /api/session/{sid}/mission` | P1 (shipped; `data/session/mission.rs`) | `{mission, plan:{nodes}, unverified:[...], checkpoint?}`; child session resolves root mission; `404 SessionNotFoundError` / `404 MissionNotFoundError` (with `sessionID`), `503 ServiceUnavailableError` |
| `POST /api/session/{sid}/mission/checkpoint` | P1 (shipped; `data/session/mission.rs`) | no body → `200 {"id":"chk_...","trigger":"manual","created":...}`; same `404`/`503` |
| `GET /api/workspace` | P2 (shipped; `data/workspace.rs`) | `200` `WorkspaceManifest` summary envelope (`present`, optional `manifestPath`/`verification`, `root`, `version:1`, `repos`, `protectedPaths`, `livePaths`, `services`, `budgets`; absent -> `present:false` empty default); `500 WorkspaceManifestError` invalid manifest, `401` auth |
| `POST /api/job/deploy` | P2 (shipped; `data/job_deploy.rs`) | body `{serviceID, repoID?, recipeID?, artifactPath?, targetPath?, version?, dryRun?, sessionID?}` plus optional `?sessionID=` query → `201 {job, subscribed:true}` (no `200` adopted-job branch); `400 SchemaError`, `404 ServiceNotFoundError`/`RepoNotFoundError`/`SessionNotFoundError`, `409 ConflictError` (invalid/unconfigured/DB/version/recipe/target/budget extras `resource`/`required`/`available`), `500 WorkspaceManifestError`, `503 ServiceUnavailableError`, `401` auth |
| `GET /api/job/deploy` | v0.15.0 (shipped; `data/job_deploy.rs`) | optional `?serviceID=`, `?phase=` (`DeployPhase` snake_case; invalid → `400 SchemaError`), `?limit=` (default `20`, clamped `1..=100`; non-int → `400 SchemaError`) → `200 {"runs": [DeployRunView, ...]}` newest first (`jobID`, `serviceID`, `repoID`, `artifactPath`, `targetPath`, optional `artifactDigest`/`previousTargetPath`/`rollbackPath`/`error`, `phase`, `created`, `updated`; optionals omitted, never `null`); `503 ServiceUnavailableError` without store, `401` auth |
| `GET /api/job/deploy/{id}` | v0.15.0 (shipped; `data/job_deploy.rs`) | `200 {"run": DeployRunView}`; `404 DeployRunNotFoundError` (`{"jobID": id}`), `503 ServiceUnavailableError` without store, `401` auth |
| `deploy.phase` (ledger-only `durable=false` v1) | P2 (shipped) | `{jobID, serviceID, phase, error?}` appended to `mission_event` when session/active mission resolves (skipped otherwise); not in session event log |
| `job.deploy.phase` (SSE, ephemeral v1) | P2 (shipped) | `{jobID, serviceID, phase, error?}` published after each persisted `deploy_run` transition (no nulls) |
| `GET /api/session/{sid}/audit?scope=tree\|session&since=<epoch_ms>` | P2 (shipped; `data/session/audit.rs`) | `200` bare `SessionAuditReport` (default `scope=tree`, no since); `400 SchemaError` invalid scope/since, `404 SessionNotFoundError`, `503 ServiceUnavailableError` (store absent before session check; runtime absent after session check), `401` auth |

- `escape-jobs` P0 (shipped): foreground shell jobs register with the Wait Manager
  (`{kind:"shell", targetID: job_id, canBackground:true}`), enqueue with
  `notify_on_finish:true` + `notify_session_id`, detach promptly with durable
  tool-part metadata, and deliver completion via the existing durable inbox
  (`msg_job_{job}_{sid}`); job/tool verification metadata is honored by the
  verification ledger.
- `escape-jobs` P1 (shipped `f79e716`/`9970e89`/`4821bab`):
  `JobService::watch(id) -> Result<JobWatch, JobError>` (`JobWatch::{current,
  snapshot, changed}` follows `Merged { target_id }` chains, cycle-capped;
  `changed()` returns `None` when the entry disappeared with no newer snapshot);
  `set_metadata(id, Value) -> Job` (follows merged target, updates
  `job.metadata`, emits `events.changed` persisted by the host bridge and
  survives restore); `enqueue_with_metadata(lane, NewJob, Value) ->
  EnqueueResult` (atomic metadata at initial insert). Recipe jobs: `JobKind::Command`
  label `verify:<recipe>`, reason `verification recipe <id>`, owner/notify
  session, `notify_on_finish: false`, `tree_rev = Some(snapshotHash)`, metadata
  `{"verification":{repoRoot,snapshotHash,scope,paths?,recipeID,id,timeoutMs,
  command,managed:true}}`; idempotency key
  `verify:{missionID}:{repoRoot}:{snapshotHash}:{recipeID}`; watcher emits
  `verification.queued`/`started`/`recorded` (same `ver_` id). Mission
  continuation/retry Prompt jobs: boot recovery label `runtime:mission_resume`
  key `resume:{mission_id}:{anchor}` capped 3; step-limit continuation same
  label key `continue:{mission_id}:{checkpoint_id}` capped 3; durable provider
  retry label `runtime:auto_retry` key `retry:{session_id}:{attempt}:{assistant_message_id}`
  with retry metadata; all idempotent via `mission_delivery` + deterministic
  job/message ids. Tests `escape-jobs/tests/watch_metadata.rs` and the runtime
  verification/recovery/retry suites.
- `escape-jobs` P2 (shipped `ea74265`/`99d5257`/`94a1b95`): `JobKind::Deploy`
  serialized `"deploy"` (all exhaustive matches updated; scheduled/dependency/
  cancel/hold supported; never merged/split/coalesced; terminal deploy
  notifications use `notify_on_finish` without compat `lane.*` events);
  `DeployRunner` trait (`run`, default `run_cancellable(CancellationToken)`),
  `JobService::{set_deploy_runner, with_deploy_runner, has_deploy_runner}`,
  missing runner fails the job structured; `JobService::fail_job`,
  `preflight_budgets`/`preflight_budgets_with`. Budget preflight
  (`crates/escape-jobs/src/budget.rs`, root-exported): `ResourceAvailability
  {diskFreeBytes?, ramAvailableBytes?}`, `ResourceProbe`,
  `SystemResourceProbe`, `check_budgets`, `budgets_configured`, `is_heavy_lane`,
  `is_cargo_lane`, `active_target_dirs`, `probe_path`, `GIB_BYTES`/`MIB_BYTES`;
  `JobService::{set_budgets, with_budgets, budgets, set_resource_probe,
  with_resource_probe, target_dir, active_target_dirs}`; `JobError::
  BudgetExceeded {resource, required, available}` (`resource` `"disk"|"ram"|
  "maxParallelHeavyJobs"|"maxParallelCargoTargets"`; bytes/slots as in docs/34
  §6.1) mapped to `409 ConflictError` with extras by `POST /api/job` and
  `POST /api/job/deploy`; `POST /api/job` with `kind:"deploy"` → `400
  BadRequestError`. `DeployExecutor`/`recover_deploy_runs` wiring in CLI
  bootstrap (`attach_extensions` attaches executor with `BusSink` and manifest
  budgets when configured) and lazily by route/tool. Tests
  `escape-jobs/tests/{deploy,budget}.rs`, `escape-server/tests/http/{workspace_routes,
  workspace_budget,deploy_routes,deploy_404,deploy_auth,audit_routes,
  audit_errors}.rs`.
- Server route modules remain `data::*` with `routes() -> Router<AppState>`;
  P2 adds `data/workspace.rs`, `data/job_deploy.rs` and
  `data/session/audit.rs` merged in `router.rs` (protected layer). New routes
  return structured errors and never an empty success. Residual/compat:
  `POST /api/job/deploy` always returns `201`; invalid manifests fail closed
  for mutating/exec/deploy runtime tool auth (`workspace_manifest_invalid`,
  read-only tools remain allowed; `GET /api/workspace` returns 500); ACP
  `profile_wire_json` still carries the mission profile only (no manifest path
  policy/service gate over the wire). In `v0.15.0`: `GET /api/job/deploy{,/{id}}`
  exposes persisted `deploy_run` history paired with the interactive
  `SessionDeployPill` / Safe Deploy stepper popover
  (`ui/app/packages/app/src/session/agent-panels/deploy-panel.tsx`);
  `CodexAppServerDriver` adds lazy TTL-cached pre-session `status()`/`models()`
  discovery, `V2TurnStartParams.effort` and `model` forwarding,
  `developerInstructions` + `read-only` sandbox on `thread/start`, `TurnFailed`
  error propagation, and `reemit_pending` recovery; `SettingsAbout` adds
  localized policy/phase labels (`en`/`tr`/`de`) and live download progress;
  `escape-llm` adds `SharedStr::uninterned` and parse-local `SnapshotIntern`
  dedup (keeping `EMPTY_VARIANTS`/`EMPTY_COST` singletons).

### Harness orchestration rules (shipped, commit 1a20e88)

The frozen harness contract (`docs/05-subagents.md`, `docs/34` §15) is
implemented in `escape-subagents/src/{spawn,message,node,error}.rs`,
`escape-config/src/flags.rs` + `agents/prompts.rs`, `escape-runtime/src/subagent/{rules,
allow_peers,talk,write,tree,spawn/**,flags}.rs`, `subagent/roster/entries.rs`,
`key_health/selections.rs` and `escape-tools/src/key_health/mod.rs`.

- **Hierarchy & SessionFlags rework:** root may open multiple `organizer` peer
  instances per class/phase (peer placement; two peers share the tree root's
  context boxes for cross-class handoff). At Complex Level 4 the standard
  pattern is a fresh `organizer` per distinct class/phase (research vs
  implementation vs verification), reusing `subagent(sessionID=...)` only for
  follow-up waves within the same class. An organizer MUST NOT spawn or continue
  another organizer (including continuation agent/role changes and partition
  expansion; organizer cannot promote a non-foreman agent to coordinator role)
  → structured `organizer_nesting_denied` (action `subagent.spawn`, source
  `builtin`, tool `subagent`, prefix `SpawnForbiddenError`, alternative delegate
  `engineer`/root/parent coordinator). Organizer spawn/continue/partition
  requires `flags.complex.enabled && flags.complex.level >= 4`
  (`escape_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL = 4`,
  `ComplexFlag::allows_organizer()`) → below it `organizer_level_required`
  (alternative "enable /complex 4 and open organizer from root").
  `foreman` is **multi-instance** per tree (the `foreman_exists` singleton cap
  and `foreman_partition_denied` restriction are removed); each organizer or
  root may open its own `foreman` sessions while `escape-jobs` lane semaphores
  serialize shared-target builds and server-wide `restart`/`deploy`.
  `foreman` is gated by `SessionFlags.foreman.enabled` (optional override;
  omitted = auto: `false` at Basic / level 0, `true` at Complex L1–L4) →
  disabled denies `foreman_disabled`. A `foreman` may not spawn or continue
  another `foreman` → `foreman_nesting_denied`.
  `SessionFlags.rootTools` (`"full" | "readonly" | "orchestrator"`, omitted =
  auto: `full` at Basic/L1, `readonly` at L2–L3, `orchestrator` at L4; reset to
  auto via `null` in `PUT /api/session/{sid}/flags`). `GET`/`PUT
  /api/session/{sid}/flags` `effective` returns `maxDepth`, `maxChildren`,
  `rootTools`, `rootToolsSource` (`"auto" | "manual"`), `restrictsRootTools`,
  `restrictsAllDirectTools`, `foremanEnabled`, `foremanSource`
  (`"auto" | "manual"`), `heavySubagent`, `heavyPrimary`,
  `heavyPrimaryEffective`, `organizerAllowed`. Optional `flags.rootTools` and
  `flags.foreman` are omitted when unset (never `null`).
  `readonly` blocks `write`/`edit`/`patch`/`symbol_edit` with
  `complex_side_effect_denied`; `orchestrator` additionally blocks direct
  read/search/shell/lane tools and mutating `job` actions (allowing only
  `job` `status`/`list`/`wait`) with `complex_orchestrator_tool_denied`.
  Reason codes add `foreman_disabled`, `foreman_nesting_denied`, and
  `complex_orchestrator_tool_denied` (replacing `foreman_exists`).
- **Communication:** sibling subagent↔subagent talk/messages are default-denied.
  The explicit organizer grant is the optional `subagent` input
  `allow_peers: Vec<String>` with accepted targets `ses_...` (must exist in the
  same root tree), `agent:<id>` (configured agent) or `*`; only root,
  coordinator or organizer sessions may set it; stored canonically as nested
  session metadata `{"subagent":{"allowPeers":[...]}}` (the reader also accepts
  legacy flat `subagent.allowPeers`); continuation may update it; empty/invalid
  targets are `InvalidToolInput`; denial is `peer_messaging_denied` (alternative
  "Ask your organizer to spawn you with allow_peers targeting X."). Worker↔own
  organizer and parent/child rules are preserved; `allow_peers` grants `talk`
  peer messages only (`session_write` sibling remains descendant/coordinator-
  only). Any non-organizer subagent → foreman `talk`/`session_write`/`job
  notify` is denied `foreman_direct_denied` (alternative "Message your organizer;
  organizer relays to foreman."). Organizer↔foreman `talk`/`session_write`
  requires the structured optional `topic` argument in
  `build|test|conveyor|deploy|verification|job`; missing/invalid denies
  `conveyor_topic_required`. `job notify` from organizer/foreman is conveyor work
  and allowed without topic; root→foreman needs no topic. Mid-way worker
  messages route to the worker's own organizer; the worker→physical-parent
  bypass denial is preserved.
- **Visibility / runtime ownership:** `key_health(include_models=true)` adds
  `agentSelections` (`KeyHealthSelection {model, sessionID?, credentialID?,
  credentialLabel?, credentialSource?}` — ids/labels only, never key material)
  resolved live for the latest organizer/foreman session per role with
  `agentModels` fallback, plus `sessionSelections` (`KeyHealthSessionSelection[]`
  listing every non-archived `organizer`/`foreman` session in the tree with
  `sessionID`, `agent`, `title?`, `peerID?`, `coordinatorID?`, `model`,
  `credentialID?`, `credentialLabel?`, `credentialSource?`). Model `quota`
  reuses `QuotaPolicy::evaluate` (`remainingPercent`, `remainingRequests?`,
  `reservePercent?` when `> 0`, `limited`). Uncurated models stay visible unless
  every spawnable subagent role has an allowlist; per-role allowlist differences
  emit `allowedAgents`. `agentModels` also includes `architect` and `review`.
  Organizer/foreman `roster` entries carry `credentialID?`/`credentialLabel?`/
  `credentialSource?`. Prompts state the runtime owns default resolution, key
  rotation, waits/retries and budgets; strict explicit model and no-fallback
  invariants are unchanged. Cross-phase state transfers through tree context
  boxes (`box_write`/`box_read`, scope `tree`). Full batch orchestration API was
  intentionally not added (residual).
- **Structured denials:** harness rule denials reuse `PolicyDenial` +
  `metadata.policy`, best-effort durable `policy.denied` v1 and the existing
  error prefixes (`SpawnForbiddenError`, `SiblingScopeError`, `WriteScopeError`);
  message suffix `[reason_code=<code>; <alternative.description>]`.
  Reason codes: `organizer_nesting_denied`, `organizer_level_required`,
  `foreman_disabled`, `foreman_nesting_denied`,
  `complex_orchestrator_tool_denied`, `peer_messaging_denied`,
  `foreman_direct_denied`, `conveyor_topic_required` (actions/resources/
  alternatives listed above; defined in `subagent/rules.rs` and
  `capability/denial.rs`).
- **Tests:** `escape-subagents/tests/policy/harness_rules.rs`
  (`organizer_cannot_spawn_another_organizer`,
  `sibling_talk_is_default_deny_and_requires_an_explicit_grant`,
  `worker_organizer_and_parent_child_messaging_is_preserved`),
  `escape-runtime/tests/runtime/subagents/harness_rules.rs`
  (`organizer_level_gate_nesting_and_multiple_root_instances`,
  (`foreman_is_multi_instance_toggle_gated_partitionable_and_cannot_nest`),
  `harness_talk.rs` (`sibling_peer_messaging_grants_and_foreman_topic_gating`),
  `coordinator/harness_visibility.rs`
  (`key_health_and_roster_expose_organizer_foreman_model_and_active_credential`,
  `organizer_and_foreman_prompts_assign_mechanical_work_to_runtime`,
  `two_peer_organizers_share_tree_context_boxes_for_phase_handoff`),
  `escape-tools/src/key_health/tests.rs`.

### Harness bridge parity (Wave 1 + Wave 2 shipped)

- **Bridge-only routing:** when the escape-agent HTTP MCP bridge is attached
  (serve mode), `escape-agent mcp` is launched with `--no-direct-tools` so the
  local direct-tool registry stays empty and every tool call flows through the
  runtime bridge (`/api/experimental/mcp/*`); CLI `run` without a bridge keeps
  the legacy local direct-tool fallback. On the bridge endpoints,
  `directTools=true` requests the session's full allowed native tool set
  (permission/capability/root-tool filtered from
  `build_session_tools_with_profile`), while `--read-only` keeps the legacy
  orchestration-only bridge surface (`directTools=false`).
- **Authorization, audit and mutation parity:** bridged calls go through runtime
  `authorize_tool_call` (PDP/permissions, durable `policy.denied`), observer
  strips, `maybe_attach_post_edit_intelligence` mutation-ledger recording for
  `edit`/`write`/`patch`/`symbol_edit`, and `record_tree_verification_for_tool`
  for `shell`/`job`/`lane`.
- **Transcript `native` metadata:** `HarnessStreamEvent::ToolCallStart` and
  `ToolCallUpdate` carry `native: Option<Value>`; ACP projection propagates it
  into `ToolPart.native` and durable `SessionToolCalled`/`SessionToolSuccess`/
  `SessionToolFailed` events. Bridged MCP calls are marked
  `native.source = "mcp_bridge"` with `proxiedMCP: {server, tool}` metadata;
  native ACP calls are marked `native.source = "acp"`.
- **ACP permission hook:** when the bridge is attached, our MCP server
  permission requests are deferred to the bridge PDP to avoid double prompts;
  native ACP tools still use hook Ask/deny. `is_orchestration_mcp_permission`
  matches only true orchestration tools via
  `escape_runtime::is_orchestration_mcp_tool` (never `read`/`glob`/`grep`/
  `code_intel`/`edit`/`patch`/`symbol_edit`/`write`/`shell`/`job`/`lane`).
- **Permission coverage:** permission state `covered` now fails closed for empty
  resource lists (never auto-allowed by vacuous coverage, even with zero saved
  rules).
- **Custom agent profile (Wave 2):** the isolated ACP profile writes
  `<gemini_home>/config/agents/escape-agent-harness.md` (frontmatter
  `mainAgent: true`, `subagent: false`, `excludeDefaultComponents: true`,
  `inheritMcp: true`; body `# Escape Agent Harness`) and hash marker
  `acp_dir/escape-agent-harness.hash`, launching
  `agy acp --agent escape-agent-harness` only on `agy >= 1.2.1`
  (`CUSTOM_AGENT_MIN_VERSION`).
  `LiveRuntime` respawns when the hash/on-disk agent file changes;
  `prepare_chat_session_with_policy` includes `agent=escape-agent-harness:<hash>`
  in the policy key. `turn/acp/policy.rs` appends an `[Escape Agent Runtime
  Context]` block to `_meta.antigravity.systemPrompt.append` with working
  directory, platform, UTC date, available escape-agent tools, and a tool-usage
  note. Verification is offline fake-agent tests plus binary/strace/changelog
  probing; a live `agy` ACP smoke test remains pending.

### Preserved existing contracts

- `POST /api/session/{sid}/background` keeps its exact contract: no body, `404`
  missing session, `503 runtime_unavailable`, `204` empty on success or no-op,
  idempotent. A successful detach returns `204` only after each detached
  foreground tool part has left `running`.
- `POST /api/experimental/session/{sid}/wait`, flags routes and persisted
  `flags`/`subagentMode`/`maxDepth` metadata, permission routes/events, job
  routes/events (`/api/job/*`, legacy `/api/experimental/lane*`), and existing
  SSE frames are unchanged. New fields are optional and additive.
- Design details, state machines, migrations, tests and rollout live in
  [34 — Mission Runtime](34-mission-runtime.md). P0, P1 and P2 sections there
  are shipped and marked with commits.

## Ownership map (wave 1)

| Owner | Crate | Files it may create/edit |
|---|---|---|
| `Types` | `escape-types` | all files under `crates/escape-types/src`, its `Cargo.toml` |
| `Store` | `escape-store` | all files under `crates/escape-store/src`, its `Cargo.toml` |
| `Config` | `escape-config` | all files under `crates/escape-config/src`, its `Cargo.toml` |
| `Llm` | `escape-llm` | all files under `crates/escape-llm/src`, its `Cargo.toml` |
| `Tools` | `escape-tools` | all files under `crates/escape-tools/src`, its `Cargo.toml` |

No owner edits `Cargo.toml` at the workspace root, `escape-server`, `escape-cli`, or
another owner's crate. No owner runs `cargo check`/`test` until their own code
is complete, then runs exactly `cargo check -p <crate>` and
`cargo test -p <crate>` once. No `cargo fmt` on the workspace (the coordinator
runs it).

## Dependency rule

Wire entities are JSON. Store and Config own their row/document structs; they
must not wait for `escape-types` to grow. They may use `oc_types::{SessionId,
ProjectId, EventEnvelope}` and `serde_json::Value` for bodies. `escape-types` must
not depend on store/config/llm/tools.

## `escape-types`

Names that downstream code will import:

```rust
// id.rs (already exists)
pub struct EventId, SessionId, MessageId, ProjectId, PermissionRequestId, SavedPermissionId,
             ObservationId, GoalId, MemoryId, LaneId;

// session.rs
pub struct SessionInfo { /* exact wire Session.Info */ }
pub struct SessionTimes { pub created: i64, pub updated: i64, /* optional */ }
pub struct Tokens { pub input: i64, pub output: i64, pub reasoning: i64, pub cache: CacheTokens }
pub struct ModelRef { pub provider_id: String, pub id: String, pub variant: Option<String>, #[serde(skip_serializing_if = "Option::is_none")] pub credential_id: Option<String> }
pub struct LocationInfo { pub directory: String, pub project: ProjectRef, pub subpath: Option<String> }

// message.rs
pub struct Message { /* tagged by `type`, mirrors SessionMessage.Info */ }
pub enum MessageBody { User(UserMessage), Synthetic(SyntheticMessage), Assistant(AssistantMessage), ... }
pub struct AssistantMessage { pub agent: String, pub model: ModelRef, pub content: Vec<AssistantPart>, ... }
pub enum AssistantPart { Text(TextPart), Reasoning(ReasoningPart), Tool(ToolPart) }
pub struct ToolPart { pub id: String, pub name: String, pub executed: Option<bool>, pub state: ToolState, pub time: PartTimes }
pub enum ToolState { Streaming{input: String}, Running{input: Value, metadata: Option<Value>}, Completed{...}, Error{...} }

// inbox.rs
pub struct InboxItem { pub id: String, pub kind: InboxKind, pub payload: Value, pub delivery: Delivery }
pub enum InboxKind { User, Synthetic, Compaction, Move, Peer, Observer }
pub enum Delivery { Steer, Queue }

// event.rs (extend existing envelope)
pub struct Durable { aggregate_id: String, seq: i64, version: u32 }
// event payloads are `Value` for now; add typed structs only for events we emit in phase 1:
pub struct SessionCreated, SessionRenamed, SessionDeleted, SessionExecutionStarted,
           SessionExecutionSucceeded, SessionExecutionFailed, SessionExecutionInterrupted,
           SessionInboxEnqueued, SessionInboxDelivered, SessionTextDelta, SessionToolCalled, ...
```

Rules: optional fields omitted; `#[serde(rename)]` exactly as `types.ts`;
`type` is the discriminator; timestamps are `i64` ms. Tests must round-trip
fixtures copied from `types.ts` (hand-written JSON is fine).

## `escape-store`

```rust
pub struct Store { /* writer actor + read pool */ }
pub struct StoreError { /* thiserror */ }

pub struct NewSession {
    pub id: String, pub parent_id: Option<String>, pub project_id: String,
    pub directory: String, pub title: Option<String>, pub agent: Option<String>,
    pub model: Option<Value>, pub metadata: Option<Value>, pub permissions: Option<Value>,
    pub time_created: i64,
}
pub struct SessionQuery {
    pub limit: usize, pub order: Order, pub search: Option<String>,
    pub parent_id: Option<Option<String>>, pub archived: Option<bool>,
    pub directory: Option<String>, pub project: Option<String>, pub cursor: Option<String>,
}
pub struct SessionPage { pub items: Vec<Value>, pub cursor: Cursor }
pub struct Cursor { pub previous: Option<String>, pub next: Option<String> }

pub struct NewMessage {
    pub id: String, pub session_id: String, pub kind: String,
    pub data: Value, pub time_created: i64,
}
pub struct MessageQuery { pub session_id: String, pub limit: usize, pub order: Order,
    pub cursor: Option<String>, pub kind: Option<String> }
pub struct MessagePage { pub items: Vec<Value>, pub cursor: Cursor }

pub struct NewInbox { pub id: String, pub session_id: String, pub kind: String,
    pub payload: Value, pub delivery: Delivery }
pub struct NewEvent { pub id: String, pub aggregate_id: String, pub kind: String,
    pub data: Value, pub durable: bool, pub version: u32, pub created: i64 }

impl Store {
    pub async fn open(path: impl Into<std::path::PathBuf>) -> Result<Self, StoreError>;
    pub async fn open_memory() -> Result<Self, StoreError>;

    pub async fn create_session(&self, new: NewSession) -> Result<Value, StoreError>;
    pub async fn get_session(&self, id: &str) -> Result<Option<Value>, StoreError>;
    pub async fn list_sessions(&self, query: SessionQuery) -> Result<SessionPage, StoreError>;
    pub async fn patch_session(&self, id: &str, patch: SessionPatch) -> Result<(), StoreError>;
    pub async fn delete_session(&self, id: &str) -> Result<(), StoreError>;

    pub async fn append_message(&self, new: NewMessage) -> Result<Value, StoreError>;
    pub async fn get_message(&self, session_id: &str, id: &str) -> Result<Option<Value>, StoreError>;
    pub async fn list_messages(&self, query: MessageQuery) -> Result<MessagePage, StoreError>;
    pub async fn update_message(&self, session_id: &str, id: &str, data: Value) -> Result<(), StoreError>;

    pub async fn enqueue(&self, new: NewInbox) -> Result<Value, StoreError>;
    pub async fn list_inbox(&self, session_id: &str) -> Result<Vec<Value>, StoreError>;
    pub async fn promote_inbox(&self, session_id: &str, id: &str) -> Result<Option<Value>, StoreError>;
    pub async fn cancel_inbox(&self, session_id: &str, id: &str) -> Result<bool, StoreError>;
    pub async fn set_delivery(&self, session_id: &str, id: &str, delivery: Delivery) -> Result<(), StoreError>;

    pub async fn append_event(&self, event: NewEvent) -> Result<i64, StoreError>;
    pub async fn events_after(&self, session_id: &str, after: i64, limit: usize)
        -> Result<Vec<StoredEvent>, StoreError>;

    // Context boxes (`docs/25-context-boxes.md`), migrations 0011, 0013, 0015.
    // Scopes: `BOX_SCOPES` = ["tree", "session", "project"].
    pub async fn write_box(&self, write: WriteBox, append: bool) -> Result<Value, StoreError>;
    pub async fn edit_box(&self, edit: EditBox) -> Result<Value, StoreError>;
    pub async fn patch_box_meta(&self, patch: BoxMetaPatch) -> Result<Value, StoreError>;
    pub async fn get_box(&self, root_id: &str, key: &str, include_expired: bool)
        -> Result<Option<Value>, StoreError>;
    pub async fn get_box_with_project(&self, /* ... */) -> Result<Option<Value>, StoreError>;
    pub async fn get_box_by_id(&self, id: &str, include_expired: bool)
        -> Result<Option<Value>, StoreError>;
    pub async fn list_boxes(&self, query: BoxQuery) -> Result<BoxPage, StoreError>;
    pub async fn search_boxes(&self, query: BoxSearchQuery) -> Result<Vec<Value>, StoreError>;
    pub async fn delete_box(&self, root_id: &str, key: &str) -> Result<bool, StoreError>;
    pub async fn delete_box_with_project(&self, /* ... */) -> Result<bool, StoreError>;
    pub async fn delete_box_by_id(&self, id: &str) -> Result<bool, StoreError>;
    pub async fn expire_temporary_boxes(&self, root_id: &str) -> Result<usize, StoreError>;
    pub async fn box_keys(&self, root_id: &str) -> Result<BTreeSet<String>, StoreError>;
    pub async fn project_box_keys(&self, project_id: &str) -> Result<BTreeSet<String>, StoreError>;
}
```

`context_box` supports three scopes (`tree` keyed by `(root_id, key)`,
`session` keyed by `(root_id, owner_session, key)`, and `project` keyed by
`(project_id, key)` with `root_id = NULL`, `kind = "stable"`, required non-empty
`description`, and `oc_store::ensure_no_secret` validation). Deleting a session
removes `session`-scoped boxes while leaving `project`-scoped boxes intact.
Writes and edits run inside the writer transaction, soft-deleted rows recreate
with `revision = 1`, and `expire_temporary_boxes` stamps live `temporary` rows
in `tree`/`session` scope. See `docs/25-context-boxes.md` and `crates/escape-store/src/boxes.rs`.

Implementation requirements:

- one writer task owns the write connection; reads use a small pool;
- WAL, `synchronous=NORMAL`, `busy_timeout=5000`, `foreign_keys=ON`;
- schema/migrations exactly per `docs/03-storage.md` (wire tables);
- `(session_id, seq)` unique; `append_event` allocates the seq in the same
  transaction as the projection; durable events persist by default;
- user/assistant message rows store `data` JSON exactly;
- tests: open temp DB, create/list/patch/delete session, message page
  pagination, inbox duplicate id ⇒ conflict, seq monotonic, reopen preserves
  data.

`Value` bodies are the wire object (e.g. `Session.Info`, `Message`). The server
passes them through; no second conversion.

## `escape-config`

```rust
pub struct ConfigService { /* immutable snapshot + source entries */ }
pub struct ConfigError { /* thiserror */ }
pub struct LoadOptions { pub directory: PathBuf, pub env: std::collections::HashMap<String,String> }

pub struct ConfigEntry { pub kind: EntryKind, pub path: Option<String>, pub info: Value }
pub enum EntryKind { Document, Directory }

impl ConfigService {
    pub fn load(options: LoadOptions) -> Result<Self, ConfigError>;
    pub fn entries(&self) -> &[ConfigEntry];             // GET /api/config
    pub fn merged(&self) -> &Value;
    pub fn agents(&self) -> Vec<Value>;                  // Agent.Info wire objects
    pub fn agent(&self, id: &str) -> Option<Value>;
    pub fn permissions(&self) -> &[PermissionRule];
    pub fn evaluate(&self, agent: Option<&str>, action: &str, resource: &str) -> Effect;
    pub fn skills_roots(&self) -> Vec<PathBuf>;
    pub fn mcp_servers(&self) -> Value;
    pub fn shell(&self) -> String;
    pub fn model(&self) -> Option<String>;
    // live `models` cell: PUT /api/config/models publishes here, the runtime
    // re-parses it per spawn/turn, and the registry reads the same cell.
    pub fn models_section(&self) -> Value;              // owned clone, `{}` when absent
    pub fn set_models(&self, models: Value);            // replaces + bumps revision
    pub fn models_revision(&self) -> u64;
    pub fn refresh_models_from_disk(&self) -> Result<(), String>;
}
/// Legacy agent ids -> canonical ids (build->engineer, plan->architect,
/// reviewer->review, builder->foreman), case-insensitive and trimmed.
pub fn normalize_agent_id(id: &str) -> &str;
pub struct PermissionRule { pub action: String, pub resource: String, pub effect: Effect }
pub enum Effect { Allow, Deny, Ask }
```

Must implement: file discovery order, JSONC parse, `{env:}`/`{file:}`, V1
aliases, agent builtins (engineer/architect/review/general/explore/ui/docs/organizer/foreman/heavy
plus the hidden compaction/title/summary; legacy ids build/plan/reviewer/builder
normalize to engineer/architect/review/foreman), `flags::{SessionFlags, ComplexFlag, HeavyFlag}` (`escape-config/src/flags.rs`),
last-match-wins glob permissions, agent permission composition. Tests for each.
No network. `ConfigService::load` must not block on well-known/Console; those
are out of scope in phase 1.

## `escape-llm`

Define its own types; downstream imports:

```rust
pub struct ModelInfo { /* id, providerID, name, capabilities, limit, cost, variants, ... */ }
pub struct Catalog { /* bundled snapshot + config overlay */ }
impl Catalog {
    pub fn from_snapshot(json: &str) -> Result<Self, LlmError>;
    pub fn models(&self) -> Vec<ModelInfo>;
    pub fn providers(&self) -> Vec<ProviderInfo>;
    pub fn resolve(&self, reference: &str) -> Result<ResolvedModel, LlmError>;
}

pub struct LlmRequest { pub model: ResolvedModel, pub system: Vec<String>, pub messages: Vec<LlmMessage>,
    pub tools: Vec<ToolDef>, pub options: LlmOptions }
    // `LlmOptions` includes `pub credential_id: Option<String>` (explicit key preference or `"env"`, passed through `Runtime::credential_pool_for` and `escape-antigravity`).
pub struct LlmClient { /* reqwest */ }
impl LlmClient {
    pub fn new() -> Result<Self, LlmError>;
    pub async fn stream(&self, request: LlmRequest) -> Result<LlmStream, LlmError>;
}
pub enum LlmEvent { StepStart, TextStart, TextDelta{delta:String}, TextEnd{text:String},
    ReasoningDelta{delta:String}, ToolInputStart{id:String,name:String},
    ToolInputDelta{id:String,delta:String}, ToolInputEnd{id:String,text:String},
    ToolCall{id:String,name:String,input:Value}, Finish{reason:String,usage:Usage},
    ProviderError{message:String} }
pub type LlmStream = futures_util::stream::BoxStream<'static, LlmEvent>;
```

Catalog: models.dev is a **dynamic source**, matching upstream, not a build
artifact. `catalog::refresh` fetches the published catalog
(`https://models.dev/api.json`, overridable with `OPENCODE_MODELS_URL`), caches
the raw body atomically, and **replaces** the served catalog: an additive merge
would keep a model upstream renamed, repriced or withdrew forever. The embedded
7.9 MB snapshot is only the cold-start floor for a machine that has never
fetched.

Replacement is gated on [`is_plausible`] (at least
`MIN_PLAUSIBLE_MODELS = 100` models), so a truncated response is a rejected
publish rather than an empty picker; a body that does not parse is also
rejected. A successful swap re-applies the same overlays the boot path uses
(config `providers`, Antigravity discovery) and then publishes
`models-dev.refreshed` so clients re-read the catalog.

**Provider-side `opencode-go` model discovery (issue #12).** Unlike the
Antigravity client, the `opencode-go` provider does serve a public OpenAI-style
model list: `GET https://opencode.ai/zen/go/v1/models` returned
`{"object":"list","data":[…]}` with 37 models on 2026-11-24, including
`hungerg-free` (canonical-free, context 1,000,000, $0/$0) and `hy4-flash-free`
(canonical `tencent/hy4-flash`, context 1,048,576, $0/$0). The endpoint is
unauthenticated; `/zen/go/v1/usage` is the authenticated quota sibling and is
unrelated. Public helpers in `catalog::refresh`: `OPENCODE_GO_PROVIDER_ID`,
`OPENCODE_GO_MODELS_URL`, `OPENCODE_GO_MODELS_URL_ENV`
(`OPENCODE_GO_MODELS_URL`, an env-overridable URL),
`OPENCODE_GO_CACHE_FILE`/`opencode_go_cache_path()`,
`MIN_PLAUSIBLE_PROVIDER_MODELS`, `opencode_go_models_url()`,
`parse_provider_models(body, provider_id) -> Result<Vec<ModelInfo>, LlmError>`,
`fetch_opencode_go_models_with_body`, `apply_provider_models`,
`provider_membership` and `is_plausible_provider_list`.

The feed rows are models.dev **v2** records, so `parse_provider_models` reshapes
the `data` array into a v2 provider document and runs it through
`Catalog::from_snapshot`. That is deliberate: an earlier hand-rolled field copy
kept only `id`/`name`/`canonical_id`/`limit`/`tools`, which degraded every
provider-discovered model to `Protocol::Unsupported` with an empty `cost` and no
variants. Going through the shared converter keeps the wire route
(`chat-completions` → OpenAI, `messages` → Anthropic, `generate-content` →
Gemini), the price band(s), modality collapse and reasoning variants. Rows whose
route this client cannot speak (`responses`, `systemone`, `images`,
`embeddings`) are returned with `Protocol::Unsupported` rather than dropped; the
transport rejects that protocol loudly and the registry keeps such rows out of
the chat picker. `canonical_id` is carried across explicitly because the v2
converter does not read it.

**The provider list is authoritative for membership.** `models.dev` still lists
models a Go subscription no longer includes, verified live on 2026-11-24:
`space-bunny`, `minimax-m3.1-flash-free`, `step-5-preview-free` and
`gemini-4-argon-contributor` answer `isn't included in OpenCode Go`, while
`glm-5.2`, `minimax-m2.7`, `mimo-v2.5`, `crouton-alpha-free` and
`longcat-2.5-free` answer `has been deprecated`. So the feed drives two
operations, in this order: `Catalog::upsert_provider_models` (the published
entries carry their own route and prices) and then
`Catalog::retain_provider_models` (ids the subscription dropped are withdrawn,
never offered). `apply_provider_models` is the single implementation of that
pairing, shared by the boot path, the background loop and
`POST /api/model/refresh`.

Membership is gated **relatively**, not against the flat
`MIN_PLAUSIBLE_PROVIDER_MODELS` (1): `is_plausible_provider_list(fetched,
served)` requires `fetched * 2 >= served`, so a truncated answer still upserts
what it published but withdraws nothing. Losing more than half a subscription
on one fetch is a bad response, not a decision.

There is no automatic model fallback and no hidden filtering here: a newly
published model appears because the feed lists it, and disappears only when the
feed stops listing it. `models.hidden` still governs picker visibility per
`AGENTS.md`.

**Feed bridge (`opencode` → `opencode-go`).** The picker groups by
`providerID`, and a row the models.dev feed publishes only under `opencode`
(Zen route `https://opencode.ai/inference/openai/v1`) lands in the "`OpenCode`"
group even when the connected credential is `opencode-go`. For the narrow,
explicit list `OPENCODE_GO_FEED_BRIDGE_IDS` (today `muse-ember-1.1-free`, a
Zen-published free row) `apply_provider_models` mirrors the feed row under
`opencode-go` — provider id changed, inference origin rewritten onto
`https://opencode.ai/inference/go/openai/v1`, everything else verbatim — and
adds the id to the membership set *before* the prune, so it survives while the
Go list remains the authority for every other id. An id not listed is never
bridged, and the plausibility gate is decided before any upsert, so a
truncated list changes nothing, bridge included.

**Provider-independent discovery (`catalog::discovery`).** `opencode-go` and
`nous` are the two feeds this repository ships with. Every other provider that
publishes a model list used to need a hand-written `providers.<id>.models`
overlay; `catalog::discovery` is the generic path. Given a target it fetches the
provider's list in its native shape, converts the rows to `ModelInfo`, and adds
only the ids the catalog does not already serve.

```rust
pub const MAX_DISCOVERY_PAGES: usize = 20;
pub const DEFAULT_ANTHROPIC_PACKAGE: &str = "@ai-sdk/anthropic";
pub const DEFAULT_GEMINI_PACKAGE: &str = "@ai-sdk/google";
pub const DEFAULT_OPENROUTER_PACKAGE: &str = "@opencode/ai/providers/openrouter";

pub enum DiscoveryApi { OpenAiCompatible, OpenRouter, Anthropic, Gemini }
pub enum DiscoveryAuth {
    Bearer(Zeroizing<String>),
    Header { name: String, value: Zeroizing<String> },
    Query  { name: String, value: Zeroizing<String> },
}
pub struct DiscoveryTarget {
    pub provider_id: String,
    pub api: DiscoveryApi,
    pub base_url: String,                 // inference URL; discovery appends its own path
    pub package: Option<String>,          // SDK package used to synthesize a bare route
    pub auth: Option<DiscoveryAuth>,
    pub extra_headers: Vec<(String, String)>,
}
impl DiscoveryTarget {
    pub fn new(provider_id: impl Into<String>, api: DiscoveryApi,
        base_url: impl Into<String>) -> Self;
    pub fn with_package(self, package: impl Into<String>) -> Self;
    pub fn with_auth(self, auth: DiscoveryAuth) -> Self;
    pub fn with_header(self, name: impl Into<String>,
        value: impl Into<String>) -> Self;
}
pub struct DiscoveredModels { pub raw_body: String, pub models: Vec<ModelInfo> }
pub struct DiscoveryApplied { pub added: usize, pub skipped_existing: usize }

pub async fn fetch_discovery(client: &Client, target: &DiscoveryTarget)
    -> Result<DiscoveredModels, LlmError>;
pub fn parse_discovery_body(body: &str, target: &DiscoveryTarget)
    -> Result<Vec<ModelInfo>, LlmError>;
pub fn apply_discovered_models(catalog: &mut Catalog, provider_id: &str,
    models: Vec<ModelInfo>) -> DiscoveryApplied;
pub fn is_plausible_discovery(fetched: usize) -> bool;
pub fn discovery_cache_path(provider_id: &str) -> std::path::PathBuf;
```

Endpoint shapes, one per `DiscoveryApi`: OpenAI-compatible `GET /models`
(`{"data":[{"id":…}]}`), `OpenRouter` `GET /models` (also carries prices,
modalities and parameters), Anthropic `GET /v1/models` (`x-api-key` or Bearer
plus a default `anthropic-version: 2023-06-01`; a base URL already ending in a
`/vN` segment is used as-is), Gemini `GET /models` (key header or `?key=`; only
rows advertising `generateContent` become chat models). Anthropic follows
`has_more`/`last_id` and Gemini follows `nextPageToken`, both bounded by
`MAX_DISCOVERY_PAGES = 20`; the pages are merged into one normalized body that
`parse_discovery_body` re-parses identically, so a cache hit and a network hit
produce the same models. A row that publishes only an id gets a route
synthesized from the target's `package` and `base_url`; a row whose route this
client cannot speak keeps `Protocol::Unsupported` instead of being guessed at.

**Additive, never authoritative.** `apply_discovered_models` only inserts ids the
catalog does not already serve (`DiscoveryApplied::added`), leaves every existing
entry exactly as it is (`skipped_existing`), and models whose `provider_id` does
not match are skipped rather than attached to the wrong provider. Nothing is
removed: discovery has no membership authority. Pruning stays an explicit,
provider-owned decision in `refresh::apply_provider_models`, whose
`is_plausible_provider_list` relative gate is unchanged.

Layering, low to high:

```text
embedded snapshot < live models.dev feed < discovery < providers.<id>.models overlay < antigravity
```

So a bare provider list can never downgrade a richer models.dev entry (price
band, variants, canonical route), and an operator can still override any
discovered id from config: the module contract is that callers run the
`providers` overlay **after** discovery.

`is_plausible_discovery` is a flat floor of `MIN_PLAUSIBLE_PROVIDER_MODELS` (1),
not the relative membership gate the shipped feeds use: an empty body is a bad
response, but a short one is not evidence of a withdrawal when nothing can be
withdrawn. Every fetch failure (transport, HTTP status, malformed body, empty
list) is an `Err` and the caller keeps serving its current catalog.

The cache is `<data dir>/<sanitize(provider_id)>-models-cache.json`
(`discovery_cache_path`); the provider id is slugged to `[a-z0-9._-]` with every
other character replaced by `-` and an empty id falling back to `provider`, so
an id cannot escape the data directory. The directory follows the catalog
cache's precedence (`ESCAPE_DATA_DIR`, `OPENCODE_DATA_DIR`, `XDG_DATA_HOME`,
`HOME`), and writes go through `refresh::write_cache` (temp file + rename), so
`kill -9` leaves either the old or the new body.

Credentials never enter the config document, a log line or an error message:
`DiscoveryAuth`'s `Debug` is redacted (`Bearer(<redacted>)`, header/query values
replaced with `<redacted>`), transport errors are stripped of their URL, and a
URL echoed in an HTTP error is truncated at `?` so a query credential cannot
leak.

**Call sites.** `escape-llm` owns the transport and parsing; target selection,
credential resolution and the merge order live in `escape-server`. The server
orchestration API is documented under "Server modules" above:
`discover_provider_models`, `apply_discovery_targets`,
`apply_discovery_targets_skipping` and `ProviderDiscoveryReport` in
`crates/escape-server/src/data/model/`. `crates/escape-cli/src/bootstrap/` calls
`apply_discovery_targets` cache-only at boot and live in `refresh_catalog_once`.
Both `escape-server` (`POST /api/model/refresh`) and `escape-cli` apply `antigravity`
and `antigravity_acp` overlays uniformly (see [32](32-modular-provider-registry.md)).

**Modular provider registry (`escape-llm::registry`) & rotation updates.**
`ProviderRegistry` (`escape-llm::registry`) centralizes built-in and dynamically
registered provider metadata (`ProviderPlugin` / `ProviderDescriptor`),
discovery target profiles, bidirectional subscription aliases, and modular
`ReasoningDialect` synthesis (including discovered Anthropic/Gemini/OpenAI-compat
models). `HarnessTurnHook` gains a default `pool_health()` snapshot returning
`KeyHealthProvider` rows so `escape-runtime::key_health` surfaces isolated
`antigravity-acp` profiles. `HarnessTurnRequest` carries resolved `flags`,
`restricts_root_tools`, `orchestration_auto_allow`, and `policy_signature` so
`run_harness_turn` injects full `mode_instructions`, `team_role_instructions`,
and ACP orchestration policy while `AntigravityAcpManager::prepare_chat_session_with_policy`
refreshes the ACP session whenever flags/role change, switches Complex L2-L4
roots to `"escape-agent-orchestrator"` (`escape-agent mcp --no-direct-tools --session <sid> --bridge-file ...`
backed by `/api/experimental/mcp/*`), and rejects direct `fs/read_text_file` and
native `run_command`/edit permission requests on restricted roots. `subagent` and
`roster` skip synchronous waiting when caller and child share a serialized
external harness lock. `subagent` continuation (`continue_child`) accepts
`model`, `key`/`credentialID`, `agent`, `role`, `lane`, and `group` overrides.

A background loop refreshes the published catalog 30 s after boot (startup stays
offline, per `docs/15-performance.md`): `spawn_catalog_refresh_loop` runs
`refresh_catalog_once`. When the catalog endpoint serves an `ETag` (both
`models.opencode.ai` and `models.dev` do), every poll sends `If-None-Match` with
the stored validator (`cache_etag_path` next to `models-cache.json`); a `304`
skips the 12 MB body, and an unchanged `opencode-go`/`nous` body is detected by
byte comparison with its cache, so a poll with no changes neither swaps the cell
nor publishes an event. A `200` body, a changed provider feed or the periodic
full pass (every `REFRESH_INTERVAL`, 6 h, and the first pass after boot) runs the
layered merge: live feed, the `opencode-go` and `nous` bodies, discovery, the
config `providers` overlay and the Antigravity overlay, then swaps the cell and
publishes `models-dev.refreshed`. Generic discovery runs on a full pass or when
the published catalog changed, so a provider release published upstream becomes
visible within `CONDITIONAL_REFRESH_INTERVAL` (5 min) without a restart, rebuild
or manual snapshot edit. When the upstream serves no `ETag`, the loop falls back
to 6 h full-body polls. It returns without a swap when no feed produced a payload
and discovery added nothing. The `opencode-go` and `nous` raw bodies are cached in
`opencode-go-models-cache.json` and `nous-models-cache.json`. At startup the
cached bodies are applied under the same gates, so an offline restart serves the
last fetched membership *and* stops offering models withdrawn since the previous
run. `refresh_now` is the one-shot form: it fetches an **explicit** URL (never
mutating process environment), atomically caches the raw body and only then
invokes `apply`; a failed fetch never calls `apply`.

`POST /api/model/refresh` (escape-server, additive local route) invokes that
one-shot path with `refresh::models_url()` and `refresh::cache_path()`. Its
synchronous `apply` closure only validates the body (`parse_live`, the
`is_plausible` gate, `apply_builtin_providers`) and parks it; the layered merge
then runs over the parked catalog — discovery, config `providers` overlay,
Antigravity overlay, `CatalogCell::replace`, then publish `models-dev.refreshed`.
It answers
`{"data":{"modelCount":N,"refreshed":true}}` only when the swap really happened;
a missing catalog cell is `503 ServiceUnavailableError`, while fetch, parse,
plausibility and overlay failures are `502 ProviderError` and neither swap the
cell nor publish the event. `GET /api/model` keeps its `{location,data:[...]}`
shape.

Event `models-dev.refreshed` carries `{data:{}}` with no extra fields; clients
use it as a cache-invalidation signal and re-read the catalog. It shares the
wire-legal empty-data shape with the other lifecycle events (generated
`types.ts` / `openapi.json`).

Variant dedup contract for `session.model.selected` and
`session.model.fallback`: when the next selection keeps the same `providerID`
and model `id` and its normalized variant is unchanged, the redundant durable
event is suppressed. Normalization treats absent, `""` and `"default"`
(case-insensitive) as the same variant; `"high"` → `"max"` is a real switch and
still patches the session and emits the event. Manual `POST /api/session/:sid/model`
with an unchanged selection likewise omits the notice event while remaining a
successful request. Catalog validation and resolution
still run before any dedup decision.

```rust
pub struct CatalogCell { /* RwLock<Arc<Catalog>> + revision */ }
impl CatalogCell {
    pub fn new(catalog: Catalog) -> Self;
    pub fn from_arc(catalog: Arc<Catalog>) -> Self;
    pub fn current(&self) -> Arc<Catalog>;      // pins one generation per turn
    pub fn replace(&self, catalog: Catalog);
    pub fn update(&self, apply: impl FnOnce(&mut Catalog));
    pub fn revision(&self) -> u64;
    pub fn provider(&self, id: &str) -> Option<ProviderInfo>;
    pub fn model(&self, provider_id: &str, id: &str) -> Option<ModelInfo>;
    pub fn models(&self) -> Vec<ModelInfo>;
    pub fn providers(&self) -> Vec<ProviderInfo>;
    pub fn first_model(&self) -> Option<ModelInfo>;
    pub fn model_count(&self) -> usize;
}
pub mod catalog::refresh {
    pub const CONDITIONAL_REFRESH_INTERVAL: std::time::Duration; // 5 min
    pub enum LiveFetch {
        NotModified,
        Modified { body: String, etag: Option<String> },
    }
    pub fn client() -> reqwest::Client;          // on-demand refreshes without a reqwest dep
    pub async fn fetch_live(client: &reqwest::Client, url: &str) -> Result<String, LlmError>;
    pub async fn fetch_live_conditional(client: &reqwest::Client, url: &str,
        etag: Option<&str>) -> Result<LiveFetch, LlmError>;
    pub fn cache_etag_path(cache: &std::path::Path) -> std::path::PathBuf;
    pub fn read_cache_etag(cache: &std::path::Path) -> Option<String>;
    pub fn write_cache_etag(cache: &std::path::Path, etag: Option<&str>) -> Result<(), String>;
    pub async fn refresh_now<F>(client: &reqwest::Client, url: &str,
        cache: &std::path::Path, apply: F) -> Result<(), String>
        where F: Fn(&str) -> Result<(), String>;
    pub fn parse_live(body: &str) -> Result<Catalog, LlmError>;
    pub fn is_plausible(catalog: &Catalog) -> bool;
    pub fn replace_live(cell: &CatalogCell, body: &str) -> Result<usize, LlmError>;
    pub fn spawn_refresh_loop<F>(apply: F) -> tokio::task::JoinHandle<()>
        where F: Fn(&str) -> Result<(), String> + Send + 'static;
    pub fn models_url() -> String;
    pub fn cache_path() -> std::path::PathBuf;
    pub fn read_cache(path: &std::path::Path) -> Option<Result<String, String>>;
    pub fn write_cache(path: &std::path::Path, body: &str) -> Result<(), String>;
    pub async fn write_cache_async(path: &std::path::Path, body: &str) -> Result<(), String>;
}
```

`AppState::catalog()` now returns `Option<Arc<Catalog>>` (one pinned generation);
`AppState::with_catalog` still accepts a fixed `Arc<Catalog>` for tests and
`AppState::with_catalog_cell` takes the shared cell a live refresh swaps.
`RuntimeConfig::catalog` is an `Arc<CatalogCell>`, so the picker and the turn
loop cannot disagree about which models exist. The cache path is
`OPENCODE_MODELS_CACHE`, else `<data dir>/models-cache.json`.

OpenAI-compatible chat, Anthropic messages and Gemini `:streamGenerateContent`
plus Gemini Interactions (`/interactions`) streams, Google Cloud Vertex AI ADC
(`${GOOGLE_VERTEX_*}` endpoint expansion + RS256 Service Account / `authorized_user`
OAuth2 refresh), SSE parser, single-owner `RetryPolicy`, `governor` GCRA + Tier 1
spend velocity rate limiter, Gemini `error.details` (`RetryInfo` / `QuotaFailure`)
+ `promptFeedback.blockReason` (`FailureKind::PolicyBlocked`) classification,
tiered dynamic timeouts (`Timeouts::for_variant`), `zeroize`-protected secrets
and `detect_auth()`, and `apply_builtin_providers` frontier Gemini/Vertex specs.
Tests use local axum fake servers; no real API keys.



## `escape-tools`

```rust
#[async_trait::async_trait]
pub trait Tool: Send + Sync {
    fn name(&self) -> &str;          // borrowed: MCP names are Strings
    fn description(&self) -> &str;
    fn schema(&self) -> Value;
    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError>;
}
pub struct ToolContext {
    pub session_id: String,
    pub directory: PathBuf,
    pub cwd: PathBuf,
    /// Cancelled when the owning execution is interrupted; detached helpers
    /// (the foreground subagent wait) stop through it instead of being orphaned.
    pub cancel: Option<CancellationToken>,
    /// True for `heavy` workers and unrestricted primary sessions (`Basic` or
    /// `Complex Level 1`) with `flags.heavy.primary`; lifts default `read`
    /// line/byte caps unless overridden explicitly.
    pub whole_read: bool,
}
#[derive(Default)]
pub struct ToolResult { pub output: Option<String>, pub content: Option<Value>, pub metadata: Option<Value> }
pub struct ToolError { pub message: String, pub metadata: Option<Value> }  // thiserror + helpers
```

### `key_health` (read-only)

`crates/escape-tools/src/key_health/mod.rs`, registered in `ToolRegistry::with_defaults`
and merged into every execution by the runtime (`turn/session.rs`). The tool owns
no state: `oc_tools::key_health::with_key_health_source` binds a
`KeyHealthSource` in task-local storage for one call, the same pattern
`code_intel` (compat config alias `code_map`) uses for its semantic oracle (`turn/tools/run.rs`). The runtime's
implementation (`escape-runtime/src/key_health/{mod,selections}.rs`) joins
`Store::credential_pool` with `oc_llm::KeyPool::entries` and resolves
`agentSelections` for live `organizer`/`foreman` sessions (fallback
`agentModels`).

- Arguments: none required; optional `provider` (string, exact provider id);
  `include_models = true` includes selectable models, quotas, favorites/notes,
  `allowedAgents` (when per-role allowlists differ), `agentModels` (including
  `architect` and `review`), `agentSelections`, and `sessionSelections`.
- Result: `{"summary": "<one line>", "providers": [{"providerID": "...",
  "keys": [...]}], "agentModels": {...}, "agentSelections": {"organizer":
  {"model": "provider/id[#variant]", "sessionID?", "credentialID?",
  "credentialLabel?", "credentialSource?"}, "foreman": {...}},
  "sessionSelections": [{"sessionID": "...", "agent": "organizer|foreman",
  "title?", "peerID?", "coordinatorID?", "model": "...", "credentialID?",
  "credentialLabel?", "credentialSource?"}]}` (`models`/quota fields appear
  when `include_models = true`; `quota` carries `remainingPercent?`,
  `remainingRequests?`, `reservePercent?` when `> 0`, and `limited?` from
  `QuotaPolicy::evaluate`; `providers[*].models` is scoped to the union of
  per-role allowlists only when every subagent role has an allowlist, and
  omits `allowedAgents` when all 7 subagent roles allow the model;
  `KeyHealthSelection` and `KeyHealthSessionSelection` live in
  `oc_tools::key_health`). Each key carries
  `credentialID?`, `label?`, `active`, `limited`, and — only when `limited` —
  `cooldownUntilMs`, `kind`, `failures`. The environment key has
  `source: "env"` and no `credentialID`; `credentialSource: "env"` marks the
  environment credential. Every optional field is omitted, never `null`. Key
  material is never present: the structs have no field for it, and
  `agentSelections`/`sessionSelections` carry only id/label/model metadata.
- A provider with at least one key is always listed, even when nothing is
  cooling, so the model can say "2 keys for opencode-go, both healthy". An
  unknown `provider` filter yields an empty `providers` array, not an error.
- Shipped harness visibility (`1a20e88`): `report_for_session` on
  `KeyHealthSource` (default delegates to `report`) resolves the live
  organizer/foreman session's selected model and pinned/active credential;
  `roster` entries for organizers/foremen additionally include `credentialID?`,
  `credentialLabel?`, `credentialSource?`. Tests
  `coordinator/harness_visibility.rs::key_health_and_roster_expose_organizer_foreman_model_and_active_credential`
  (asserts no `sk-test` leak) and `escape-tools/src/key_health/tests.rs`.
- Without a bound source the tool returns a typed `ToolError` (no fake success).

Landed built-ins: `code_intel` (struct `CodeMapTool`, legacy config/permission alias `code_map`), `read`, `write`, `edit`, `symbol_edit`, `patch`,
`glob`, `grep`, `shell`, `todowrite`, `webfetch`, `websearch`, `key_health`. Exact
schemas/limits/error strings per `docs/12-tools.md`; tests cover edit
three-tier matching, CRLF, atomic symbol editing, patch grammar, glob/grep
limits, shell timeout/kill, webfetch SSRF guards, pipe-aware search-deny exemptions (`permissions.rs`), `code_intel` (`recommend`, `git`, `overview(tree)` fix, AI hints). No `expectation` injection
here; the runtime adds it. Hosts may attach a semantic oracle
(`oc_tools::code_map::SemanticPrecisionOracle`) and an
`oc_runtime::EditDiagnosticsHook` (implemented over `LspSupervisor` in
`escape-server::data::lsp_tools`) for post-edit radar and `lsp`/`hybrid` precision
resolution.

### Added Wire & Runtime Contracts (Rework)
- **`oc_types::SessionRetryScheduled`**: matches `types.ts` `session.retry.scheduled` (`sessionID`, `assistantMessageID`, `attempt`, `at`, `error`); emitted alongside `SessionStatusUpdated { status: SessionStatus::Retry { .. } }` when recoverable `503`/`429`/transport failures schedule an `escape-jobs` `JobKind::Prompt` retry (cancelled immediately on user Stop or immediate prompt).
- **`oc_observer::GoalSnapshot`**: extended additively (`#[serde(default)]`) with `jobs: Vec<GoalJobSummary>` and `unverified_mutations: Vec<String>` so `check_goal` & `apply_goal` verify real `escape-jobs` / tree verification state before allowing `GoalStatus::Done`.
- **`oc_runtime::Runtime`**: exposes tree-wide mutation/verification tracking (`record_tree_mutation`, `record_tree_verification`, `tree_unverified_files`), `is_tree_busy`, `active_tree_retry`, `reopen_goal_for_prompt`, `schedule_boot_recovery_resumes` (bounded by crash-loop cap and `idle_reason != "user"`), and coordinator peer-reply deduplication in `subagent::wait`.
- **`GET /api/experimental/subagent/tree`**: additively enriches node/tree JSON with `busy`, `retry?`, `waitingUser?`, and `jobs?` when active (omitting unset optional keys).

Note the `&str` return type is deliberate: dynamic tool names (MCP) need to be
backed by an owned `String`. Do not change it back to `&'static str`.

## Module layout (oversized-file split)

The public paths above are unchanged. Former single-file modules are now
facades (`foo/mod.rs`, or `foo.rs` beside `foo/`) that re-export the same names
explicitly — no `pub use x::*`. Shared types stay in the facade; helpers called
across sibling modules are `pub(super)`.

| Crate | Facade → submodules |
|---|---|
| `escape-types` | `payload` → `lifecycle, compaction, meta, message, trace, step` |
| `escape-runtime` | `turn` → `types, assistant, budget, stats, session, stream, finalize, tools, permissions, compaction, pressure, repetition, stall, verify, run, settle`; `turn/tools` → `run, outcome, spill`; `subagent` → `settings, state, tree, protocol, wait, spawn, talk, roster, write, digest`; `subagent/spawn` → `continue_child, partition, prepare`; `observer` → `advice, repair, host, tick, repair_worker, strips`; `lane` → `runner, output, shell_tool, tool`; `prompt` → `sources, transcript, model, tests`; `skill` → `activate, write, lint, util, tests`; `runtime` → `traits, actor, interrupt, state` |
| `escape-server` | `data/model` → `availability, discovery, refresh`; `data/antigravity_acp` → `handlers, pool`; `data/session_ext` → `common, fork, revert, context, diff, view, forms, saved_permissions, export, import, stats, skill, instructions`; `data/session` → `bodies, crud, select, run, prompt/{mod,command,slash}, wait, events, flags`; `data/integration` → `bodies, command, connect, credential, errors, registry, view`; `permission` → `state, rules, tests`; `observer_host` → `model, notifier, tests`; `data/shells` → `util, selection, http, persistent, manager/{output,process}`; `data/worktree` → `git, paths, plan, http`; `data/vcs` → `git, refs, status, diff, http`; shared `data/git.rs`; `data/antigravity.rs`, `data/quotas.rs`; `router.rs` |
| `escape-llm` | `catalog` → `types, resolved, snapshot, overlay, resolve, reference, cost, source, convert, v1, variants, util, time, tests`; `catalog/discovery` → `fetch, parsers, tests`; `catalog/refresh` → `providers, frontier, openrouter, tests, tests_feeds`; `quota` → `headers, time, types, util, probes/{mod,openrouter,deepseek,minimax,moonshot,opencode_go,siliconflow,zai}` |
| `escape-config` | `normalize` → `ctx, keys, root, copy, permissions, policies, model, agents, commands, resources, skills, compaction, mcp, providers, experimental`; `service` → `agents, commands, ctor, misc, skills`; `jsonc.rs`, `merge.rs` |
| `escape-store` | `schedule` → `when, ends, model, row, repo, zone, cron` |
| `escape-plugin` | `sidecar` → `config, status, process, inner, dispatch, register, error` |
| `escape-mcp` | `client` → `types, handler, session, request, catalog, accessors, handshake`; `tool` → `mapping, tests` |
| `escape-lsp` | `client` → `types, spawn, accessors, handshake, request, sync, diagnostics, lifecycle, dispatch, io, json` |
| `escape-observer` | `registry` → `strip, caps, store` |
| `escape-cli` | `cli, serve, schedule, lane, paths, auth, net, scribe, service, run`; `bootstrap` → `catalog, tests`; `antigravity_cmd` → `acp, auth, pool, quota, format, chat`; `run` → `host, stream, permission, status` |
| `escape-antigravity` | `accounts, auth, config, constants, error, fingerprint, gateway, oauth, oauth_server, project, quota, rotation, schema, search, service, signature_cache, storage, stream, thinking, token, version`; `acp/archive` → `tar, zip, tests`; `acp/edit_location` → `diff, tests`; `acp/install` → `channel, proxy, storage, tests`; `acp/manager` → `types, handler, auth_ops, session_ops, attachments`; `acp/normalize` → `payload, interaction, tests`; `acp/outcome` → `parse, tests`; `acp/profile` → `mcp_links, oauth, tests`; `acp/protocol` → `rpc, capabilities, session_types, updates, tests`; `acp/session` → `connection`; `models` → `builtin, discovery, overlay`; `service` → `accounts, oauth, quotas, rotation, sync, token, types`; `gateway` → `pool, single, stream, validation`; `transform` → `request, gemini, claude, cross_model, model_resolver` |
| `escape-tools` | `code_map` → `files, graph_ops, map, native_index, outline, parsers, precision, radar, ripwire, ripwire_mcp`; `code_map/native_index` → `index, parse, ops_map, ops_symbol, ops_graph, ops_affected, ops_deep, pack, quality`; `code_map/graph_ops` → `mcp, exec_query, exec_deep, exec_batch`; `code_map/ripwire_mcp` → `pool, daemon, wire`; `symbol_edit` → `file, resolve, native, ripwire` |

Rules for future splits: move item bodies byte-identically; keep serde shapes,
route tables, error tags and publish ordering untouched; keep `#[allow]`
attributes attached; run the crate gate after each split.

## Fireworks AI / Nexus Integration

Landed surfaces for direct Fireworks AI / Nexus Auto and compatible LLM gateways (no client-side model fallback; `auto` routes server-side):

- **`escape_llm::fireworks`** (re-exported from `escape-llm`):
  - Constants: `FIREWORKS_PROVIDER_ID`, `FIREWORKS_AUTO_MODEL_ID`, `FIREWORKS_API_BASE`, `FIREWORKS_US_API_BASE`, `FIREWORKS_INFERENCE_BASE`, `FIREWORKS_US_INFERENCE_BASE`, `MAX_SIGNALS_BATCH` (`100`).
  - Routing/header helpers: `is_fireworks_route(provider_id, base_url)` (strict `fireworks.ai` / `*.fireworks.ai` host check), `resolve_fireworks_base_url(base_url, settings)` (`region: "us"` rewrites `api.fireworks.ai` → `us.api.fireworks.ai`), `fireworks_control_base_url(base_url)`, `sanitize_header_value(value)` (rejects empty, `> 256` chars, or control chars), `extract_routing_meta(headers)` (priority: `x-firerouter-served-model` > `llm_provider-x-firerouter-served-model`; `x-firerouter-trace-id` > `llm_provider-x-firerouter-trace-id`), `FireworksRoutingMeta`.
  - Signals API client: `SignalValue` (`Bool(bool)` | `Int(i64)` | `Double(f64)`, finite check), `FireworksSignal` (`session_id?`, `trace_id?`, `external_event_id`, `signal_name`, `value`), `verify_account_id(http, api_base, api_key)` (`GET /verifyApiKey`, strips `accounts/` from `x-fireworks-account-id`), `send_signals(http, api_base, api_key, account_id, signals)` (`POST /v1/accounts/{account_id}/signals:batch`, atomic `1..=100`).
- **Built-in catalog overlay** (`escape-llm/src/registry/builtins`): `apply_fireworks_builtin` adds `fireworks-ai/auto` ("Nexus Auto", `low`/`medium`/`high`/`xhigh` effort variants) when absent without overwriting snapshot or cached models.
- **Wire & event extensions** (`escape-llm`):
  - `Usage.cost_details: Option<serde_json::Map<String, Value>>` (omitted when absent) parsed alongside finite `usage.cost` across OpenAI Chat, OpenAI Responses, and Anthropic Messages decoders.
  - `LlmEvent::ResponseMeta { served_model: Option<String>, trace_id: Option<String> }` emitted from response headers (and body `model` fallback on Fireworks/`auto` routes when header omitted).
  - Fireworks Anthropic Messages requests use `/v1/messages` when `base_url` ends at `/inference`, and authenticate with `Authorization: Bearer` (unless `X-Fireworks-Api-Key` is already supplied).
  - Session headers: `x-fireworks-session-id` + `x-session-affinity` on Fireworks routes and `fireworksGateway: true`; `x-session-affinity` on `sendSessionAffinityHeaders: true`.
  - Error classification: `"model id not found"` → `FailureKind::ModelUnavailable`; `"no_credential"` → `FailureKind::InvalidRequest` (stops fruitless key rotation).
- **Runtime** (`escape-runtime`):
  - `AssistantState` persists optional `servedModel`, `traceId`, and `costDetails` under `native.routing` (omitting `native` completely when empty); `SessionStepEnded` / `SessionStepFailed` carry `native` and `gen_ai.chat.completed` logs payload-free `gen_ai.response.model` / `fireworks.trace_id` when present.
  - Opt-in BYOK closed-model key forwarding: `providers.<id>.settings.forwardProviderKeys` (`true` for `anthropic` + `openai`, or string array subset) injects `x-anthropic-api-key` / `x-openai-api-key` on Fireworks or `fireworksGateway: true` requests from active stored credentials or env vars without modifying config or logging secrets. Explicit request headers always win.
- **Store & server** (`escape-store`, `escape-server`):
  - `Store::served_model_usage(since_ms)` / `ServedModelUsageRow` aggregates `$.native.routing.servedModel` alongside `$.model.id` (`model_group`) with no schema migration; surfaced as optional `servedModels` on `GET /api/experimental/usage/models`.
  - `escape_server::data::fireworks`: `GET /api/provider/fireworks/account`, `POST /api/provider/fireworks/signals`, and `FireworksAccountCache` on `AppState`.
- **Intentionally out of scope**: hosting LiteLLM Proxy or other gateway servers, Nexus CLI wrappers, Fireworks web dashboard/Savings API (`Query Usage Savings`), Signals read-back, and client-side model fallback.

## Cooldown, Progress-Aware Subagent Timeouts & Continuation Guards

- **`LlmError::AllCooling { provider, kind, retry_after_ms }`** (`escape-llm`, `escape-runtime`):
  - Emitted when all configured credentials for a provider are in in-memory cooldown, eliminating the doubled `provider failure (quota): provider failure (quota):` prefix.
  - Mapped to `StructuredError { kind: "CooldownError", retry_after_ms: Some(..) }` in `escape-runtime/src/runtime/traits.rs`.
  - Auto-retried via durable `escape-jobs` prompt retry within `MAX_AUTO_RETRY_AFTER_MS` (`600_000` ms, `+1_000` ms buffer for `CooldownError`), keeping permanent billing/quota 429s non-retryable.
  - Transient routed stream failures (`"routed stream failed"`, `"stream failed"`, `"upstream stream"`, `"upstream error"`, `"upstream request failed"`) classify as `FailureKind::Transport` and qualify for recoverable retry; `TRANSPORT_RETRY_BASE_MS` is `1_200` ms.
- **Progress-aware subagent timeout** (`escape-runtime/src/runtime/liveness.rs`, `subagent/wait/`):
  - `last_progress` monotonic timestamps update in `note_progress_from` (and propagate to ancestors) even when no observer host is attached; stream-open records progress immediately.
  - `wait_child` treats `timeout` on minute-scale budgets (`>= 60s`) as a sliding inactivity lease with a `max(6x, 4h)` wall ceiling (strict deadlines preserved for `< 60s` tests), zero idle accumulation while `retrying || restarting`, and a single 80%-idle `[Checkpoint Notice]` steer asking the child to save state to `scope="tree"`.
  - Timeout failure reports retain `"timed out after <N>s"` and append `kind` (`inactivity` | `wall_cap`), `elapsed`, `idle`, and the `subagent(sessionID="...")` resume hint.
- **Duplicate/retry spawn guard & continuation metadata** (`escape-runtime/src/subagent/`):
  - `subagent` tool schema makes `description` optional (`"required": ["prompt"]`) and adds `force_new: bool` (default `false`).
  - `check_duplicate_retry_spawn` blocks redundant fresh spawns that look like `(retry)`/`resend`/`yeniden ilet` duplicates of an existing child with an actionable error pointing to `subagent(sessionID=...)` or `digest`, bypassable with `force_new: true`.
  - Non-archived idle roster entries and failure/delivery envelopes include `resumable: true` and resume hints; `roster` surfaces `lastError` for both `failed` and `interrupted` children.

## Session Handoff (`/handoff`)

- **`POST /api/session/{sid}/handoff`** (`escape-server/src/data/session_ext/handoff.rs`):
  - Body: `{ level?: "low" | "mid" | "max", note?: string, model?: ModelRef, title?: string, copyExistingBoxes?: bool }` (`level` defaults to `"mid"`, `copyExistingBoxes` defaults to `true`; invalid level or empty source session returns `400 BadRequestError`).
  - Calls **`Runtime::summarize_for_handoff(&session_id, level, note, model_override)`** (`escape-runtime/src/turn/compaction/handoff.rs`) which summarizes strictly using the chat's exact model, thinking `variant`, and active credential (no fallback chain walk, no tools built, `tool_choice` omitted when tools are empty, no compaction deltas or mutations on the source session). Supports both direct LLM providers and ACP/Antigravity harness hooks.
  - Hybrid context-box architecture: `low` produces a compact inline checkpoint; `mid` emits a concise core summary plus 2–3 structured `tree` context boxes; `max` emits an executive handover plus 5–6 modular `tree` context boxes (`handoff-state`, `handoff-architecture`, `handoff-files`, `handoff-errors`, `handoff-verification`, `handoff-next-steps`). XML `<handoff-summary>`/`<box>` tags are parsed strictly with key sanitization (`[a-z0-9._-]{1,64}`) and deduplication; plain Markdown falls back deterministically to `## ` section splitting.
  - Creates a fresh top-level session (`parentID` absent) copying `agent`, `permissions`, `model` (including `variant`), and `metadata` (preserving `flags`, stripping `acpSessionID`/`subagent`/`coordinatorID`/`peerID`, recording `metadata.handoff.{fromSessionID, level, sourceTitle?, created}`).
  - Persists generated boxes (`origin: "generated"`) and, when `copyExistingBoxes` is true, non-colliding unexpired `tree`/`session` boxes from the source tree (`origin: "carried"`) into the new session's **`tree` scope** (leaving unrelated chats' `project` scope untouched). Store secret guards are honored; rejected boxes are recorded under `skippedBoxes`.
  - Seeds one completed `compaction` message (`trigger: "manual"`, `reason: "manual"`, mapped `level`: `low`→`deep`, `mid`→`standard`, `max`→`light`, `metadata.handoff`) containing the concise core handover plus a `box_read(key="...", scope="tree")` manifest; renders visible in the UI (`ui/app/packages/session-ui/src/timeline/detail.ts`).
  - Publishes durable `SessionCreated` and returns `{ data: { session, handoff: { fromSessionID, level, model, messageID, copyExistingBoxes, boxes, skippedBoxes? } } }`.
- **UI**: `/handoff [low|mid|max]` registered in `use-session-commands.tsx` opening `DialogHandoff` (`handoff-dialog.tsx`), styled alongside `Çalışma Bayrakları`. `SubagentTreePanel` also splits `interrupted` into its own status badge and filter pill.
- **Reasoning-effort downgrade (`escape-llm`)**: `LlmClient::send_with_effort_fallback` retries once on the exact same model and credential with `thinking_cap: Some("high")` when a provider rejects `"max"` or `"xhigh"` with HTTP `400`/`422` (or `InvalidRequest`) naming an unsupported reasoning/effort parameter. Unrelated `400` errors never trigger a retry. Built-in `opendesign` starter models (`deepseek-v4.1-flash-1214`, `deepseek-v4.1-flash`) expose `["low", "medium", "high", "max"]`; when the upstream rejects `max`, the client falls back once to `high` on the same model and credential.

## Self-Update, Auto-Update & Verbatim Exact Resume (`docs/36-self-update.md`)

- **`escape-config`**: `UpdatesConfig`, `UpdateChannel` (`stable` | `prerelease`), `UpdateApplyPolicy` (`idle_or_checkpoint` | `idle_only` | `notify_only`) + `updates.*` schema fields (hot-reloadable via `ConfigService`).
- **`escape-store`**: `Store::user_version()`, `Store::backup_into(&Path)` (`VACUUM INTO`), `peek_user_version(&Path)`, and `Store::delete_terminal_jobs_older_than(i64)` (24h retention in `escape-cli` bootstrap).
- **`escape-runtime`**:
  - `PermissionHandler::is_waiting_permission(&str) -> bool` (default `false`); `wait_child` freezes `effective_idle` while waiting on human permission approval; `timeout_failure` reports `wall_cap after <elapsed>s`.
  - ACP stream/tool events and compaction stream/harness deltas call `note_progress_from`.
  - `turn/stream/step.rs` keeps eagerly spawned healthy children alive across transient parent stream errors/EOF; `turn/compaction/keep.rs` excludes peer and active/retrying/waiting-permission children from temporary box expiry.
  - `partition.rs` applies `effective_child_timeout`; `deploy/health.rs` uses exponential backoff (`250ms..5s`); `recover/mission.rs` claims delivery after `enqueue` succeeds and exempts `idle_reason == "update"`; `recover/child.rs` reports `update` interruptions as `"cancelled"`; `reliability/goal.rs` exempts `update` from crash-loop cap and emits `goal.updated`; `automation/shell.rs` reattaches in-flight shell automations on boot.
  - `Runtime::pause_admission_for_update`, `resume_admission_after_update`, `is_update_draining`, `is_idle_for_update`, `wait_for_update_drain`, `snapshot_for_update`, `mark_sessions_updating`, `resume_from_update_snapshot`, `is_idempotent_command`.
- **`escape-server`**:
  - `PermissionBroker::{snapshot_pending, restore_pending, clear_for_update, is_restored}` + `PendingPermissionSnapshot`; replying to a restored ask enqueues a synthetic `<permission-reply>` note and wakes the session.
  - `UpdateController` trait on `AppState` (`with_update_controller`), routes `/api/update/{status,check,apply,rollback,unquarantine}`, SSE `update.{available,phase,completed,rolled_back,failed}`.
  - `data/job_deploy.rs` stops silently falling back from an invalid `session_dir` manifest to `state.directory()`.
- **`escape-cli`**:
  - `net::bind_exact_with_retry` (`300 × 50ms`), `service::watch` retry on transient read glitch, `mcp_server/bridge.rs` timeout raised `600s → 1200s`, `RestartCoordinator::request_update_restart`.
  - `src/update/` (`github`, `download` with idle-chunk timeout + `Range` resume, `swap` reusing `escape_antigravity::acp::archive`, `watchdog`, `state`, `mod`), CLI `escape-agent update {status,check,apply,rollback,unquarantine}` and hidden `escape-agent update-watchdog --state <path>`.
- **UI**: `SettingsAbout` renders live update status, Check/Apply/Rollback actions, and quarantine list.

## v0.11.0 — Fast Tools, `k3.2-flash`, `ripwire` Auto-Install, Goose & OhMyRust Hardening

- **`escape-types`**:
  - `VerifyStatus::Degraded` (`"degraded"`) — never treated as `Passed`.
  - `VerificationReceipt` (`gitHead?`, `rustcVersion?`, `cargoLockHash?`, `verifiedSteps?`, `failedSteps?`, `degradedSteps?`, `skippedSteps?`, `waivedCount`, `allowAttrCount`, `tainted`, `taintReasons?`) with `refresh_taint()` and `regressions_from(&head) -> Vec<String>`.
- **`escape-llm`**:
  - Built-in `opendesign` starter models now include **`k3.2-flash`** (`Kimi K3.2 Flash`, family `"kimi"`, `1_048_576` context, `65_536` output, `text`/`image`/`video`, `$0.30/$1.20/$0.006` cache read, always-on effort `["low", "high", "max"]`). `is_kimi_k3_family` matches `kimi-k3`, `k3.2`, `k3-2` with token boundaries in `registry/inference.rs` and `catalog/variants/providers_openai.rs`. `discovery/parsers.rs` accepts `chat|decision|image|reasoning|coding|model` while filtering non-chat media/embedding/rerank rows.
  - Root exports: `redact_url`, `redact_urls`, `is_permanent_thinking_error`, `parse_openrouter_retry_after_ms`, `CACHE_LOOKBACK_BLOCKS`, `CacheMode`, `CacheSemantics`.
  - Protocol hardening: `temperature` omitted only when `capabilities.temperature == Some(false)`; OpenAI-chat defaults `tool_choice: "auto"` when tools are non-empty and unset; permanent 4xx thinking markers short-circuit retries; single downgrade retry on `"reasoning is mandatory"` (`effort: "low"`) and encrypted-reasoning strip retry; RFC 850/asctime `Retry-After` + OpenRouter `error.metadata.retry_after_seconds`; 128-char `request-id` cap; `32 MiB` catalog / `16 MiB` JSON response caps.
- **`escape-mcp`**:
  - Re-exports `TaggedContract`, `has_unicode_tags`, `strip_unicode_tags`, `sanitize_tool_definition`, `sanitize_tool_definitions`, `collapse_const_unions`, `normalize_input_schema` (wired into `refresh_tools` and `push_text` to block/strip `U+E0000..=U+E007F` and collapse `schemars` `oneOf`/`anyOf` string-const unions).
- **`escape-tools`**:
  - New shared safe module `escape_tools::archive` (pure-Rust `.tar.gz`/`.zip`, zero `unsafe`, mandatory `ExpectedDigest::{Sha256,Sha512}`, symlink/hardlink/zip-slip/ZIP64 rejection; `escape-antigravity::acp::archive` delegates to it).
  - `code_intel` (`code_map`): removed `native_index/` (10 files) and native fallback paths (`pattern.rs`, `recall.rs`, `execute_references_native`, `verify_native_fallback`, `native_markdown_mentions`, `native_partition_task`); `ripwire` is required. Exports `RIPWIRE_AUTO_INSTALL_ENV`, `RIPWIRE_RELEASE_BASE_ENV`, `RIPWIRE_PINNED_VERSION` (`"v0.7.2"`), `RIPWIRE_GITHUB_REPO` (`"redhat-et/ripwire"`), `MAX_RIPWIRE_ARCHIVE_BYTES`, `RipwireInstallError`, `auto_install_enabled()`, `managed_ripwire_path()`, `ensure_ripwire_installed(cancel)`, `install_ripwire_from_base(...)`; `RIPWIRE_INSTALL_CMD` targets `scripts/install.sh` with `RIPWIRE_REPO=redhat-et/ripwire`. `radar::partition_task` handles `ripwire 0.6.8` core-only `<ctx-partitions partitions="0">` envelopes cleanly; `collect_post_edit_radar` returns default empty when `ripwire` is absent without downloading.
  - `escape_tools::glob::{GlobSortBy, FindOptions, FindResult, find_entries_parallel}`; `grep` adds optional `hidden`/`max_filesize` with parallel `build_parallel()` + reused `Searcher` + `CancellationToken`; streaming paged `read` (`>10 MiB`), cloud-placeholder skip, `1 MiB + 3` procfs cap; `similar` multi-hunk unified `diff`; `shell::CaptureBuffer` (`MIN_CAPTURE_LIMIT_BYTES`, `MAX_SEGMENT_BYTES`, `RECORD_OVERHEAD_BYTES`, `OUTPUT_PREVIEW_BYTES`, `OUTPUT_SLOTS = 8`, `0o700`, `500ms` drain, `cmd.exe` newline guard); `edit` 20-line no-match preview; `webfetch::BodyBuffer::with_limit` (linear CI scan); `websearch::MAX_SEARCH_BODY_BYTES` (`1 MiB`).
- **`escape-runtime`**:
  - Rejects `FinishReason::Length` compaction summaries (`CompactionOutcome::Truncated`, preserving billing `usage` without overwriting transcript); owner-only `0o600`/`0o700` atomic `tempfile::Builder` spill files; bounded thinking-only/empty-response recovery (`MAX_RETRIES = 2`); middle-out tool-response shedding (`[0, 10, 20, 50, 100]%`) + `StructuredSummary`/`FileActivity`/`format_summary_or_raw` (keeping `<mission-state>` authoritative); `capability::egress` (`EgressDirection`, `EgressDestination`, `EgressReport`, `detect_egress_direction`, `extract_egress_destinations`, `inspect_tool_egress`) + `audit::egress_audit_warning`.
  - `PluginHookSink` (`MAX_STOP_HOOK_BLOCKS = 8`, `ToolHookEvent`, `ToolHookOutcome`, `ToolHookDecision`, `StopHookDecision`, `Runtime::{with_plugin_hooks,set_plugin_hooks,plugin_hooks}`); `Runtime::record_tree_verification_status`; `mission::anti_cheat` (`ClearanceEvidence`, `ClearanceCheck`, `verify_clearance`, `file_sha256_hex`, `verify_unchanged_hashes`, `case_id_hash`).
- **`escape-antigravity`**:
  - `acp/archive` delegates to `escape_tools::archive`; `RequestPermissionParams::allow_option()` prefers `allow_once` over `allow_always`; dropped `ActiveTurnGuard` and `request_permission`/`elicit` futures cancel pending oneshots cleanly.
- **`escape-server`**:
  - `data::plugin::PluginRegistryHookSink` bridges `escape-plugin` hooks into `escape-runtime`; `POST /api/experimental/session/import` strips foreign routing (`acpSessionID`, `subagent`, `coordinatorID`, `peerID`) and pending approval/form/live markers; `GET /api/fs/find` uses parallel bounded top-K `BinaryHeap` with secret-path filtering; `POST /api/integration/{id}/connect/key` and `POST /api/credential/{id}/activate` trigger debounced non-blocking background model discovery; `turn_hook::permissions::decide_acp_permission` prefers `allow_once` over `allow_always`.
- **`escape-cli`**:
  - `escape-agent config check [--file <path>]` (exit `0`/`1` via `ExitCode`); `escape-agent doctor [-C <dir>] [--json]` (3-source `RUSTC_WRAPPER` conflict check, config + `.escape-agent/workspace.json` strict check, exit `0`/`2`); `escape-agent clean [--analyze] [-C <dir>] [--top N] [--json]` (read-only `target/` breakdown + stale `Cargo.lock` `.d` detector); `escape-agent timings [--diff <base> <head> --max-regression-pct <pct> | --record <file> | --trend] [--json]` (exact integer-tenths check, exit `0`/`2`).
  - Background catalog refresh runs provider discovery every `30 min` (`PROVIDER_DISCOVERY_INTERVAL`) even on `304`; post-boot `spawn_ripwire_preinstall` runs off the startup critical path after 5 s when `auto_install_enabled()` and `ripwire` is absent.
- **Repo hygiene**: `clippy.toml` (`allow-*-in-tests = true`, `too-many-lines-threshold = 200`), `deny.toml` (`cargo-deny` v2), `justfile` (incl. `clippy-strict` enforcing `-D clippy::unwrap_used` across `--lib --bins`), `[profile.dev.package."*"] debug = false`, workspace clippy lints `dbg_macro = "deny"`, `todo = "deny"` (`unsafe_code = "forbid"` and `assert_is_empty = "allow"` preserved).

## Multi-Agent, Model Control, Tool Hardening & Observer Rework

- **`escape-tools`**:
  - `code_intel` / `ripwire`: adds `RIPWIRE_COLD_TIMEOUT_ENV` (`ESCAPE_RIPWIRE_COLD_TIMEOUT_MS`, default `120_000` ms) alongside warm `ESCAPE_RIPWIRE_TIMEOUT_MS` (`30_000` ms); bounded MCP daemon lock wait (does not charge RPC deadline or tear down warm daemons); `discover_asset_bundle_excludes(root)` auto-excludes generated `.js`/`.map` bundles; `pack_task` adds single-flight `Notify` deduplication, prompt condensation, and CLI fallback on `CliOnly`/`Io`.
  - `key_health`: adds `KeyHealthQuery { provider, include_models, query, curated_only }`, `KeyHealthCurrentSession`, `KeyHealthProviderModelStats`, `KeyHealthSubagentModelOverrides`, and defaulted `KeyHealthSource::report_for_session_with_query`; blank `provider: ""` normalizes to `None`; non-empty `query` implies `include_models: true`.
  - `grep` / `glob` skip `.escape-agent/tool-output` and `.opencode/tool-output` unless searched directly; strict-schema empty-string/zero resilience added across `read`, `glob`, `grep`, `webfetch`, `websearch`, `shell`, `code_intel`, `symbol_edit`, `lsp`, and `google_search`.
- **`escape-subagents` & `escape-config`**:
  - `SessionNode` carries `coordinator_id`, `peer_id`, and `group`; `TreeLookup` adds defaulted `coordinator_id()` & `role()`; `in_coordinator_scope` enforces strict multi-organizer isolation and managed sub-coordinator scoping; `peer_grant_matches` supports `group:<name>`; `Policy::can_message_with_kind` permits asymmetric `kind == "answer"` replies back to a granting peer while keeping unsolicited `note` denied.
  - `organizer` builtin permission profile adds `"automation": "deny"`; `PROMPT_ENGINEER` / `PROMPT_ORGANIZER` document `subagent_model`, `key_health(query=...)`, `digest(raw=true)`, `session_write(interrupt=true)`, and `group:<name>`.
- **`escape-runtime`**:
  - Centralized schema-guided tool input repair (`turn/tools/repair.rs`, max depth 6) neutralizes strict/grammar-decoder all-keys filler payloads (including Fireworks `subagent` `partitions: 2, partition_index: 0, partition_count: 2` on `sessionID` continuation and fresh spawns, `role: "worker"` on coordinator spawns, and empty array elements `[""]`).
  - New `subagent_model` tool (`subagent/model_control.rs`, mapped to capability action `"subagent"`) switches existing subagents (idle or busy, with live mid-turn reload in `turn/session/refresh.rs` + `session.model.selected`) and manages durable `metadata.subagentModelOverrides` on the root session; `models.restrict_coordinators` defaults to `false` so `key_health` and coordinator spawns expose all connected non-hidden models (ordered by favorites/chain, soft-capped at 30 unfiltered with `totalModels`/`truncated`).
  - `session_write` supports clean `interrupt: true` stop without `text` and preserves active `subagent` watchers on non-interrupting writes; `digest` adds `raw`, `offset`, `limit` fallback without a scribe model; `talk` returns `metadata.messageID` and renders `<peer id=... topic=... reply_to=... request_reply="true">`; workers may escalate to root when their `coordinatorID` session is terminal `failed`/`interrupted`; `[Session Identity]` appends to the system instruction prefix; `Expectation::derived` covers `glob`/`grep` (60s/75s), `code_intel` (45s/60s), edits (45s/60s), `webfetch` (120s/135s), `websearch` (60s/75s) and floors explicit `shell.timeout`/`job.timeout_ms`/`roster.wait_seconds`.
- **`escape-observer` & `escape-server` & `escape-cli`**:
  - `BudgetState` adds `target_exhausted`, `window_ms`, and `next_reset_ms` (`exhausted` is strictly root-only); `ObserverEngine` adds `note_ancestor_progress` (refreshes wait-class strips only), `resolved_model()`, `refresh_model()`, `reset_budget` (also clearing snooze/backoff/liveness ladder via `Runtime::clear_liveness_ladder_for`), canonical per-target budget keys, `Receipt::Stale` budget release, same-epoch `notify`/`steer` dedup, exponential overdue snooze backoff (`60..120s` → `240s`), `retrying`/`waiting_permission`/`GoalStatus::Blocked` stall exemptions, full ancestor `is_stopped_target` walk, `compact_context` exemption from prior-ladder gate, and `ObserverInput` `budget` / `ActiveStrip.{prior_repairs, last_repair_kind}` / `RecentStrip.state` fields.
  - `POST /api/experimental/observer/reset` resets root observer budget + per-root liveness ladder and emits `observer.reset` SSE; `observer.repaired` adds `"applied": true`; `observer.repair_failed` SSE is emitted on failed/refused repairs; `LlmObserverModel` supports hot-reload via `ConfigService`/`CatalogCell` (`config_sync.rs`), 25 s stream timeout, `TextEnd` empty-overwrite guard, and live `KeyPool` sharing via `build_for_state_with_key_pool`.
- **Web UI (`ui/app`)**:
  - Unified 36 px Agent Control Bar (`agent-panels.tsx`) with mutually-exclusive Subagents & Observer popovers (default closed), root-vs-target budget distinction + countdown + Check/Reset buttons, all 11 `RepairKind` badges, per-row Subagent Stop & 2-click Switch Model actions, `ResizeObserver` header height sync, and mobile segmented drawer.

### Messaging, Queue, Conveyor & Bridge Reliability Rework (2026-12-24)

- **`escape-store`**:
  - Migration `0025_store_perf_indexes`: adds `session_message_fts_map` (O(log N) FTS deletes without rebuilding the inverted index), `verification_created_id_idx`, and `job_state_queued_idx`.
  - `Store::release_delivery(idempotency_key)` removes a `mission_delivery` claim when the guarded side effect fails to enqueue.
  - `enqueue_steer` / `enqueue_materialized`: enforce `materializable(&new.kind)`, store `metadata.{inboxID, delivered:false}`, update FTS, and return `StoreError::Conflict` on cross-session `session_message.id` collisions. `cancel_inbox` / `project_inbox_cancelled` mark any undelivered materialized row `metadata.cancelled = true` (`mark_delivered_materialized` refuses cancelled rows). `update_inbox_payload` validates object JSON and calls `touch_session`.
  - `events_in_open_window` uses `BINARY`-indexable `[kind., kind/)` range bounds instead of `LIKE`. `slim_redundant_events(apply: false)` runs on `self.read`. `delete_terminal_jobs*` protect `Held` deps too and batch deletes.
- **`escape-jobs`**:
  - `JobEvents::updated_silent(&self, _job: &Job)` (default no-op) for silent persistence without duplicate terminal SSE/notifications.
  - `JobService::is_job_suppressed_for(id, session_id)` (backed by internal `suppressed_sessions`, preserving `owner_session` and wire shape), `JobService::jobs_for_sessions(session_ids, include_terminal)` (no global `TERMINAL_CAP = 50`), and `cancellation_token(id)` reading `entry.cancel` directly.
  - `suppress_notification*` and `set_metadata` follow `Merged` chains (32-hop cap) and emit `updated_silent` on terminal jobs. `split_job` rollback resets `dispatcher_started`. `merge_jobs` rejects scheduled jobs, defers token removal, and tracks quiet sources. Atomic `lane.active/limit/notify` replaces `Semaphore` swap in `update_lanes`. `finish` emits `changed` before pruning. `emit_prompt_due` awaits `persist_sync` before `prompt_due`. `unsubscribe` persists silently and shifts `notify_session_id`.
- **`escape-subagents`**:
  - Enforces `from_coord == to_coord` on sibling `allow_peers` messaging (including wildcard grants), preserving documented unowned-root-worker scope inside a top-level coordinator and asymmetric `kind="answer"` replies.
- **`escape-cli`**:
  - `<job-completed>`, `<job-restart-complete>`, and `prompt_due` (`runtime:*` and scheduled prompts) deliver as `kind: "synthetic"` with `Delivery::Steer` and structured metadata (`source`, `jobID`, ...), using the session's `/location/directory`.
  - `completion_suppressed_for_target` waits cleanly while `WaitStatus::Foreground` is held (2s grace if wait disappears) and re-checks `is_job_suppressed_for` / `notify_on_finish` immediately before `enqueue`.
  - `BusJobEvents` serializes `changed`/`updated_silent`/`persist_sync` strictly FIFO and deduplicates terminal notifications.
  - `stream_turn` seeds `cursor` from `latest_event_seq`, filters `permission.asked` by session, clears `deadline` on catch-up; `wait_compaction` requires matching `inboxID` and paginates. Update/watchdog: portable Unix `pid_alive`, no DB overwrite while server PID alive, HTTP 416 reset, pipe draining on `--version`, `resume_and_wake_after_update().await`.
- **`escape-runtime`**:
  - `transcript.rs` skips `metadata.delivered == false` and `metadata.cancelled == true`, escapes peer XML attrs/breakouts, aligns `compaction/keep.rs` with `!summary.trim().is_empty()`.
  - `actor.rs` adds bounded backoff/quarantine on persistent pre-promotion `drain()` failures and notifies `roster_wake` after `finalize_actor_failure`.
  - `Runtime::cancel_job_with_retry_cleanup`, `Runtime::wake_pending_sessions`, `Runtime::resume_and_wake_after_update`. `is_idle_for_update()` checks `running` flags rather than `!actors.is_empty()`. `update_resume` wakes resumed sessions and checks `session_inbox` idempotency. `interrupt` clears watchers owned by stopped parents.
  - `has_pending_retry` keeps `PendingRetry` alive across a 15s `JobKind::Prompt` dispatch grace. `settle` checks `cancel` before scheduling retry. `collect_tree_goal_linkage` uses `jobs_for_sessions` and scopes clears by command family/package so `fmt`-only passes cannot clear test failures.
  - Observer fallback `notify` uses `Delivery::Steer` + `notify_local`; `has_pending_deliverable` excludes `metadata.observer == true`; `requeue_job` preserves `notify_on_finish`/`metadata`/`depends_on`; `apply_restart_subagent` reads `latest_wave_prompt`.
  - `talk` never replaces active non-talk `subagent` watchers; `has_peer_reply_since` checks `since_ms` on inbox and `reply_to`; sibling talk timeout never kills the peer; correlated foreman `answer` and topic-optional coordinator `answer` replies permitted; `job queue/schedule` enforce `team_coord` + `can_message`; `job notify` adds `team_coord`, `SiblingBudget`, `messageID`, and `subagent.peer.message`; `read_compact_tail` reads only tail bytes; `async_pipeline` claims `mission_delivery` before enqueue with `release_delivery` rollback; `automation` claims `run_count` before side effects, tracks `runningJobID`, uses `Delivery::Steer` + `synthetic`; `mcp_bridge` settles observer strips on `Drop`.
- **`escape-server`**:
  - `PermissionBroker::reply_async` eliminates the 25ms sleep race and awaits durable enqueue + `session.inbox.enqueued` + `notify` (including drained `Reject`/`Always` siblings); `PendingGuard::drop` emits `permission.replied` reject; `rules::persist()` tracks `in_flight` rules atomically.
  - `DELETE /api/session/:sid` deletes before publishing `session.deleted`; `POST /api/job/{id}/cancel` calls `cancel_job_with_retry_cleanup`; `skill`/`subagent` cancel retry and deliver `Steer`; `compaction` coalesce emits `session.inbox.delivery.changed`; `form.cancelled` emits `message`; `boxes` filters `expected_revision > 0`.
  - `/api/event` and `/log` emit `server.lagged` (`data.lagged`) before closing on overflow; `location.directory` populated on `mcp.status.changed`, `lsp.*`, `antigravity.acp.*`, `models-dev.refreshed`, observer, and persistent PTY events. ACP turn hook tracks `PermissionRequested` tasks in a `JoinSet` and cancels cleanly on lag.
- **`escape-antigravity`, `escape-lsp`, `escape-pty`, `escape-mcp`, `escape-plugin`**:
  - ACP: `EVENT_BUS_CAPACITY = 4096`, lag re-emits pending snapshots, public `pending_permissions`/`pending_questions`/`reemit_pending`, refcounted `active_turn_sessions`, per-session `SessionActivitySlot`, `wait_for_session_idle`, `runtime_respawned` notices.
  - LSP: bounded non-blocking `response_writer_loop`, `CANCEL_WRITE_TIMEOUT`, RAII `BudgetLease`, single-owner spawn/backoff, `generation` reload cancellation, per-file wrap-safe `diag_seq`, shutdown-guarded debounce, `open_files` after `didOpen` success.
  - PTY: `Weak<Terminal>` writer thread + `writer_tx` close on `mark_exited`, `READER_DRAIN_GRACE`, `master -> size` lock order, `WRITER_QUEUE_MAX_BYTES = 4 MiB`, `EVENT_CAPACITY = 4096`.
  - MCP: bounded stdio close/cancel/response sends & inbound concurrency, `spawn_blocking` `kill_tree`, serialized `reconnect`/`shutdown` with atomic `generation` commit, refresh-before-emit serialized catalogs, HTTP GET SSE EOF reconnect + `closed_rx` + non-blocking dispatch + monotonic `last_event_id`.
  - Plugin: bounded `OUTBOUND_QUEUE_CAPACITY = 256` + `MAX_FRAME_BYTES`, `MAX_CONCURRENT_CALLBACKS = 32`, single `plugin.shutdown` + grace wait before `spawn_blocking` `kill_tree`, checked `request_frame`.
- **Web UI (`ui/app`)**:
  - Deep **Eş Mesajlar** (`SessionPeerDrawer`) rework: `Eş` / `İşler` / `Sistem` / `Tümü` filter tabs (default excludes `<job-completed>` noise), reusable `StructuredEventCard` for both new `synthetic` and legacy `user` `<job-completed>`/`<job-restart-complete>`/`<subagent>`/`observer`/`runtime:*` rows, rich `peer` badges/status pills (`queued`/`steering`/`delivered`/`cancelled`/`failed`), optimistic `local:` dedup without false `unread`.
  - Client/SSE/composer fixes: `mcp.status.changed` before `!event.location`, `stopRequests` cleared on retry/status, reconnect resync for `retry`/`permission`/`form`/jobs, `pending.sync` `consumedInbox` safety, `removeSession` cleanup, `compaction.ended/.failed` `removePending`/`inputID`, index-based `session.revert.committed`, `antigravity.acp.turn_failed` reading `data.failure.message`, `job.deploy.phase` scoping, cancelled peer excluded as turn opener, no queued user prompt duplication on queued synthetic, `queue.ts` error reporting & optimistic `steer()`, reconnect backoff/jitter.

## External Subscription Agents, ACP Hardening & UI Instant-Send (landed)

- **`escape-types`**:
  - New `external_agent` module exporting `ANTIGRAVITY_ACP_PROVIDER_ID`, `CLAUDE_ACP_PROVIDER_ID`, `CODEX_ACP_PROVIDER_ID`, `GEMINI_CLI_ACP_PROVIDER_ID`, `COPILOT_ACP_PROVIDER_ID`, `KIRO_ACP_PROVIDER_ID`, `GOOSE_ACP_PROVIDER_ID`, `MCP_BRIDGE_SERVER_NAME`, `MCP_BRIDGE_ORCHESTRATOR_SERVER_NAME`, `COMPACTION_POLICY_SEGMENT`, `ACP_SESSION_ID_METADATA_KEY`, `ACP_POLICY_SIGNATURE_METADATA_KEY`, `EXTERNAL_SESSION_METADATA_KEY`, `is_escape_mcp_server_name`, `civil_from_days`, `utc_date_ymd`, `acp_events::*`, and typed wire structs (`ExternalAgentKind`, `ExternalAgentProtocol`, `ExternalAgentAuthKind`, `ExternalAgentAuthDescriptor`, `ExternalAgentDescriptor`, `ExternalAgentAvailability`, `ExternalAgentStatus`, `ExternalSessionBinding`).
- **`escape-antigravity::acp`**:
  - New `external_agents` module: `antigravity_auth_methods()`, `builtin_external_agents()` (7 ToS-safe subscription runtimes: `antigravity-acp`, `claude-acp`, `codex-acp`, `gemini-cli`, `copilot-acp`, `kiro-acp`, `goose-acp`), `parse_acp_registry_descriptors(&Value)`, `probe_external_agent(...)`, and concurrent `discover_external_agents(...)`.
  - New `tool_names` module unifying read-only/mutating/exec tool classification.
  - Fixes: segment-matched `COMPACTION_POLICY_SEGMENT` guard in `try_reattach_session`, deleted custom-agent file detection, `attached_mcp_servers`-gated MCP permission trust (no spoofable `ServerName` / no-bridge `auto` bypass), strict `prompt_lock -> switch_lock` ordering and atomic `remove_profile`, checked `record_profile_usage_checked`, post-spawn auth persistence, `(session_id, tool_call_id)` `ReadRepair` keying, `REMOVED_ENVIRONMENT_KEYS` hygiene on `probe_version`, canonicalized-ancestor root confinement, slice-scanning `NewlineDecoder::feed`, throttled download state updates, cached `host_is_musl`, bounded tail `acp.log` reads, and `spawn_blocking` offloads for `profile.prepare` / custom-agent hashing.
- **`escape-runtime`**:
  - New `HarnessRegistry` (`src/runtime/harness.rs`) supporting multiple concurrent `HarnessTurnHook` providers; preserves `with_harness_turn`/`set_harness_turn_hook`/`harness_turn` compat helpers and adds `register_harness_turn_hook`, `harness_turn_hook_for(&ResolvedModel)`, `harness_turn_hook_for_ref(&ModelRef)`, and `harness_turn_hooks`.
  - `HarnessTurnHook` gains default `runtime_label()` and `policy_prompt_notes(&HarnessPolicyNoteContext<'_>)`; `HarnessStreamEvent` gains additive `QuestionRequested { request_id }` and `QuestionResolved { request_id }` tracked in `Inner::pending_questions` (`is_waiting_user_input`).
  - Fixes: delta-only `SessionUsageUpdated` emission with monotonic high-water marks (eliminating ACP double-counting), `handle.abort()` on timed-out compaction harness cancellation, `COMPACTION_POLICY_SEGMENT` on compaction `policy_signature`, and provider-neutral `turn/acp/policy.rs` wording.
- **`escape-server` & `escape-cli`**:
  - New `GET /api/agents` and `GET /api/agents/{id}` routes (`data/external_agents.rs`) returning `{ data: ExternalAgentStatus[] | ExternalAgentStatus }` (offline local `PATH` + live `AntigravityAcpManager` status; never scrapes vendor tokens).
  - `data/antigravity_acp`: uses `acp_events::*`, calls `reemit_pending(None)` on SSE bridge lag, clears stale `gcp_project`/`gcp_location` safely in `auth_start`, implements `runtime_label` + `policy_prompt_notes`, forwards `QuestionRequested`/`QuestionResolved`, reuses `is_escape_mcp_server_name`, and populates non-command fallback permission `resources`.
  - `data/integration/registry.rs`: exposes all 4 `antigravity-acp` auth methods from `antigravity_auth_methods()`.
  - `data/session_ext/common.rs`: strips `ACP_POLICY_SIGNATURE_METADATA_KEY` and `EXTERNAL_SESSION_METADATA_KEY` alongside `ACP_SESSION_ID_METADATA_KEY`.
  - `escape-cli/src/mcp_server/bridge.rs`: updated `bridge_tool_annotations` for workspace read/write/mutation tools and documented `direct_tools: !opts.read_only` vs `--no-direct-tools`.
  - `escape-store/src/audit/verify.rs`: removed unused CTE from mutation ledger query.
- **Web UI (`ui/app`)**:
  - Instant new-session send (`new-session/machine.ts`, `composer-adapter.ts`, `tabs.tsx`) using `prepareSession` for all worktree modes with per-phase timeouts, rollback-if-empty / persistent copy toast, draft-scoped session flags (no silent swallow), Suspense-free draft/composer mount, and connection-miss fallbacks.
  - Composer fixes (`submit.ts`, `editor/*`, `composer.tsx`): serialized send chain, cross-remount waiting hold cancel map, non-blocking `clearSubmission`, explicit held-send status, 500ms Stop anti-double-click guard + 10s timed-out state, IME `keyCode === 229` guard, mention-pill-safe cursor restoration & `<br>` counting, owner-bound `createSessionMessageHandoff`, reactive cooldown tick, and `request-queue` abort-listener cleanup.
  - Settings/perf/stubs: fixed `antigravity-acp` profile select URL (`POST /api/antigravity/acp/profiles/{id}/select`), shared `request-queue`-backed `api-fetch.ts`, sparse composer `useModelsRegistry`, `pending.hydrate` create-guard, `createPeerFeed` `createMemo`, visibility-gated observer polling, wired global config/LSP/config-patch/archive stubs, External Subscription Agents section (`GET /api/agents`), stale branding cleanup, centralized persistence keys (`runtime/persistence/keys.ts`), and full Turkish parity (`tr.ts` + `tr-parity.test.ts`).

## Unified External Runtime Layer & Canonical Tool Taxonomy (landed)

- **`escape-types::canonical_tool`**: `CanonicalToolKind`, `NormalizedToolCall`, `normalize_vendor_tool_call`, `normalize_tool_input`, and `normalize_tool_metadata` — single source of truth mapping vendor/ACP tool names (`run_command`/`Bash`/`terminal` → `shell`, `view_file`/`client_view_file`/`Read` → `read`, `write_to_file`/`Write` → `write`, `replace_file_content`/`multi_replace_file_content`/`Edit`/`MultiEdit` → `edit`, `apply_patch` → `patch`, `list_dir`/`LS` → `list`, `find_by_name`/`Glob` → `glob`, `grep_search`/`Grep` → `grep`, `read_url_content`/`WebFetch` → `webfetch`, `search_web`/`WebSearch` → `websearch`, `ask_question`/`AskUserQuestion` → `question`, `invoke_subagent`/`Task` → `subagent`, `load_skill` → `skill`, `TodoWrite` → `todowrite`, `code_map` → `code_intel`, `symbol_edit`, `lsp`) and vendor input/exit-code keys onto OpenCode contracts while keeping original raw names in `native.tool`/`native.rawTool`.
- **`escape-antigravity::acp::external_agents`**: refactored into `{mod,registry,driver,antigravity_driver,generic_acp}.rs` exporting `ExternalAgentDriver`, `ExternalAgentHub`, `PrepareExternalSessionRequest`, `AntigravityDriver`, `GenericAcpDriver`, and `GenericAcpConfig` (sharing `SessionUpdatePump`, `SharedRouterState`, `build_bridge_mcp_server`, `classify_prompt_rpc_error`, and `reply_*_shared`). `acp/tool_names.rs` delegates to `CanonicalToolKind`.
- **`escape-runtime`**: `turn/acp/events/{stream,tool}.rs` normalize all external harness tool calls, inputs, and `exitCode`/`exit_code` metadata through `escape_types::canonical_tool`.
- **`escape-server` & `escape-cli`**:
  - `AppState::external_agents()` (`with_external_agents`, auto-populated by `with_antigravity_acp`).
  - `data/external_agents/{mod,routes,turn_hook/*}.rs`: unified `UnifiedHarnessTurnHook` serving EVERY `ExternalAgentDriver` (`AntigravityAcpTurnHook` delegates to it), unified `spawn_bus_bridge` (`antigravity.acp.*` preserved for `antigravity-acp`, `external_agent.*` with `agentID`/`providerID` for others), and generic `/api/agents/{id}/{sessions,sessions/{sid}/{prompt,cancel,config,mode,close},permissions/{rid}/reply,questions/{rid}/reply}` routes.
  - `escape-cli/src/bootstrap/{services,runtime,bridge}.rs`: constructs `ExternalAgentHub` with `AntigravityDriver` + `GenericAcpDriver` for every built-in external agent, registers every driver in `HarnessRegistry`, attaches the MCP bridge to all drivers, and runs the unified bus bridge.
  - `data/model/{availability,refresh,mod}.rs`: iterate `state.external_agents().all()` alongside legacy `antigravity_acp()`.
- **Web UI (`ui/app/packages/{session-ui,ui}`)**:
  - `packages/session-ui/src/tools/canonical-tool.ts` mirrors `escape_types::canonical_tool` 1:1 (including `VENDOR_TOOL_ALIASES`, `INPUT_ALIAS_RULES`, `CANONICAL_TOOL_TITLE_KEYS`, `CANONICAL_TOOL_ICONS`, and `normalizeCanonicalToolMetadata`). Wired into `ToolRegistry.render`, `toolTitle`, `ToolDisplay`, `current-tool-state`, `tool-error-card`, `timeline/detail`, `timeline/projection`, `session-timeline-row`, and `sources`, plus OpenCode-style renderers for `code_intel`, `symbol_edit`, `todowrite`, and `lsp`.
  - Turkish tool titles updated in `packages/ui/src/i18n/tr.ts` (`Okudu`, `Yazdı`, `Düzenledi`, `Komut`, `Listeledi`, `Dosya aradı`, `Aradı`, `Yama uyguladı`, `Web okudu`, `Web'de aradı`, `Alt ajan`, `Soru sordu`, `Yetenek`, `Kod analizi`, `Sembol düzenledi`, `Görev listesi`, `LSP`).

## Managed External Agent Lifecycle, PTY Login & Codex Quota (landed)

- **`escape-types::external_agent`**:
  - Adds `external_agent_events::{INSTALL_UPDATED, AUTH_UPDATED, PROFILES_UPDATED, USAGE_UPDATED}` (`external_agent.install_updated`, `external_agent.auth_updated`, `external_agent.profiles_updated`, `external_agent.usage_updated`).
  - Adds `ExternalAgentInstallKind` (`managed-binary | registry-archive | npm-package | manual`), `ExternalAgentInstallPhase`, `ExternalAgentInstallState`, `ExternalAgentAuthFlowStatus`, `ExternalAgentAuthFlowState` (includes `interactive`, `outputLines`), `ExternalAgentProfileSummary`, `ExternalAgentUsageWindow`, and `ExternalAgentUsageSnapshot`.
  - Extends `ExternalAgentDescriptor` with optional `installCommand`, `installStrategy`, `npmPackage`, `companionNpmPackages`, `githubReleaseRepo`, and `supportsProfiles`; extends `ExternalAgentStatus` with optional `canUninstall`, `managedInstall`, `install`, `authFlow`, `usage`, and `profiles` (optional fields omitted, never `null`; `ExternalAgentStatus` derives `PartialEq`).
- **`escape-antigravity::acp::external_agents::lifecycle`**:
  - `ExternalAgentLifecycleManager` manages `<data_dir>/agents/{runtimes,profiles}/`:
    - **ACP Registry binary archive** (HTTPS + mandatory SHA-256, prefers `{target}-musl` on musl Linux, skips unsupported `.tar.bz2`).
    - **GitHub Release archive fallback** (`githubReleaseRepo`, e.g. `aaif-goose/goose`, selecting exact OS/arch `.tar.gz`/`.zip` excluding `vulkan`/`cuda`/`-acp-`, verifying GitHub API `sha256:` digest).
    - **Isolated `npm install --prefix` install** (installs `npmPackage` plus `companionNpmPackages`, e.g. `claude-acp` installs `@agentclientprotocol/claude-agent-acp` + `@anthropic-ai/claude-code`, normalizing banner versions via `RuntimeVersion::parse`). Never executes `curl | sh`.
    - **Isolated profiles & PTY login**: uses `escape-pty::PtyManager` (`HOME`/`XDG_*`/`CODEX_HOME`/`CLAUDE_CONFIG_DIR`/`GEMINI_CLI_HOME`, host API keys blanked) with bounded ANSI-stripped `outputLines`, HTTPS OAuth URL & device-code extraction, interactive keystroke forwarding, and clean terminate/remove on completion/cancel/timeout. Never scrapes vendor token files.
  - Binary resolution order across `GenericAcpDriver` and `CodexAppServerDriver`: `configured_binary` → managed dir → `PATH`.
  - `CodexAppServerDriver::refresh_usage` calls official `account/rateLimits/read` (`primary`/`secondary` windows, `planType`). `canRefreshUsage: true` on `codex-acp` and `antigravity-acp`.
- **`escape-server` routes (`data/external_agents/lifecycle_routes.rs`)** — `antigravity-acp` returns `400` pointing to `/api/antigravity/acp/*`:
  - `GET /api/agents/{id}/install/status` → `DataEnvelope<ExternalAgentInstallState>`
  - `POST /api/agents/{id}/install` → starts background managed install
  - `POST /api/agents/{id}/install/cancel` → cancels active install
  - `POST /api/agents/{id}/uninstall` → removes managed install
  - `POST /api/agents/{id}/auth/start` (`{ profileId?, deviceCode? }`) → starts isolated PTY login
  - `GET /api/agents/{id}/auth/status` → `DataEnvelope<ExternalAgentAuthFlowState>`
  - `POST /api/agents/{id}/auth/input` (`{ data }`, max 4096 bytes) → writes keystrokes to active login PTY (`204`)
  - `POST /api/agents/{id}/auth/cancel` → terminates active login PTY
  - `POST /api/agents/{id}/auth/logout` (`{ profileId? }`) → wipes only the isolated profile dir (`204`)
  - `POST /api/agents/{id}/usage/refresh` → `DataEnvelope<ExternalAgentUsageSnapshot>` (400/unsupported when driver lacks official quota API)
  - `GET/POST /api/agents/{id}/profiles`, `POST /api/agents/{id}/profiles/{pid}/select`, `DELETE /api/agents/{id}/profiles/{pid}`

## Handoff format (every agent)

Return ≤ 80 lines:

1. files created/changed;
2. public API deviations from this doc;
3. test command + result;
4. known gaps (only real ones, no TODOs in code);
5. anything the coordinator must wire.
