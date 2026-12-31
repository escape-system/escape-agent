# 18 — Implementation Status & Verification

This document provides the technical status, architectural verification logs, and active roadmap for the Escape Agent (`escape-agent`) workspace.

## v0.3.0

- **Stop / background children** — prompts queued for a background spawn before the actor starts are withdrawn by `interrupt` (`interrupt_before_a_background_child_starts_withdraws_its_prompt`, `crates/escape-runtime/tests/nested_spawn.rs`).
- **Durable UI stop state** — the client keeps a per-session stop request (`requestStop`/`isStopRequested`) that survives stray `session.execution` / running events and clears on execution start or a terminal event; new client tests in `packages/client/test/solid-stop-request.test.ts`; UI patch `0006-stop-interrupt.patch` regenerated.
- **Content-free box tool metadata** — `box_list`/`box_write` return summaries only; `box_read` keeps the body in its tool output, so box bodies no longer ride into metadata or prompt context.
- **Permission-filtered `box_list`** — rows are filtered per key through `box:read`, so a `secret*` deny hides both the rows and their count.
- **Subtree-scoped temporary-box expiry** — compaction expires temporary boxes of the compacting subtree only, leaving sibling/child trees intact.
- **Index truncation notice** — the prompt index reports truncation instead of silently dropping rows; empty box bodies are rejected.
- **Observer in the server harness** — `crates/escape-server/tests/runtime` wires the real observer engine and proves a user-stopped session is never re-raised (16/16).
- **Windows** — the workspace builds for `x86_64-pc-windows-gnu` (ConPTY/shell/config already cfg-gated). The release workflow publishes a Linux archive only; Windows binaries are produced by cross-compiling locally (`cargo build --release --target x86_64-pc-windows-gnu`) and attached to the GitHub release by hand until the workflow gains a matrix.

## Snapshot

**CI gates are recorded per wave, never inherited.** The last recorded run had `cargo fmt --all --check` and `cargo clippy --workspace --all-targets -- -D warnings` clean; a wave in flight reports its own workspace gate separately. This document records no current workspace test total: run `cargo test --workspace`
for that, which covers unit, integration, and end-to-end scenarios. Historical
per-wave snapshots do appear below, each with the date it was taken; they come
from different commits, two of them disagree with each other, and none is a
measurement of the current tree.

