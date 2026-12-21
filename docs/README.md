# escape-agent — Documentation

This directory is the source of truth for the Rust server port. It is written
before code on purpose: the port is large, and every design decision below has a
named owner, an invariant, and an acceptance check.

Upstream reference: `../opencode` (opencode v2 rewrite — `packages/{schema,core,
protocol,server,client,app}`). The port targets the **server** surface that the
web client, CLI and TUI consume over HTTP/SSE/WebSocket. TUI rendering is out of
scope; the TUI must keep working against our server.

## Read in this order

| # | Doc | What it locks down |
|---|-----|--------------------|
| 00 | [vision](00-vision.md) | Scope, non-goals, product requirements, budgets |
| 01 | [architecture](01-architecture.md) | Crate graph, processes, concurrency, data flow |
| 02 | [protocol](02-protocol.md) | HTTP routes, envelopes, SSE, events, errors, compat |
| 03 | [storage](03-storage.md) | SQLite schema, invariants, replay, crash recovery |
| 04 | [agent runtime](04-agent-runtime.md) | Turn loop, prompt assembly, compaction, retries |
| 05 | [subagents](05-subagents.md) | Models, siblings, spawning, writable sessions, lanes |
| 06 | [memory (retired)](06-memory.md) | Legacy memory crate removal; superseded by [25](25-context-boxes.md) |
| 07 | [skills](07-skills.md) | On-disk format, discovery, self-authored skills |
| 08 | [goals & observer](08-goals-observer.md) | Expectation contract, observer loop, repair |
| 09 | [MCP](09-mcp.md) | stdio/HTTP/WS transports, OAuth, tool mapping |
| 10 | [plugins](10-plugins.md) | Native host + JS sidecar, hooks, transforms, GUI |
| 11 | [LSP](11-lsp.md) | Lazy servers, diagnostics, tools, eviction |
| 12 | [tools](12-tools.md) | Tool contracts, expectations, truncation, lanes |
| 13 | [UI](13-ui.md) | Static hosting, settings extensions, subagent UI |
| 14 | [config & permissions](14-config-permissions.md) | Config keys, precedence, permission flow |
| 15 | [performance](15-performance.md) | Budgets, hot paths, allocation rules |
| 16 | [roadmap](16-roadmap.md) | Phases, parallel workstreams, acceptance |
| 17 | [interfaces](17-interfaces.md) | Landed public APIs, ownership, agent coordination |
| 18 | [status](18-status.md) | Live implementation snapshot and verification matrix |
| 19 | [agentic integration](19-agentic-integration.md) | Context-box/observer/subagents/lanes wiring plan |
| 20 | [engineering guide](20-handoff.md) | Architecture state, configuration, and verification |
| 21 | [grouping](21-grouping.md) | `metadata.group` label convention, rejected alternatives |
| 22 | [audit report](22-audit-report.md) | Verification audit, defect resolutions and regression tests |
| 23 | [release](23-release.md) | Tag-triggered builds, archive layout, version-must-match rule, local systemd deployment |
| 24 | [UI performance](24-ui-performance.md) | Served web client audit, budgets, measured hot paths |
| 25 | [context boxes](25-context-boxes.md) | Durable `tree`/`session`/`project` context boxes, tool surface, expiry |
| 26 | [Antigravity auth](26-antigravity-auth.md) | Native Google Antigravity OAuth, multi-account pool, Cloud Code gateway |
| 27 | [key pool](27-key-pool.md) | Backup keys per provider, pool ordering, cooldowns, rotation seam |
| 28 | [dsh alignment](28-dsh-alignment.md) | DeepSeek Harness invariant we adopted, mechanisms studied, what we declined |
| 29 | [step budget](29-step-budget.md) | Deterministic step-budget extension policy, grants, observability |
| 30 | [ToS-safe harness](30-tos-safe-harness.md) | Zero-ToS OAuth lock, Gemini/Vertex ADC, GCRA, affine budget, sandbox & MCP server |
| 31 | [Antigravity ACP control plane](31-antigravity-acp.md) | Official `agy acp` runtime as child, ACP client contract, no token extraction, operating discipline |
| 32 | [modular provider registry & rotation](32-modular-provider-registry.md) | Modular `escape-llm::registry` plugins, discovery variants, unified pipeline, organizer/ACP rotation |
| 33 | [job conveyor, foreman & self-restart](33-jobs.md) | `escape-jobs` conveyor belt, timers/deps, merge/split/hold, `foreman` coordinator, safe self-restart |
| 34 | [mission runtime](34-mission-runtime.md) | P0+P1+P2 shipped: secret guard, Wait Manager/background detach, verification ledger/async recipes, progress-aware repair, structured denials, durable mission ledger/checkpoints/recovery, capability broker/PDP, mission-aware step/compaction/retry continuity, workspace manifest + live-protected path protections, Safe deploy (`JobKind::Deploy`), Session Audit API/UI, fault-injection/replay suite |
| 35 | [Windows compatibility](35-windows-compatibility.md) | Path/dir contract, shells & process trees, `.cmd`/PATHEXT resolution, Windows AGY installer (proxy/TLS/retries/registry fallback/links/disk probe), CI status, end-user issues & troubleshooting |
| 36 | [self-update & exact resume](36-self-update.md) | Public GitHub Releases auto-updater, SHA256/origin verification, atomic binary+UI swap, watchdog auto-rollback, poison quarantine, and verbatim exact resume across update restarts |

## Rules that apply to every doc

- Wire compatibility is defined by `../opencode/packages/protocol/openapi.json`
  and `../opencode/packages/client/src/promise/generated/types.ts`, **not** by
  this prose. When they disagree, the generated types win and this doc is fixed.
- Optional fields are omitted, never `null` (Effect `optional()` semantics).
- IDs are prefixed strings (`ses_`, `msg_`, `evt_`, `prt_`, `req_`); IDs are
  opaque to clients and must never be re-derived except `evt_` → `msg_` for
  event-backed messages.
- No feature is "done" without a restart test: kill -9 the server mid-turn and
  verify recovery from durable state.
