# Escape Agent documentation

Escape Agent 0.13.1 is a local coding-agent server (`escape-agent`) with a SolidJS web client in `ui/app`. User guides sit next to the design specs. Design docs remain the source of truth for implementation; when prose disagrees with the generated wire types, the types win and the doc is fixed.

## User guides

| Doc | What it covers |
|---|---|
| [Getting started](getting-started.md) | Build, serve, connect a provider, first session |
| [User guide](user-guide.md) | Agents, Complex levels, organizer, foreman, audit, Safe deploy |
| [Providers](providers.md) | Credentials, key pools, Fireworks, model policy |
| [Demos](demos.md) | Live Playwright clips and how to re-record them |

## Design specs

Read in this order when changing the server.

| # | Doc | What it locks down |
|---|-----|--------------------|
| 00 | [vision](00-vision.md) | Scope, non-goals, product requirements, budgets |
| 01 | [architecture](01-architecture.md) | Crate graph, processes, concurrency, data flow |
| 02 | [protocol](02-protocol.md) | HTTP routes, envelopes, SSE, events, errors, compat |
| 03 | [storage](03-storage.md) | SQLite schema, invariants, replay, crash recovery |
| 04 | [agent runtime](04-agent-runtime.md) | Turn loop, prompt assembly, compaction, retries |
| 05 | [subagents](05-subagents.md) | Models, siblings, spawning, organizer, writable sessions |
| 06 | [memory (retired)](06-memory.md) | Legacy memory crate removal; superseded by [25](25-context-boxes.md) |
| 07 | [skills](07-skills.md) | On-disk format, discovery, self-authored skills |
| 08 | [goals & observer](08-goals-observer.md) | Expectation contract, observer loop, repair |
| 09 | [MCP](09-mcp.md) | stdio/HTTP/WS transports, OAuth, tool mapping |
| 10 | [plugins](10-plugins.md) | Native host + JS sidecar, hooks, transforms, GUI |
| 11 | [LSP](11-lsp.md) | Lazy servers, diagnostics, tools, eviction |
| 12 | [tools](12-tools.md) | Tool contracts, expectations, truncation, lanes |
| 13 | [UI](13-ui.md) | Static hosting, settings, subagent UI, session flags |
| 14 | [config & permissions](14-config-permissions.md) | Config keys, precedence, permission flow, hot reload |
| 15 | [performance](15-performance.md) | Budgets, hot paths, allocation rules |
| 16 | [roadmap](16-roadmap.md) | Phases, parallel workstreams, acceptance |
| 17 | [interfaces](17-interfaces.md) | Landed public APIs, ownership, agent coordination |
| 18 | [status](18-status.md) | Live implementation snapshot and verification matrix |
| 19 | [agentic integration](19-agentic-integration.md) | Context-box/observer/subagents/lanes wiring |
| 20 | [engineering guide](20-handoff.md) | Architecture state, configuration, and verification |
| 21 | [grouping](21-grouping.md) | `metadata.group` label convention |
| 22 | [audit report](22-audit-report.md) | Verification audit and regression tests |
| 23 | [release](23-release.md) | Tag-triggered builds, archive layout, local deployment |
| 24 | [UI performance](24-ui-performance.md) | Served web client audit, budgets, measured hot paths |
| 25 | [context boxes](25-context-boxes.md) | Durable `tree`/`session`/`project` context boxes |
| 26 | [Antigravity auth](26-antigravity-auth.md) | Google Antigravity OAuth, multi-account pool |
| 27 | [key pool](27-key-pool.md) | Backup keys, pool ordering, cooldowns, rotation |
| 28 | [dsh alignment](28-dsh-alignment.md) | DeepSeek Harness invariants adopted or declined |
| 29 | [step budget](29-step-budget.md) | Step-budget extension policy |
| 30 | [ToS-safe harness](30-tos-safe-harness.md) | OAuth lock, Gemini/Vertex ADC, sandbox |
| 31 | [Antigravity ACP](31-antigravity-acp.md) | Official `agy acp` runtime |
| 32 | [provider registry](32-modular-provider-registry.md) | Modular `escape-llm::registry` plugins |
| 33 | [jobs](33-jobs.md) | Conveyor, foreman, self-restart |
| 34 | [mission runtime](34-mission-runtime.md) | Ledger, manifest, Safe deploy, Session Audit |
| 35 | [Windows](35-windows-compatibility.md) | Paths, shells, `.cmd` shims, AGY installer |
| 36 | [self-update](36-self-update.md) | GitHub Releases updater and exact resume |

## Rules that apply to every design doc

- Wire compatibility is defined by `../opencode/packages/protocol/openapi.json` and `../opencode/packages/client/src/promise/generated/types.ts`, not by this prose. When they disagree, the generated types win and this doc is fixed.
- Optional fields are omitted, never `null`.
- IDs are prefixed strings (`ses_`, `msg_`, `evt_`, `prt_`, `req_`). IDs are opaque to clients.
- No feature is done without a restart test: kill -9 the server mid-turn and verify recovery from durable state.
- Canonical names: crates `escape-*`, binary `escape-agent`, env `ESCAPE_*`, headers `x-escape-*`, config `escape.jsonc`.