The codebase adheres to strict modularity: large source and test files exceeding 1,000 lines were split into cohesive submodules behind clean facades, preserving public APIs, serde wire shapes, routes, and error envelopes (see [17 — Interfaces](17-interfaces.md#module-layout-oversized-file-split)).

All behavior tests verify end-to-end semantics: runtime steer FIFO/recovery/compaction reasons, server form validation/export sanitize/import rejection, shell UTF-8 cursor and session env, worktree confinement, cron/duration parsing, permission precedence, and MCP/LSP framing.

Smoke verification passes on isolated ports and databases across core surfaces: UI serving, SSE streaming deltas, session lifecycle, provider-less truthful failures, shell process capture, and `escape-cli` binary-level E2E suites (text turns, tool turns, restart durability, static assets, and permission prompts).

## Verified

| Area | State |
|---|---|
| Workspace | 18 crates, edition 2024, `rust-version 1.90`; fmt/clippy clean; last recorded snapshot (2026-11-14): 1232 passed (3 ignored doctests) / 91 test binaries / 0 failed — historical, not a current measurement; `escape-cli` builds |
| `escape-types` | full wire model (session/message/inbox/permission/agent/file/config/location/info/error) + typed event payloads (`SessionViewed` included; fork/form/instruction/skill payloads are typed locally in the runtime/server) |
| `escape-store` | SQLite WAL, writer thread + 4-connection read pool, sessions/messages/inbox/events, dense-seq projection, 3-scope context boxes (`tree`/`session`/`project`, secret detector), goals/observations/repairs, subagent tree, forms, schedules, snapshots, instruction entries, saved permissions, lane tickets, credentials, worktrees, projects; migrations `0001`–`0015` (legacy `memory`/`memory_fts` dropped in `0015`); `register_project` upserts the `LocationRef` project on `GET /api/location` |
| `escape-store` (context boxes) | migrations `0011` (`tree`), `0013` (`tree`/`session` scope), `0015` (`project` scope + drop `memory`/`memory_fts`): create-or-update/edit/meta/search/list/delete, `stable`/`temporary` kinds, `time_expired` audit stamp with revival, revision bumping, secret detection (`ensure_no_secret`), session-delete cleanup of `session` scope while retaining `project` scope |
| `escape-config` | discovery/JSONC/V1 aliases, agents, permissions, skills, commands, AGENTS.md, rescan; the `explore` subagent can read-only `code_map` (`allow("code_map","*")`, `crates/escape-config/src/agents.rs:294`; regression `explore_toolset_allows_read_only_code_map_and_still_denies_edits`, `crates/escape-config/tests/config.rs:543`); 37 tests |
| `escape-llm` | embedded models.dev snapshot, catalog/resolve/overlay (`upsert_provider`/`upsert_provider_models`), provider-independent discovery (`catalog::discovery`: `DiscoveryApi`/`DiscoveryAuth`/`DiscoveryTarget`, `fetch_discovery`, `parse_discovery_body`, `apply_discovered_models` — additive, never prunes, `MAX_DISCOVERY_PAGES` 20, per-provider cache `discovery_cache_path`; 19 tests in `crates/escape-llm/tests/discovery.rs`; the server and CLI now call it — `crates/escape-server/src/data/model/` on refresh and `crates/escape-cli/src/bootstrap/` at boot and in the background refresh loop (ETag-conditional 5 min polls plus 6 h full passes) — covered by 3 end-to-end tests in `crates/escape-server/tests/models_discovery.rs`), `LlmTransportHook` on `SharedLlmClient`/`LlmClient`, OpenAI/Anthropic/Gemini streaming, retries |
| `escape-antigravity` | Native Google Antigravity OAuth 2.0 + PKCE + loopback listener (`127.0.0.1:51121`) / manual code fallback, single-flight token refresh + rotation, Cloud Code Assist onboarding (`loadCodeAssist`/`onboardUser`), V4 `antigravity-accounts.json` + V1–V3 migration, sticky/round-robin/hybrid rotation with health score & token bucket, dual quota pool & live model discovery, 4-phase schema cleaning + `to_gemini_schema`, cross-model & Claude transforms, thinking signature cache, Cloud Code SSE gateway (`LlmTransportHook`: in-band `RESOURCE_EXHAUSTED`/quota SSE frames and HTTP 429s rotate to the next account instead of failing the turn, variant-insensitive per-family quota keys, typed all-cooling errors), `GoogleSearchTool` (`google_search`); 50 tests |
| `escape-runtime` | session actors, turn loop, tools + permissions, armed threshold compaction (`compaction.auto` defaults **false**, but the guard is armed when `auto` is true **or** `compaction.ceiling_tokens` is set and fires above `ceiling − buffer`; the internal reason is `guard` when `auto` is off and the wire reason stays `auto`; overflow recovery and manual `/compact`/`compact_context` unchanged; ceiling is `context_window − max(15%, 16k)` with `compaction.ceiling_tokens` able only to lower it; manual inbox `compaction` rows write `reason:"manual"` and a failed inbox delete stops the actor instead of re-dispatching), step budget (`session.execution.step_limit` v1 `{sessionID, steps}`, published after `session.execution.succeeded` and never as a terminal; parent metadata carries `stepLimit`/`steps`), `BoxTools` (`box_list`/`box_read`/`box_search`/`box_write`/`box_edit`/`box_meta`/`box_delete`/`compact_context`) with `box:read`/`box:write` mappings and key resources, `oc/project-boxes` (key+size+description rendered ONLY at root `depth == 0` initial epoch start, never auto-injected into subagents and never emitted in tail supplements) + `oc/boxes` prompt index + intra-turn instruction refresh on box/goal mutations, steer promotions, and compactions, temporary-box expiry after the `completed` row commits, mid-turn `steer` promotion at step boundaries (repost waits for idle; `switch_model` rejects a catalog-unknown target), cancellation/recovery, `ScribeModel` trait for subagent `digest` (legacy `oc-memory`/auto-scribe removed), observer strips, `ContextPressure`/`context_pressure()` with the host-side compaction adviser (`observer.advised`; the adviser lives in `escape-runtime`, not `escape-observer`), subagents (nested spawn for `general`, digest scoped to the caller's subtree with the child's full final answer and raw-answer cache honoring each caller's token budget, bounded watcher that cancels on timeout and delivers failed/timeout exactly once, parent cancellation interrupts a foreground child through `ToolContext.cancel`), `ToolProvider`, `GoalTools`/`SkillTools`/`LaneTools`, `ProcessLaneRunner`, lane events, pre-write snapshots, stored-credential key injection (active first, then any; per-provider key rotation inside one model attempt — `stream_model_attempts` retries the *same* model on the next key, `MAX_KEY_ATTEMPTS = 8`, publishes no `session.model.fallback`, and never advances the chain — `FallbackPolicy::allows` always returns `false` (`crates/escape-runtime/src/subagent/settings.rs:88-90`); compaction cools a key without rotating); actor `Err` finalization: a drain-loop error repairs the rows the dead turn left open and then publishes `session.idle` + `session.execution.failed` through a per-item `TerminalState` guard so a settle that already ran is not duplicated, and the actor retires from the map and respawns when durable input is already waiting (`crates/escape-runtime/src/runtime/actor.rs:185`); regressions `actor_error_publishes_one_terminal_pair_and_closes_the_rows` (`crates/escape-runtime/tests/runtime/actor_error_terminal.rs`) and `crates/escape-runtime/tests/runtime/context_boxes.rs` + `project_boxes.rs` |
| `escape-tools` | `code_intel` (`code_map`), `symbol_edit`, `read`, `write`, `edit`, `patch`, `glob`, `grep`, `shell`, `todowrite`, `webfetch`, `websearch`, plus shared `archive` (pure-Rust `.tar.gz`/`.zip` + SHA-256/512); parallel `grep`/`glob`, streaming `read`, `similar` unified `diff`, bounded `shell` `CaptureBuffer` (`0700` 8-slot, `500ms` drain, `cmd.exe` newline guard); `code_intel` requires `ripwire` (`native_index` removed in v0.11.0) with resumable SHA-256-verified auto-installer (`ESCAPE_RIPWIRE_AUTO_INSTALL=0` opt-out, `ESCAPE_RIPWIRE_TIMEOUT_MS` 30 s default, `<data_dir>/bin/ripwire`, `RIPWIRE_REPO=redhat-et/ripwire .../scripts/install.sh`) |
| `escape-observer` | registry, terse input, strict verdicts, budgets, goal state machine, repairs; judge credentials resolved per request from the credential store or provider env (declared-but-unset env no longer disables it), failures publish `observer.unavailable`; goal verdicts persist to the store before `goal.updated`; switch_model falls back to `observer.escalation_model`, repost replays the last user prompt (with a pending-input guard), restart_subagent re-enqueues the original child prompt; the context-pressure adviser is host-side in `escape-runtime` (`observer/advice.rs`), not in this crate |
| `escape-subagents` | session-tree policy, spawn limits, sibling/coordinator scope, write policy, model chain, budgets |
| `oc-lanes` | cargo/node/test classifier, priority lanes, semaphores, cancel/reorder/wait, max queue; boot restore (`RestoreError`, `lane_tickets_all`) replays queued tickets, fails `running` ones with a restart reason and never reuses an id; `enqueue_detailed` + `tree_rev` coalescing serves one run to many subscribers, in memory only |
| `escape-mcp` | stdio + streamable HTTP, handshake/tools/resources/prompts, OAuth PKCE helpers; manager cache + `McpToolProvider` |
| `escape-lsp` | supervisor, stdio framing, sync, push/pull diagnostics, tool ops (`lsp`, `lsp_diagnostics`), eviction/shutdown, `LspToolProvider` |
| `escape-plugin` | native registry/domains/hooks, JSON-RPC stdio sidecar, inventory/RPC |
| `escape-pty` | in-process ConPTY/PTY, 1 MiB ring, rows/snapshot/replay |
| `escape-server` | HTTP/SSE/WS, auth/pairing (password from `--password`/`OPENCODE_PASSWORD`/`OPENCODE_SERVER_PASSWORD`; explicit empty disables; Basic/session token/`auth_token`/same-origin cookie; static shell public so the connect screen loads), static app, sessions/messages/inbox/log, forms, fork/revert/context/diff/view/environment, export/import/stats/instructions, permissions (request + saved; `always` persists to `permission_saved`, auto-resolves covered asks, `reject` drains every pending ask of the session, saved rules use wildcard matching and answer the admission route too), builtin `compress` command + raw `/compress` prompt alias, model/provider (only available providers + dynamic `google/antigravity-*` overlay; `GET /api/quotas` provider `keys[]` with per-key cooldown/kind/failures in rotation order, `GET /api/models/registry` top-level `keyHealth[]`, `GET /api/antigravity/accounts` per-account `cooldownUntilMs` — all omitted when empty, never `null`), config, fs (list can navigate outside the location for the picker; reads/finds stay confined), vcs, project, shell manager, persistent PTY, MCP/LSP/plugin/RPC, lanes, observer, goal, boxes, subagent, credential/integration (catalog providers connectable via key+env + real `google`/`antigravity` PKCE OAuth flow + `/api/antigravity/*` control plane + `AntigravityToolProvider`), worktree (refresh takes the main tree from git's first porcelain record, excludes the project's own checkout and the main tree, self-heals stale rows), duplicate synthetic message ids are 409, default location resolution does not double a relative server directory, static directory paths are 404 not 503; `antigravity` + HTTP integration suites passing |
| `escape-cli` | `serve` with store/config/catalog, password resolution (flag/env alias, empty disables, service reuses registration or generates), `service get <url|password|pid|id|version>`, `auth` (`login`/`list`/`status`/`quota`/`use`/`enable`/`disable`/`remove`/`models`) + `/antigravity` (`/ag`) chat commands, Antigravity startup bootstrap/hook/version refresh, runtime + LLM `ScribeModel` attach for subagent `digest` (model chain normalizes null/empty `subagents.digest_model` so it still falls through to `observer.digest_model`/`observer.model`), observer host, MCP/LSP, PTY, plugins, lanes, service registration; 27 unit + 8 e2e tests |
| `escape-testkit` | fake provider/process harness + binary-level scenarios |
| UI | vendored SolidJS source (`ui/vendor/opencode`, MIT) built into `web/dist`; **Escape Agent brand layer** (dark default, gold/charcoal `oc-2` theme, glass panels/composer/tabs, centered home hero, six-letter wordmark + matching pin grid, branded connect/about, favicon/PWA/brand assets); settings tabs (boxes [Project Boxes, with `?tab=memory` redirect], goals, observer, subagents, lanes) and session agent panels (subagent tree, peer drawer, observer repairs/budget, goal chip, lane pill); models with `time.released = 0` stay pickable (`0003`); missing tool metadata no longer crashes the session page (`0004`); `/compress` appears in the slash menu from `GET /api/command`; connect/login screen appears on a 401 and logs in with the configured password; live Playwright readiness suite in `packages/app/e2e/escape-agent` (**6/6** on 4096 + password 4097) |

### Wave: provider-independent model discovery

Scope of the landing: the `escape-llm` module, its `escape-server`/`escape-cli` call sites
and their tests. Crate gates are reported separately and are not restated here
as a verification claim; the workspace gate runs once per wave.

- **`escape-llm` (`crates/escape-llm/src/catalog/discovery/`).** Provider-independent
  discovery for every provider that publishes a model list, replacing the
  hand-written `providers.<id>.models` requirement. `DiscoveryApi`
  (`OpenAiCompatible`, `OpenRouter`, `Anthropic`, `Gemini`), `DiscoveryAuth`
  (`Bearer`/`Header`/`Query`, all `Zeroizing`, `Debug` redacted),
  `DiscoveryTarget` (`new`/`with_package`/`with_auth`/`with_header`),
  `fetch_discovery`, `parse_discovery_body`, `apply_discovered_models` →
  `DiscoveryApplied {added, skipped_existing}`, `is_plausible_discovery`,
  `discovery_cache_path`, `MAX_DISCOVERY_PAGES = 20` and the
  `DEFAULT_ANTHROPIC_PACKAGE`/`DEFAULT_GEMINI_PACKAGE`/`DEFAULT_OPENROUTER_PACKAGE`
  fallbacks. Anthropic/Gemini pagination is merged into one re-parseable body so
  a cache hit and a network hit agree.
- **Additive, not authoritative.** `apply_discovered_models` inserts only ids the
  catalog does not serve, leaves existing entries untouched (a bare list cannot
  downgrade a richer models.dev row) and never prunes. The `opencode-go`/`nous`
  feeds keep `refresh::apply_provider_models` and its relative
  `is_plausible_provider_list` gate unchanged; their membership pruning is a
  provider-owned decision that generic discovery deliberately does not share.
  Layering: snapshot < live feed < discovery < `providers.<id>.models` overlay <
  Antigravity.
- **Wired in the server.** `crates/escape-server/src/data/model/` owns the pass. It
  exports `discover_provider_models` (stateful wrapper), for callers that hold an
  `AppState`, and the `apply_discovery_targets` /
  `apply_discovery_targets_skipping` pair. All three build one target per
  reachable provider, poll them sequentially when not cache-only, cache the raw
  body through `discovery_cache_path()` and merge the parsed rows additively.
  `prepare_refreshed_catalog` runs the skipping form after the `opencode-go`/`nous`
  feeds and before the `providers` overlay and the Antigravity overlay, so
  `POST /api/model/refresh` reaches the same pass. One provider's failure becomes
  `ProviderDiscoveryReport.error` and leaves the catalog untouched.
- **Wired in the CLI.** `crates/escape-cli/src/bootstrap/` calls
  `apply_discovery_targets` twice: cache-only at boot
  (`use_cache_only = true` with an empty credential slice, so startup stays
  offline) and live in `refresh_catalog_once`, which
  `spawn_catalog_refresh_loop` runs 30 s after boot and then every 6 h. Only the
  live pass loads the credential rows.
- **Targets and exceptions.** `SPECIALIZED_DISCOVERY_PROVIDERS` keeps the pass
  away from `opencode`, `opencode-go` and `nous`, whose feeds own membership
  pruning; `google-vertex` is skipped because its base URL carries `${...}`
  placeholders, and `google` is skipped while an Antigravity service is attached.
  A provider is targeted only when a `providers` entry, a stored credential or a
  non-empty environment variable proves it reachable, and neither the catalog nor
  the config document disables it.
- **Subscription alias.** `add_subscription_alias` treats `opencode` and
  `opencode-go` as two views of one subscription: a credential connected as
  `opencode-go` also marks `opencode` available and vice versa, so the feed's
  `opencode/*` rows appear in `GET /api/model` and `GET /api/provider/opencode`
  no longer answers 404. It only adds a provider that is in the catalog and not
  `Disabled`.
- Tests: `crates/escape-llm/tests/discovery.rs` (19), offline — local axum upstreams
  and `tempfile` caches; `crates/escape-server/tests/models_discovery.rs` (3:
  `new_model_is_visible_without_overlay_or_chain`,
  `opencode_subscription_alias_makes_the_feed_row_visible`,
  `a_failed_upstream_leaves_the_catalog_unchanged`). Workspace gates are reported
  separately.

### Wave: coordinator organizer, foreman build coordinator, and ToS-safe Gemini/Vertex harness

- **ToS safety lock (`docs/30-tos-safe-harness.md`).** Consumer Antigravity OAuth (`escape-antigravity`) is disabled by default unless opted into (`OC_ALLOW_ANTIGRAVITY_OAUTH=1`, `antigravity.allow_legacy_consumer_oauth: true`, or `escape-agent auth login --allow-consumer-oauth`); `AntigravityConfig::default()` sets `quota_refresh_interval_minutes = 0`, `proactive_token_refresh = false`, `auto_update = false`, and `credential_pool_for("google", ...)` ignores stored `type == "oauth"` rows so consumer tokens cannot hit `generativelanguage.googleapis.com`.
- **`escape-llm` / Paid Gemini + Vertex AI + `governor` GCRA.** Added `google` Gemini 4 (`gemini-4-neon`, `gemini-4-carbon`, `gemini-4-hydrogen`), Interactions API (`Protocol::GeminiInteractions`, `antigravity-preview-09-2026`, `store: false` default), and `google-vertex` (`gemini-4-*`, `claude-opus-5-5@default`, `claude-sonnet-5-5@default`) with pure-Rust `ring` RS256 service-account JWT and `authorized_user` ADC (`crates/escape-llm/src/vertex.rs`), `${GOOGLE_VERTEX_*}` URL template resolution, Gemini `error.details` (`RetryInfo` + permanent `QuotaFailure`) and `PolicyBlocked` (`promptFeedback.blockReason` / blocked `finishReason`), `RetryPolicy::single_attempt()` under `Runtime`, `governor` GCRA RPM/TPM + spend-velocity rate limiter (`crates/escape-llm/src/rate_limit.rs`), `zeroize::Zeroizing<String>` key storage, `Timeouts::for_variant`, and `thinking_cap` clamping.
- **`escape-subagents` & `escape-tools` & `escape-runtime` hardening.** Added `organizer` coordinator and `foreman` compilation/conveyor coordinator (legacy `builder` id alias; `subagents` split cleanly into submodules); non-`Clone` affine `CostBudget` (`crates/escape-subagents/src/budget.rs`); Linux Bubblewrap `bwrap` sandboxing + `pre_tool_use_secret_guard` + `redact_sensitive_output` (`crates/escape-tools/src/sandbox.rs`); SHA-256 `StallGuard` + failure loop detection (`crates/escape-runtime/src/turn/stall.rs`), deterministic `microcompact_stale_tool_results` (`compaction.rs`), and OTel `gen_ai.*` tracing fields.
- **`escape-agent mcp` stdio server (`rmcp 3.12.0`).** Added workspace-confined stdio MCP tool server (`crates/escape-cli/src/mcp_server.rs`) with `--read-only` and `--sandbox` flags so official human-driven IDE/app sessions can call deterministic Rust tools without outer harness automation over consumer plans.

### Wave: code_map/ripwire, explore toolset, actor finalization

Per-crate counts below were verified in this wave; they are not a new
workspace total, and this document keeps no workspace total of its own.

- **`escape-tools` rewrite.** `code_map`'s `map` operation delegates to `ripwire`
  whenever discovery finds an executable binary — including an empty query,
  which previously fell back to the native engine. The argv is
  mode-dependent: empty query sends `--max-tokens=<N> --top-k=<limit>`,
  a query sends `--for=<query> --token-budget=<N>`; ripwire 0.6.8 silently
  ignores `--max-tokens`/`--top-k` under `--for` (measured: identical 6825 B
  output for 300/1200/absent and a stderr warning), so those flags are omitted
  in that mode (`crates/escape-tools/src/code_map.rs:599-644`). stderr is captured
  and surfaced as `metadata.ripwire_stderr`, exit 0 with stderr is still
  success, and the 30 s timeout (`OPENCODE_RIPWIRE_TIMEOUT_MS`) is a hard
  error rather than a masked native fallback (`:409-465`, `:662-765`).
  Discovery is `RIPWIRE_PATH` → `$HOME/.local/bin/ripwire` → `PATH`, each
  candidate required to be a regular file with the executable bit
  (`:852-924`). The install tip and `ripwire_install_command` metadata are
  emitted only when no binary was found (`:581-593`). New hermetic test
  `crates/escape-tools/tests/code_map_ripwire.rs` re-execs its own binary to
  control `RIPWIRE_PATH`/`HOME`/`PATH`/timeout without `set_var`, and asserts
  the measured argv contract, stderr surfacing, timeout error, and install-tip
  gating. `escape-tools` carries 72 tests.
- **`escape-config`.** The `explore` subagent now allows the read-only `code_map`
  tool (`crates/escape-config/src/agents.rs:294`, with the comment explaining its
  action is the tool name, not `edit`). Regression
  `explore_toolset_allows_read_only_code_map_and_still_denies_edits`
  (`crates/escape-config/tests/config.rs:543`) also pins that
  `edit`/`write`/`patch` stay denied. `escape-config` carries 37 tests.
- **`escape-runtime`.** The drain-loop `Err` path no
  longer just marks the session idle and exits: `actor_loop` calls
  `finalize_actor_failure` (`crates/escape-runtime/src/runtime/actor.rs:185-192`),
  which repairs the assistant/compaction rows the dead turn left open and then
  publishes `session.idle` followed by `session.execution.failed`
  (`crates/escape-runtime/src/turn/mod.rs:637-706`). A per-item `TerminalState`
  guard (`crates/escape-runtime/src/runtime/actor.rs:56-96`) makes the path
  idempotent with a settle that already ran, and `drain` arms it only for real
  executions, not `compaction` rows (`:222-226`). The actor also retires from
  the map and respawns itself when durable input is already waiting
  (`:206-211`, `:242-273`). Regression
  `crates/escape-runtime/tests/runtime/actor_error_terminal.rs::actor_error_publishes_one_terminal_pair_and_closes_the_rows`
  pins that a panicking tool publishes exactly one `session.idle` then one
  `session.execution.failed`, closes the dead assistant/tool rows, and the next
  prompt is served by a respawned actor; `crates/escape-runtime/tests/runtime/actor_death.rs`
  covers the respawn half. `escape-runtime` carries 178 tests.
- **Docs.** `docs/04-agent-runtime.md` gained "Guards and finalization (Hermes
  Agent ports)" describing verify-on-stop (`turn/verify.rs`), the stall guard
  (`turn/stall.rs`), the repetition guard (`turn/repetition.rs`) and the shell
  hardline (`escape-tools/src/shell_guard.rs`). `docs/17-interfaces.md` fixed
  `ids.rs`→`id.rs` and the `ToolContext` drift (added `cancel`).
  `docs/07-skills.md` attributes the `skill_lint` soft budget
  (`crates/escape-runtime/src/skill/lint.rs:15-16`) and its warning/error split.
  `docs/14-config-permissions.md` now lists `code_map` in the `explore`
  toolset.

### Wave: code_map graph engine (lazy ripwire MCP pool + cached native index)

Workspace test suite in that wave (snapshot 2026-11-13): **1,140 passed, 0 failed, 3 ignored**
(1,137 unit/integration + 3 doctests passed; 3 pre-existing doctests ignored).

- **`escape-tools` (`crates/escape-tools/src/code_map/`)**: Expanded `code_map` from 4
  to 12 operations (`map`, `outline`, `pack_task`, `communities`, `symbol`,
  `expand`, `references`, `impact`, `connect`, `affected`, `trace`, `batch`),
  plus optional `rank_by`, `start_line`, `end_line`, `compress`, and `queries`
  parameters (`strict`/`additionalProperties: false`, no `oneOf`/`anyOf`).
  Added a lazy bounded `ripwire <root> --mcp` stdio JSON-RPC pool in
  `ripwire_mcp.rs` (2 daemons per tokio runtime, cross-runtime cap 16, 300 s idle
  eviction, 1x `ripwire://legend-dict/full` schema read, `CliOnly` binary
  capability caching, hard timeout/cancel kill-and-evict, broken-pipe 1x
  respawn), glossary-comment compaction and `analyze` XML budget packing in
  `ripwire.rs`, and an mtime+size-cached pure-Rust symbol+call-graph fallback in
  `native_index.rs`. Omitted `limit` on MCP `for`/`explore` calls so ripwire 0.6.8
  returns full `<ctx>` bundles rather than 1-row `candidate-page/v1` summaries.
  `escape-tools` carries 94 tests (`code_map_ripwire.rs` covers CLI contract,
  persistent MCP pool + all 12 ops, and pure-Rust native fallback).
- **`escape-runtime` & `escape-config`**: Strengthened graph-first `code_map` workflow
  guidance in `crates/escape-runtime/src/prompt/mod.rs` (removing the hardcoded
  install URL from the cached prompt prefix), added `"code_map"` to fast
  inspection expectations (`crates/escape-runtime/src/expectation.rs`), and updated
  `PROMPT_EXPLORE` (`crates/escape-config/src/agents.rs`) to start with `code_map`
  before `grep` or full-file `read`. `escape-config` carries 41 tests;
  `escape-runtime` carries 268 unit/integration tests + 1 doctest.
- **Docs**: Updated `docs/12-tools.md` (`code_map` 12-operation contract) and
  `docs/17-interfaces.md` (`escape-tools` `code_map/` module layout).

- **Sessions**: list/create/get/patch/delete/active, agent/model/move,
  interrupt/background, prompt/synthetic/compact/command, fork,
  revert stage/commit/clear (real pre-write snapshots), context, diff
  (snapshot vs current tree), environment,
  view, messages, inbox, log replay, wait.
- **Forms**: `GET/POST /api/session/:id/form`, get/reply/cancel, plus
  `GET /api/form` across sessions. Durable in SQLite (not the upstream 10-minute
  in-memory TTL). Lifecycle events are ephemeral
  (`form.created`/`form.replied`/`form.cancelled`).
- **Permissions**: pending/reply/evaluate routes, saved-rule list/patch/delete.
- **Goal/skill/lane/MCP/LSP/plugin**: `/api/experimental/{goal,observer,
  subagent,boxes,lane}`, `/api/mcp*`, `/api/lsp*`, `/api/plugin*`,
  `/api/rpc/:rpcID/:method`. MCP config mutation is implemented
  (`PUT`/`DELETE /api/experimental/mcp/:server`).
- **Schedules**: `/api/experimental/schedule` CRUD + pause/resume, durable in
  the `schedule` table and fired by the CLI runner. `when` supports `in`,
  `at`, `every` and five-field `cron`; durations accept seconds or
  `<n> <unit>` pairs; `ends` supports `after`/`at`/`times`. Time zones are
  `UTC` or numeric `±HH:MM` only — IANA names are rejected with 400.
- **Shell manager**: `GET/POST /api/shell`, `GET/DELETE /api/shell/:id`,
  `GET /api/shell/:id/output`, `POST /api/session/:id/shell`, session terminals
  and persistent PTY aliases.
- **Credential/integration**: full credential CRUD + activate; integration
  list/get lists every non-disabled catalog provider as connectable (`key` +
  `env`); `key`/`external` connects persist credentials; the runtime injects the
  active stored key (falling back to any matching credential) into the provider
  client; OAuth and command engines are honestly `501`.
- **Models/providers**: `/api/provider`, `/api/model` and `/api/model/default`
  expose only available providers — explicitly configured in `providers`,
  backed by a stored credential, or reachable through a declared env var
  (disabled providers are never available).
- **Worktree**: `GET/POST/DELETE /api/worktree`, `POST /api/worktree/refresh`,
  backed by real `git worktree` invocations with path confinement and output
  caps.
- **Filesystem/VCS**: `GET /api/fs/list` may navigate absolute/relative paths
  outside the location (including parents and other drives) so the web
  directory picker works; `fs/read` and `fs/find` remain confined. Experimental
  write/watch, vcs info/base/status/branch/diff/init, project list/patch, and
  `GET /api/location` registering the project row on first use.
- **PTY**: CRUD, ticket WS upgrade, snapshots.

### UI

`web/dist` is built from the patched upstream app
(`ui/patches/0001-settings-tabs.patch`,
`ui/patches/0002-session-agent-panels.patch`,
`ui/patches/0003-model-release-unknown.patch`,
`ui/patches/0004-background-metadata-guard.patch`). The settings tabs and the
session agent panels are present in the built bundle, so the server serves them
at `/`.

## Live verification (2026-10-30)

### Feature wave (binary 15:07:06, gate 773/78)

- **Password-protected web UI**: `--password` / `OPENCODE_PASSWORD` /
  `OPENCODE_SERVER_PASSWORD`; explicit empty disables auth; `--service` reuses
  the registered password and `opencode service get password` retrieves it.
  Live matrix 24/25 (the one miss was a bare `/_assets` directory answering
  503; fixed to 404 and re-smoked). Browser: 401 → `ConnectServerScreen` →
  password login → home, no console errors. Static shell stays public by
  design; every `/api` route is 401 without a credential.
- **`/compress`**: builtin command in `GET /api/command` (appears in the web
  slash menu) + `POST /command {"name":"compress"}` + raw `/prompt
  {"text":"/compress"}` alias (case-insensitive, whitespace-tolerant); a
  markdown `compress` command overrides it. Live 7/7 groups: completed/failed
  `reason:"manual"`, one attempt on terminal 500, queue waits for turn settle,
  `POST /compact` unchanged, no user message admitted, config override renders
  its template instead.
- **Real-model `/compress`** (4131, river): command and alias each produced one
  compaction `completed`/`reason:"manual"` with a non-empty summary (609/689
  chars); a queued `/compress` admitted during generation ran only after the
  turn settled (10 ms after idle) with a 1294-char summary.
- **Vendored frontend**: `ui/vendor/opencode` (5,288 source files, 54 MB,
  MIT) plus `ui/build.sh`/`build.ps1` that install frozen, build
  `@opencode/app`, replace `web/dist`, and run `ui/verify-dist.mjs`. Two
  consecutive builds and the PowerShell path exited 0; `web/dist/index.html`
  is 9,608 B with no placeholders. Editing `packages/app/index.html`/`src/**`
  and rebuilding is the supported workflow; no sibling checkout needed.
- **Microscopic route matrix**: 112 route calls, 38 shape assertions; no 2xx
  error body, no HTML under `/api`, no fake success; unknown `/api` is a JSON
  404. `/compress` prompt returns a compaction item and no user message.
- **Subagents/background/digest/siblings**: 10/10 (foreground/background
  exactly-once, live `POST /background` settles the parent while the child
  later delivers one synthetic, nested depth 2 with `explore` keeping its
  `subagent` deny, timeout delivers one failure and drops the permission ask,
  parent interrupt stops the child in 0.01 s, digest keeps a 1,161-char final
  answer complete and honors a second `max_tokens` cache hit, sibling
  note/question/answer/SSE/session_write/disabled/deleted-target contract).
- **Sessions/messages**: 39/39 sub-checks (CRUD, pagination/cursor, steer vs
  queue invisibility/once, inbox delivery change/cancel, log replay exact
  seq range, active map, synthetic duplicate 409, fork, revert stage/clear/
  commit with real snapshots, context/diff/view/environment, export/import,
  stats/instructions, no `null` optional fields in 378 responses).
- **Observer/goal/memory/schedule**: 17/17 (check 204/404 and no 401s; goal
  persist-before-single-`goal.updated`; compact/switch/repost/restart repairs
  with the running-turn repost guard and catalog-unknown model rejection;
  project/session memory FTS/delete/secret rejection; scribe enabled vs
  disabled; a 2 s schedule fired exactly once and pause/resume/delete held).
- **Schedule/lane/shell/PTY**: all pass (schedule CRUD and `when` parsing
  including numeric tz and IANA 400; lane tickets/SSE/cancel/reorder; shell
  manager output cursor/truncation and session shells; PTY CRUD, ticket-gated
  WS replay, single-use tickets). Lane enqueue is tool/SSE-driven by design
  (no HTTP enqueue route); unclassified commands run inline.
- **Other groups**: worktree 15/15 + fork/revert/export/import 34/34 (fork
  links via the durable `session.forked` event with `parentID:null` by
  design); MCP/LSP/plugin 20/20 (plugin update is the documented truthful
  503); permissions once/always/reject-batch/restart/wildcard/deny-precedence
  all pass; auth pairing/token/cookie/SSE matrix passes.
- **Location fix**: a relative `--directory` no longer doubles in implicit
  location resolution (`work/work`); `serve` stores an absolute directory and
  default resolution joins `.`. Live: `POST /session` without a location on a
  relative-directory server returned the exact absolute path and created the
  project.
- **Static directory paths**: bare `/_assets`/`/icons` now 404 instead of the
  false "Web UI is not built" 503; assets under them remain immutable 200.

### Regression & Edge-Case Verification

Every slice below ran on the 14:02 binary with isolated ports/DBs; the user DB
and the 4096 server were not modified except for read-only UI checks.

- **Real provider, user's verbatim prompt** (two trials, isolated DB): the
  context is 1,024,000 and there was **no exploration tool before `subagent`**
  in either trial. Trial 1 planned first (`goal_set`+`todowrite` at 13 s, four
  parallel `subagent` calls at 28.3 s); trial 2 made `subagent` the literal
  first tool at 51.3 s. Depth 2 was reached at 167.7 s (root → 4 depth-1 →
  explore depth-2); interrupt settled the root and all 5 descendants with zero
  provider errors. The old 167 s exploration delay does not reproduce; strict
  "first tool" is model-dependent, "before exploration" holds.
- **Subagent failure modes + live `POST /background`** (ports 4102/4103):
  **6/6 PASS**. Timeout delivered exactly one failed synthetic in 2.3 s; deleted
  child, provider 500 and unanswered permission Ask all settled once; background
  completion was exactly-once after 3 s. New scenario F: the root's foreground
  `subagent` tool returned `{status:"running"}` 311 ms after the prompt, the
  root settled at 313 ms, the detached child finished at 2.06 s and delivered
  **one** synthetic, waking exactly one extra execution.
- **Steer/queue/interrupt** (ports 4104/4105): **A–E PASS**. Steer was delivered
  at a step boundary (`inbox.delivered` before the next `step.started`) and
  drove exactly one request/execution; queue stayed inbox-only while the turn
  ran, was promoted after settle, and drove exactly one execution. Interrupt
  abandoned the stream in 56 ms; kill -9 recovery preserved the aborted step.
- **Permission `always` + restart + wildcard** (ports 4106/4107): **all checks
  PASS**. The `psv_` rule survived a real process restart (new PID, same DB) and
  was honored by both the tool-ask path and `POST /api/session/:sid/permission`
  (`effect:"allow"`, no pending); deleting it restored `ask` on both paths. A
  saved `*.env` rule covered `other/.env` and `config/.env`, not
  `config/.env.local`.
- **Manual compaction** (4132/4135): **4/4 PASS**. `POST /compact` wrote a single
  `compaction` row `status:"completed" | "failed"`, `reason:"manual"`, consumed
  the inbox row, produced no assistant turn, and a terminal provider 500 was
  attempted exactly once (no retry loop after 2 s).
- **Worktree** (4133, real git): refresh returned `[]` for a clean repo, listed
  a linked worktree exactly once, stayed idempotent across three refreshes, and
  healed after the worktree disappeared. A project rooted at a linked worktree
  excludes both the repository's main tree and its own checkout. Missing
  `projectID` is a 400; DELETE of an unregistered main path is an honest 404.
- **Observer repairs** (4100/4101): **5/5 PASS** (compact, switch_model,
  repost, restart_subagent, goal_done persisted before one `goal.updated`); no
  401s, `observer/check` 204. Guard probes: a catalog-unknown `switch_model`
  target is rejected without persisting it, and a repost arriving while a turn
  runs is skipped.
- **Siblings** (4112/4113): **8/8 PASS** with a steer-aware harness script. The
  unmodified old harness stalls because it scripts the provider off the last
  user message and assumed background completions arrive only at idle; the new
  intended behavior delivers them mid-turn as `Steer` (the fix), so the harness
  was adjusted, not the product.
- **UI (4096, read-only)**: context **1,024,000**; model picker lists and
  selects `DeepSeek V4.1 Flash Max`; settings → Models lists the model; the
  user's session page renders the 10-session tree (3 depth-1 + 6 depth-2) with
  no `shellID` TypeError. Only the known non-git worktree-refresh request noise
  appears in the console.

- **Pre-fix history (earlier builds).** **Real provider, real model**
  (`river/deepseek-ai/DeepSeek-V4.1-Flash-1017`):
  an implicit "spawn a subagent" prompt called `subagent` first and created a
  working child (tools, file effects, synthetic + `peer` delivery). With the
  user's verbatim wording the model explored for **167 s** before its first
  spawn; the reported session was interrupted at 113 s, before that point. The
  tool was always registered — the fix is discoverability: `agent` is optional,
  its schema names `general, explore`, the system prompt carries a delegation
  rule, and the `background` description states the configured default. The
  prompt now also says to spawn **before** exploration when the user asks.
- **Second real-model session** (`ses_e762e374…`): 1 build → 3 `general`
  (depth 1) → 6 `explore` (depth 2), all idle; 56 root assistant steps over
  15.8 min. It exposed three defects that are now fixed with tests:
  background results were `Steer` rows that the turn loop never promoted mid-turn
  (the root hit the 50-step limit before one of three child results arrived),
  `digest` truncated the child's final answer to 600 chars so the scribe refused
  to summarize, and a timeout left the child (and a pending permission ask)
  running. Fixed: step-boundary steer promotion, complete-final-answer digest,
  and timeout cancels the child and drops the ask.
- **Fake-provider binary harness** (ports 4097/4098, zero cost): spawn,
  nested depth 1–4 with policy rejection, observer tick → nudge delivery,
  SSE ordering/persist-before-publish, `kill -9` + restart durability — all
  pass. The observer-auth probe passes after the stored-credential fix.
- **Delivery modes**: `steer` is written to the transcript at admission and
  promoted at each step boundary; `queue` stays inbox-only until the running
  turn settles. A live pre-fix run showed a queued prompt visible to the
  running turn and answered twice; the admission split and step-boundary
  promotion are now covered by router-level tests.
- **Failure modes** (live, ports 4102/4103): background timeout, deleted child,
  child provider 500, permission-Ask child, exactly-once completion — all pass.
- **Observer repairs** (live, 4100/4101): compact_context, switch_model with
  escalation fallback, repost with pending guard, restart_subagent replay,
  goal_done persisted before a single `goal.updated` — all pass.
- **Siblings** (live, 4112/4113): roster, note wake, question/answer, SSE
  `subagent.peer.message`, `session_write`, disabled mode, deleted target — all
  pass.
- **Auth/forms/permissions** (4106): Basic auth + SSE 401/200, form
  create/reply/cancel/409/400, broker ask/allow/deny/evaluate — pass; `always`
  persistence was the one failure and is now implemented with tests.
- **Fork/revert/export/import/schedule/worktree/PTY** (4108/4109): 77/77 checks
  pass. Worktree refresh was importing the main working tree; fixed (excluded
  and self-healed).
- **MCP/LSP/plugin** (4110/4121): MCP connect/tools/resources/disconnect and
  LSP hover/diagnostics/reload pass; the plugin sidecar is not attached by the
  CLI (documented gap).
- **Manual compaction** (`POST /api/session/:sid/compact`) consumes its inbox
  row, writes a `compaction` message (`completed` or `failed`), and never
  retries a failed row. Compaction now publishes durable v1 lifecycle events
  after each commit (`session.compaction.started`, `session.compaction.ended`,
  `session.compaction.failed`); the ephemeral `session.compaction.delta` is
  still absent.
- **Background action**: `POST /api/session/:sid/background` now detaches a
  foreground subagent wait (the tool returns `status:"running"`, the parent turn
  continues, the child's final text arrives later as one synthetic message).
  Shell `background:true` remains unsupported (docs/12); the UI session page no
  longer throws `shellID` when a running tool has no metadata (`0004`).
- **UI**: model picker lists and selects the config-defined model again
  (`0003-model-release-unknown.patch`); context shows **1,024,000**; the
  10-node tree, settings tabs, goal chip and model switch match the API.
  Console noise is limited to the upstream goal RPC (404) and worktree refresh
  on non-git dirs.
- **Route matrix**: every documented route group answered truthfully; the
  remaining gaps 1–8 returned `501`/`503`/404 rather than faking success.
  Docs corrected for pending-only form lists, required `projectID` on
  `GET /api/worktree`, and OAuth/command connect returning `400` for unknown
  catalog methods.

## Hardening wave (2026-11-23)

Crate-scoped verification for this wave; the workspace total above is untouched
because no workspace-wide `cargo test` was run (parallel owners hold per-crate
lanes).

- **`escape-llm` retry defects (three, all proven before the fix).**
  1. `parse_retry_after("1e300")` **panicked** in
     `Duration::from_secs_f64`; now `Duration::try_from_secs_f64(..).ok()`
     returns `None` (`crates/escape-llm/src/retry.rs:131-145`).
  2. A past HTTP-date returned `Duration::MAX` instead of zero: the
     `saturating_sub` clamped to `i64::MIN` and the `u64` conversion fell back
     to `u64::MAX` (`18000000000000000000s` in the failing test). Now
     `if seconds > now { seconds - now } else { 0 }`
     (`crates/escape-llm/src/retry.rs:158-200`).
  3. The provider hint was capped at 15 minutes; `Timeouts::total` is unset by
     default, so one `stream()` could block for a quarter hour. The cap is now
     60 s (`crates/escape-llm/src/retry.rs:37`) and the hint is a floor, not a
     ceiling (`delay()`).
  Five unit tests in `retry.rs` and five HTTP tests in `crates/escape-llm/tests/stream.rs`
  (28 s honored in full, absent/malformed/absurd headers, HTTP-date, plus a
  non-retryable guard); crate suite 83 lib + 8 catalog + 15 quota + 14 stream.
  The premise that the header was unplumbed was wrong: it was parsed into
  `LlmError::Http` already (`client.rs:315-347`). The ~2 s retry cadence in the
  journal is one log per *observer tick* (`observer.tick_ms = 1000`,
  `min_interval_ms = 2000`), a separate defect that needs `escape-runtime`.
- **Observer repair receipts (both halves).** Engine:
  `Receipt::{Applied,Refused,Unconfirmed}`, bounded by `repair_ack_timeout_ms`;
  ten tests in `crates/escape-observer/tests/repair_receipts.rs`, of which three fail
  against the unmodified engine (`4 passed; 3 failed`). Producer:
  `RepairCommand` carries `reply: Option<RepairReply>` (a
  `oneshot::Sender<Result<RepairOutcome, String>>`), `ChannelExecutor::apply`
  awaits it, and `repair_worker.rs` answers with the runtime's real verdict; 17
  tests in `crates/escape-runtime/tests/observer_repairs.rs` (`r1`–`r6`). See gap 9.
- **Request reconstructability — landed and verified.** The payload
  (`crates/escape-types/src/payload/request.rs`) and the emitter
  (`crates/escape-runtime/src/turn/stream.rs:467-490`) both exist; four tests in
  `crates/escape-runtime/tests/runtime/request_envelope.rs` prove durability, zero
  added `session_message` rows, and replay equality. Contract:
  [17](17-interfaces.md#event-sessionrequestenvelope-escape-types-escape-runtime).
- **Real SIGKILL crash-recovery test: still absent.** Two separate things are
  easy to confuse here.
  - What *does* exist: `escape-testkit` sends a genuine `SIGKILL`
    (`kill -KILL` on the child's process group, `harness.rs:374-386`) but only in
    teardown (`stop`, `harness.rs:178-190`) and in one unit test that kills a
    `sleep` (`kill_tree_terminates_process_group_children`,
    `harness.rs:398-415`). No test kills the server and asserts recovery.
  - `crates/escape-testkit/tests/` does not exist, and the crash-safety tests that
    do exist inject stale rows and reopen SQLite (e.g.
    `crates/escape-store/tests/agentic.rs:467` `agentic_rows_survive_reopen`;
    `crash_recovery_repairs_rows_and_wakes_inbox`,
    `crates/escape-runtime/tests/runtime/turn_core.rs:1342`;
    `crash_recovery_settles_an_interrupted_background_child_once`,
    `crates/escape-runtime/tests/runtime/recovery.rs:199`).
  So `kill -9`-mid-turn recovery is exercised by a graceful `stop()`, not by a
  hard kill, which does not satisfy the AGENTS.md rule. Reported, not faked.
- **`session.execution.step_extended` is durable, the grant is not.** The event
  (`crates/escape-runtime/src/turn/mod.rs:40-59`, `DURABLE = true`) says a grant
  happened, but the grant itself lives only in the `run_steps` local
  `let mut grants: Vec<usize>` (`crates/escape-runtime/src/turn/run.rs:99`), which is
  never read back from the log. A restart rebuilds `cap` from `agent.steps`, so
  the extension is lost even though its event survives; the ceiling arithmetic
  (`budget::remaining_ceiling_with_policy(&grants, ..)`, `run.rs:128`) has no
  replay input. [29](29-step-budget.md#durability-and-replay) documents this as
  accepted rather than fixed. Not delivered; in flight in this wave.

## Remaining gaps (real, verified)

1. **Code Mode `execute`** — no JS sandbox or catalog; the tool is not
   registered.
2. **Image generation** — `/api/experimental/generate/image` (and
   `/generate/text`, `/generate/decisions`) answer `503`; no generator service
   is attached.
3. **Voice** — no STT/TTS routes or tools.
4. **Client-MCP tunnel** — `GET /api/experimental/client-mcp` is not registered;
   `POST /api/experimental/client-mcp/token` answers `503`.
5. **Plugin sidecar host/update** — the JSON-RPC sidecar exists in `escape-plugin`
   with its own tests, but the served CLI attaches only a bare
   `PluginRegistry::new()`; `plugin_host.command` is never started, so
   `GET /api/plugin` is empty and `/api/rpc/<namespace>` stays unavailable.
   `POST /api/plugin/update` answers `503` (no installer); GUI bundles are not
   loaded (`/api/plugin/gui` → 404).
6. **Full location reload** — `POST /api/location/reload` only rescans skills;
   the immutable `ConfigService` snapshot is not rebuilt, so config changes need
   a restart (`PATCH /api/experimental/config` sets
   `x-opencode-restart: required`). `PUT /api/config/models` no longer does: it
   publishes the committed block to the live `models` cell and answers
   `x-opencode-config-reloaded: models`, so the model policy applies to the next
   spawn/turn; only an external edit of the config file needs a restart.
7. **V1 import** — no upstream/V1 importer; `GET /api/experimental/migration/v1`
   answers `501`.
8. **Discovery server pass** — landed: `crates/escape-llm/src/catalog/discovery/`
   (19 tests) is called from `crates/escape-server/src/data/model/`
   (`apply_discovery_targets`, `apply_discovery_targets_skipping`,
   `discover_provider_models`) and from `crates/escape-cli/src/bootstrap/` at boot
   (cache only) and in the 6 h loop, so a provider other than
   `opencode-go`/`nous` gains its published ids without a `providers.<id>.models`
   overlay; `POST /api/model/refresh` runs the same pass. Covered by
   `crates/escape-server/tests/models_discovery.rs` (3). Workspace gate pending in
   this wave; the contract is in [17](17-interfaces.md#server-modules).
9. **Observer repair audit** — **CLOSED on both halves 2026-11-23.** Engine: the
   engine waits for a receipt and publishes `observer.repaired` (and the
   `observer_repair` row) only for `Ok(applied: true)`
   (`crates/escape-observer/src/engine/repair.rs:49-73`). `applied: false` is a
   refusal (`RepairFailed` notice, `ObserverRun::Rejected`); `Err` or no answer
   within `observer.repair_ack_timeout_ms` (default 5000) is unconfirmed
   (`RepairFailed`, `ObserverRun::Unavailable`). No answer is a failure, never a
   success. Producer: `type RepairReply = oneshot::Sender<Result<RepairOutcome,
   String>>` (`crates/escape-runtime/src/observer/repair.rs:16`), all seven
   `RepairCommand` variants carry `reply: Option<RepairReply>` (`:28-90`), and
   `ChannelExecutor::apply` (`:157-176`) sends the command, awaits the receiver,
   and maps a dropped channel to `ObserverError::Executor` — it can no longer
   answer `applied: true` at enqueue time. `observer_repair_loop`
   (`crates/escape-runtime/src/observer/repair_worker.rs:200-220`) takes the receipt
   and answers with `apply_repair_command`'s real verdict; `:226` documents that
   every skip path returns `Ok(applied: false)`. Proven by 17 tests in
   `crates/escape-runtime/tests/observer_repairs.rs` (`r1`–`r6` cover
   unknown-model, nothing-cancelled, missing-prompt, dropped-receipt and
   budget-without-turn refusals plus the confirmed success) and the 10 engine
   tests in `crates/escape-observer/tests/repair_receipts.rs`.
   Remaining, deliberately not invented: `RepairFailed` is still log-only in
   `BusObserverNotifier` (no `observer.repair.failed` event and no row), so a
   refused repair is visible in `observer/eval` rows and logs but not yet in the
   repair audit UI.

Snapshot capture is intentionally bounded, not a gap: only pre-write snapshots
of files inside the session directory are kept, each file is capped at 5 MiB,
and unreadable/non-regular/oversized files are recorded as skipped (revert and
diff leave those paths alone).

Also truthful by design (not bugs): media blobs are not served
(`/api/experimental/media/:hash` → 404), `POST /api/websearch` is not
registered, websearch providers list is empty, usage limits are `null`, and
`DELETE /api/debug/location`/`POST /api/debug/heap-dump` answer `501`.

## Notes for the next integration owner

- `Runtime` owns execution; the server must not execute model calls inline.
- Event ordering: persist (store) → publish (bus) → return HTTP. Never publish
  a terminal event before commit.
- Durable route events go through `data::events::publish_durable`; ephemeral
  notifications use `EventEnvelope::now` + `AppState::publish`.
- `escape-store` bodies are wire `Value`; do not add a second entity layer unless
  the JSON shape diverges.
- Optional fields are omitted, never `null`. Unknown routes under `/api` return
  JSON 404.
- A crate-level gate is `cargo fmt -p X`, `cargo clippy -p X --all-targets -- -D
  warnings`, `cargo test -p X`; the workspace gate runs once per wave.

## Known deviations / gaps (smaller)

- **One server per database:** `Store::open` holds an exclusive `<db>.lock` for
  the process lifetime; a second server on the same file fails with a conflict
  instead of racing boot recovery. Multi-process service on one DB is not a
  supported topology.
- **Recovered children settle as failed:** a background child repaired on boot
  is delivered to its parent once as `<subagent state="failed">`; it is not
  auto-resumed (the process-local watcher died with the old process).
- **Compaction keeps the tail:** completed compaction rows carry `keepID`;
  context assembly replays the active turn (or `compaction.keep.tokens` budget)
  after the summary.
- **Data directory separation:** The server's default SQLite path uses `$ESCAPE_DATA_DIR` or `<data>/escape-agent/escape.db` (or `opencode-rust.db` when `$OPENCODE_DATA_DIR` is explicitly specified), preventing schema collisions with upstream OpenCode installations.
- The upstream goal GUI plugin calls `POST /api/rpc/opencode.goal/get`; the
  server has no `opencode.goal` RPC namespace, so that request is a JSON 404
  (the plugin swallows it). Goals are served by `/api/experimental/goal` and the
  patched goal chip uses that route.
- Observer `inspect` still does not generate a digest and `retry_tool` is still
  a typed no-op. `cancel_tool` now acts: the runtime keeps a cancellation token
  per running tool call (`crates/escape-runtime/src/runtime/mod.rs:337-354`,
  `cancel_tool_call`) and the repair cancels exactly the targeted call(s),
  refusing when none is running. Cancelling a tool does **not** interrupt the
  turn or the other calls in the step, and it injects no synthetic message —
  the model sees the tool's own error result. Since 2026-11-23 a refused or
  unconfirmed repair can no longer be published as `observer.repaired` (see gap
  9). The other repair kinds act: compact, switch_model (with escalation
  fallback), repost (last user prompt + pending guard), restart_subagent
  (re-enqueue). `RepairFailed` is still log-only in `BusObserverNotifier` — a
  refused/unconfirmed repair is visible in the `observer/eval` rows and logs,
  not yet in the repair audit UI.
- A subagent spawn does not publish `session.created`; the tree panel updates
  on remount/`staleTime` (30 s) rather than live.
- `max_children_per_session` is enforced by policy plus the in-process spawn
  budget; the store insert itself is not a cross-process transaction.
- A sibling message storm is a hard `SiblingBudget` error, not a queue.
  Reply correlation exists: `talk` takes an optional `reply_to` message id and
  the peer row carries `metadata.replyTo`, which the timeline uses to pair an
  answer with its question. `request_reply` stays an advisory flag — nothing
  notifies the sender when the answer is written.
- `escape-types::SessionInfo.location` is `SessionLocation {directory, workspaceID?}`
  (exact wire) rather than `LocationInfo {directory, project, subpath?}`. Both
  are exported; the server uses the wire one.
- `ConfigPatch.shell` cannot express `null` (no-null rule); there is no clear
  path yet.
- `escape-tools` read media uses a base64 data URL in `content.uri` because the tool
  result has no byte channel; the runtime does not convert it to `media:` refs
  (and this server has no blob store anyway).
- `escape-tools` shell spills combined output to a temp file always; upstream only
  spills on truncation.
- Plugin JS sidecar is a bridge, not full Effect compatibility (docs/10 matrix).
- LSP auto-download is off by default (deliberate).
- No retention/maintenance sweep is implemented; rows accumulate (see
  `docs/03-storage.md`).
- `session.v1` import is rejected; only the v2 schema is read.

## Code Intelligence, Partitioned Subagents & LSP Precision

Verified workspace suite in that release wave (snapshot 2026-11-13, same commit `e8a2c1d6` as the 1,140 figure above; the two disagree and neither is current): **1,155 passed, 0 failed, 3 ignored** (1,152 unit/integration + 3 doctests passed; 3 pre-existing doctests ignored; `escape-tools`: 100, `escape-runtime`: 274 + 1 doctest, `escape-config`: 42, `escape-subagents`: 22, `escape-server`: 254), expanding the earlier 12-operation `code_map` engine above to 18 operations plus atomic symbol editing:

- `symbol_edit` tool in `escape-tools` (`replace` | `insert_before` | `insert_after` | `preview`) via `ripwire --mcp` with pure-Rust AST-span fallback, BOM/CRLF preservation, and unified diffs in `metadata.files`; preview calls map to `read` permission and skip snapshot/mutation tracking, while edits map to `edit` permission (including `symbol_edit` → `edit` config normalization in `escape-config`).
- Zero-noise post-edit radar (`oc_tools::code_map::collect_post_edit_radar`) and `oc_runtime::EditDiagnosticsHook` (`PostEditDiagnostics`) run on non-preview code mutations (`write`, `edit`, `patch`, `symbol_edit`) and append `<lsp_diagnostics>` / `<post_edit_radar>` only when actionable findings exist; `verify_on_stop` nudges include top radar blockers via `build_verification_nudge_with_radar`.
- `code_map` expanded with `pack_task`, `lego`, `slice`, `cochange`, `doc_drift`, `flags`, `quality` (`delta` | `dead_code` | `clones` | `hotspots` | `deps` | `seams`), `var`, `flow`, `depth`, `partitions` (2..16), and `precision` (`fast` | `scip` | `lsp` | `hybrid`) plus `ripwire --mcp --scip=<path>` support and `SemanticPrecisionOracle` (`tokio::task_local!` via `with_semantic_oracle`).
- `subagent` tool supports atomic `partitions` (2..16) parallel fan-out via `SpawnBudget::try_spawn_batch` (injecting `<shared_core>` + `<partition>` slices and `<subagent-partition>` aggregation) as well as manual `partition_index`/`partition_count`.
- `escape-server` (`LspEditDiagnosticsHook`, `LspSemanticOracle`) and `escape-cli` (`bootstrap.rs`) wire `LspSupervisor` directly into `Runtime` for live post-edit diagnostics and `lsp`/`hybrid` `code_map` precision.

## Verification & Development Flow

1. Review architecture and specifications in `docs/` before making API changes.
2. Verify interfaces and update `docs/17-interfaces.md`.
3. Run workspace verification suite:
   ```sh
   cargo fmt --all --check
   cargo clippy --workspace --all-targets -- -D warnings
   cargo test --workspace
   ```
4. Record behavior tests and update this verification log accordingly.


## Model policy, model health and the agent set (shipped)

- Model resolution order: `Call` → `Chain` (`models.chains.<agent>` else
  `models.chain`) → `Agent` (`agents.<id>.model`) → `Agent`
  (`subagents.agents.<id>.model`) → `Default` (`subagents.default_model`) →
  `Parent`. An explicit `model:` call argument always wins, even outside the
  chain: the chain is a routing preference order, never a visibility filter.
  `chain_for(role)` is the resolver for the roles that resolve a model through it —
  the spawn target (`crates/escape-runtime/src/subagent/spawn/prepare.rs:151`), the
  live turn's `agent_id` (`crates/escape-runtime/src/turn/stream.rs:156`), `scribe`
  (`crates/escape-cli/src/scribe.rs:164`), `observer`
  (`crates/escape-server/src/observer_host/mod.rs:158`) and `compaction`
  (`crates/escape-runtime/src/turn/compaction.rs:418-430`); a role without its own
  entry inherits `models.chain`.
- Compaction resolves its own chain: `compaction_candidates` returns
  `chain_for("compaction")` in order, then the turn's
  `turn.model_ref.to_reference()`, deduplicated by exact reference with the first
  occurrence kept (`crates/escape-runtime/src/turn/compaction.rs:418`).
  `COMPACTION_MAX_ATTEMPTS = 1` makes exactly one attempt; automatic model
  fallback is disabled (`policy.fallback().allows(kind)` always returns `false`),
  so a retired first entry is skipped without spending the attempt and a failed
  attempt is reported rather than switching models. The completed compaction row
  and the `session.compaction.ended` payload report the model that **actually
  produced** the summary, and `session.model` is never rewritten
  (`:105-115,345-355`). Preserved from before: one shortened retry on a
  context-window overflow on the same candidate, key cooling via
  `mark_compaction_key`, and single-row reuse — the
  `compaction` message is appended `status:"running"` and updated to `completed`
  in place rather than appended twice (`:124-150,349-361`). As before, no path
  spawns the ids `compaction`, `title` or `summary`.
  An unconnected chain candidate (catalog provider declares credential env names,
  no stored/environment credential, not hook-owned, not the session's own
  provider) is skipped the same way without spending the attempt, so the
  session's own model compacts instead of failing with a 401
  (`compaction_candidate_connected`, `turn/compaction/candidates.rs`; test
  `compaction_skips_an_unconnected_provider_and_uses_the_turn_model`). A manual
  inbox compaction marks the idle session busy via `mark_session_compacting` /
  `mark_session_compaction_idle` (`escape-store/src/session/patch.rs`), so its
  success or failure never replaces the session's durable `outcome` (test
  `failed_manual_compaction_preserves_the_last_execution_outcome`).
- Fallback: automatic model fallback is disabled — `FallbackPolicy::allows`
  always returns `false`. `models.fallback.on` / `max_hops` remain accepted in
  config and wire payloads for compatibility; `disabled_by_config()` reports
  which classes an explicit `on` omits, but no class now advances the chain.
  `"cooling down"` (every Antigravity account exhausted) classifies as
  `FailureKind::Quota` in `oc_llm::classify_provider_message`; after same-model
  key/account rotation fails, the typed error is surfaced without a model switch.
- Chat-picker visibility is `!models.hidden[ref] && providerConnected`, ordered
  favorites first, then chain index, then name
  (`ui/vendor/opencode/packages/app/src/providers/models/policy.ts`).
  `models.notes[ref]` is the only editable note (inline on the chain row and via
  the catalog indicator); `models.agent_notes` is read-only legacy shown as a
  badge. The Models tab never writes it, though `PUT /api/config/models` still
  accepts and merges it (`crates/escape-server/src/data/models_registry.rs:1235`).
- Spawn metadata: `model`, `modelSource`
  (`call|chain|agent|default|parent`), `quota`, and
  `rejectedModels: [{reference, source, reason}]`
  (`malformed|not_available|denied`, omitted when empty). Nothing is `null`.
- `FailureKind::ModelUnavailable` (`model_unavailable`) is classified by
  `oc_llm::classify_provider_message` and reported as a typed provider failure;
  it does not advance the chain. `oc_llm::ModelHealth` keeps the reporting table
  (24 h / 5 min / 60 s / 30 s for model-unavailable / quota / rate-limit /
  transport).
- `GET /api/models/registry` reports that table as the additive, optional
  `modelHealth[]` and per-model `unavailable` fields, omitted when healthy.
- The credential axis is separate and shipped: top-level `keyHealth:
  [{providerID, credentialID?, untilMs, kind, failures}]` on the same registry
  response, omitted when every key is healthy
  (`crates/escape-server/src/data/models_registry.rs:88-116`). A key entry only takes
  one key out of rotation for one provider; it never hides a model.
- Per-provider backup keys: `Store::credential_pool` orders `active DESC, id ASC`
  and `Store::set_credential_primary` moves the durable primary pointer. An
  in-flight turn rotates on the same model via `stream_model_attempts`
  (`MAX_KEY_ATTEMPTS = 8`) with per-key cooldowns from `oc_llm::KeyPool`, and
  publishes no `session.model.fallback`; after the pool is spent the typed
  failure is returned to the caller without a model switch (asserted by
  `all_keys_exhausted_fails_without_model_fallback` in `key_pool.rs`). Compaction
  cools but does not rotate. Tests:
  `crates/escape-runtime/tests/runtime/key_pool.rs` (4),
  `auth_failure_on_two_keys_does_not_advance_the_chain`
  (`tests/runtime/models_policy.rs:554`). Cooldowns are in-memory (cleared on
  restart); the primary pointer is durable.
- `GET /api/quotas` is non-blocking: it answers the cached snapshot immediately,
  including a cold cache, which returns HTTP 200 with an empty `providers` list.
  While a background refresh runs it sets `refreshing: true`
  (`skip_serializing_if = "is_false"`, so the field is omitted when false) and
  exactly one refresh is in flight at a time (`data/quotas/mod.rs:134-161`,
  `data/quotas/types.rs:24-25`). `?refresh=true` keeps the historical blocking
  behavior, and `POST /api/quotas/refresh` is blocking
  (`data/quotas/mod.rs:189`).
- `GET /api/quotas` reports each provider's `keys[]` (rotation order, `active`,
  `limited`, `cooldownUntilMs?`, `kind?`, `failures?`, `usedCostUsd`,
  `usedRequests`, plus optional per-key probe results `status?`, `fetchedAtMs?`,
  `cached?`, `windows?`, `balances?`, `spendSummary?`, `warnings?`, `error?`),
  omitted when the provider has no credential row. `usedCostUsd` / `usedRequests`
  reflect recorded assistant messages bearing `model.credentialID`.
- `PUT /api/config/models` is live: `ConfigService::set_models` updates the
  `models` cell the runtime re-parses per spawn/turn, so the response carries
  `x-opencode-config-reloaded: models` and **no** `x-opencode-restart`.
  `PATCH /api/experimental/config` still answers `x-opencode-restart: required`.
- Builtin agents, canonical order: `engineer` (primary, default), `architect`,
  `review`, `general`, `explore`, `ui`, `docs`, `organizer`, `foreman`, `heavy`,
  `compaction`, `title`, `summary` (the last three hidden). Aliases: `build` →
  `engineer`, `plan` → `architect`, `reviewer` → `review`, `builder` → `foreman`.

### Wave: Antigravity ACP control plane & core hardening (v0.4.0)

- **ToS-safe Antigravity ACP (`escape-antigravity::acp`, `escape-server`, `escape-cli`, UI).**
  Completed the full ACP control plane around official `agy acp` (see
  [doc 31](31-antigravity-acp.md)): symlink-aware `confine_path`,
  `write_text_file: false` capability default, isolated `--gemini-dir`
  profiles with env secret stripping and Linux CA discovery, explicit
  user-triggered installer (Google CLI manifest SHA-512 + ACP Registry SHA-256
  with ≥ 1.25 GiB free-space check and zip-slip/symlink safe `flate2` archive
  extraction), real-world `agy acp` update normalizer (`ReadRepair`,
  `update_steps` → plan, non-zero `run_command` → `failed`, `interaction_*` &
  `ask_question` sorting, pre-edit hunk placement), read-only symlink-safe
  `conversations/<id>.db` outcome watcher (`QUOTA_EXHAUSTED`, `VALIDATION_REQUIRED`,
  `INVALID_THINKING_SIGNATURE`, Go duration reset delays), explicit
  `agy usage --json` probe, `AntigravityAcpManager` multi-session reuse +
  `escape-agent mcp` bridge, `/api/antigravity/acp/*` (including `/profiles*`
  multi-profile pool management & cooldown rotation) + SSE/quota routes, CLI
  commands, and UI Settings/Providers, Quotas, Models, & Session Flag controls
  (`0010`), modularized cleanly under 500 lines per file.
- **Graded `SessionFlags`, `heavy` whole-file mode, & `organizer` fix (`escape-config`, `escape-tools`, `escape-runtime`, `escape-server`, UI).**
  Audited `organizer` coordinator placement/routing and fixed `max_depth` resolution
  so `metadata.maxDepth` overrides from `/complex <N>` / `/basic <N>` take effect
  rather than falling back to hardcoded limits; added 13th builtin `heavy` subagent
  (`steps = 120`, whole-file `read` without 48 KiB spill truncation); added structured
  `SessionFlags` (`GET`/`PUT /api/session/{sid}/flags`, `/complex`, `/basic`, `/heavy`,
  plus UI composer `SessionFlagsControl`, `Heavy` worker model card, and tree badges)
  allowing both `heavy` subagent gating and primary whole-file execution (`heavy.primary`).
- **Core wire/runtime hardening (`escape-llm`, `escape-mcp`, `escape-runtime`, `escape-server`).**
  Added magic-byte image MIME sniffing (`oc_llm::resolve_image_mime`) and SVG /
  unsupported-image attachment guards in `escape-server` prompt ingestion and
  `escape-runtime` transcript replay; deterministic `<= 64`-char SHA-256 suffixing on
  `oc_mcp::effective_name` so long `<server>_<tool>` names never fail provider
  tool-name validation; and strict separation of terminal HTTP `402` billing
  exhaustion from resetting HTTP `429` rate-limit/quota windows.

### Wave: Multi-key providers & quotas, deep ripwire support, UI rework, chat `tok/s`, & v0.5.1 hardening

- **Per-provider multi-key credentials & Quotas telemetry (`escape-llm`, `escape-store`, `escape-server`, UI).**
  Keyed `LlmClient::rate_limits` by `(provider_id, credential_slot)` with `credentialID` attribution so multi-key rate-limit headers stay isolated; added `Store::local_key_usage_windows` (`5h`/`24h`/`7d`/`30d`/`allTime`); surfaced `source`, `rateLimit`, `localUsage`, `envKey`, `opencode-go` partner fallback, ad-hoc key connect + `active: false` backup saving (`ApiAuthView`, inline `+ Add key`, per-key Rename/Remove/Make primary) in Settings -> Providers, Quotas & Usage, and `DialogUsage`.
- **Antigravity ACP persistence & multi-profile pool depth (`escape-antigravity`, `escape-server`, UI).**
  Persisted per-profile `auth_method` and quota cache (`acp-usage-cache.json`) across restarts, fixed `oauth-business` GCP config persistence in `auth_start`, added `refresh_all_usage()` across signed-in ACP pool profiles, cleared cached state on logout, and surfaced pool profile remaining % and refresh controls in UI.
- **Lanes cleanup & Context Boxes UI rework (`escape-store`, `escape-jobs`, `escape-server`, `escape-cli`, UI).**
  Added startup terminal job cleanup (`Store::delete_terminal_jobs`), `IN_MEMORY_TERMINAL_CAP`, and `POST /api/job/cleanup` (`DELETE /api/job/terminal`) + UI `Clear finished`; reworked Settings -> Project Boxes with persisted `Compact` / `Summary` / `Full detail` views, per-card disclosure, collapsible composer, and Edit/Copy/Delete.
- **Deep `ripwire 0.6.8` integration & transactional `symbol_edit(plan)` (`escape-tools`, `escape-config`, `escape-runtime`, `escape-cli`, skills).**
  Added `code_map` operations (`recall`, `pattern`, `safe_delete`, `pr_context`, `plan_lanes`, `exercises`, `layout`, `overview`) plus `adaptive`/`with_graph`/`sections` on `pack_task` and atomic multi-symbol `symbol_edit(operation="plan", dry_run=true|false)` via `--edit-plan` + native overlap-checked AST fallback, and wired structural navigation guidance across builtin prompts, ACP instructions, `escape-agent mcp` info, and `.opencode/skill/code-map-navigation/SKILL.md`.
- **Live & per-reply chat `tok/s` telemetry (`packages/session-ui`, `packages/app`, `packages/ui`).**
  Added `token-speed.ts` (`assistantOutputStats`, `turnTokenSpeed`, `formatTokensPerSecond`) rendering live generation throughput beside the working status strip and persisted output+reasoning `tok/s` badges in completed assistant response footers.
- **Core crate modularization (`<= 460` lines/file) & audit fixes (`13` workspace crates).**
  Split oversized Rust files in `escape-types`, `escape-config`, `escape-subagents`, `escape-jobs`, `escape-pty`, `escape-observer`, `escape-lsp`, `escape-mcp`, `escape-testkit`, `escape-store`, `escape-llm`, `escape-tools`, and `escape-antigravity`; fixed LSP `begin_spawn`/`sweep` slot race & double-release, `split_job` atomic rollback, MCP `SseDecoder` oversize discard + `405`/`501` probe flag + shutdown wake, Vertex inline SHA-256 cache keying, ACP lock poison unwinding + unique account temp files, and `ripwire_mcp` stderr ring-buffer tail retention.
