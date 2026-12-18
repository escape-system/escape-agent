# 15 — Performance and memory

Budgets are release gates, not aspirations. Every number is measured by
`oc-bench` on a Release build, warm cache, Windows 11 x64 and Linux x64.

CI runs the idle-RSS gate as a blocking step, so a PR that regresses that budget
fails the build. The remaining budgets are measured by `oc-bench` on demand and
are not yet wired as blocking gates. With a release server, `history.walk.p95`
still measures above its 2 ms budget (3.07 ms over 500 messages), so it is not a
green gate and is not reported as one.

## Budgets

| Metric | Budget | Measurement |
|---|---|---|
| Listen→`/api/info` 200 (warm) | ≤ 200 ms | `oc-bench startup` |
| Listen→ready (cold, first run) | ≤ 1 s | fresh data dir, no network |
| Idle RSS, no session, no LSP, no plugins | ≤ 60 MB | process working set after 60 s |
| Idle RSS, one active session | ≤ 80 MB | +20 MB |
| Per additional location (config/agents/skills cached) | ≤ 2 MB | 20 locations |
| Per session in memory | ≤ 250 KB | 100 sessions, no transcript cache |
| Session working set during a turn | ≤ 8 MB | 5k-message session |
| SQLite page cache | ≤ 32 MB | `cache_size=-32768` |
| SSE per subscriber | ≤ 64 KB | 4,096-frame ring of refs + current frame |
| SSE fanout CPU per event | ≤ 1 ms p95, 100 subscribers | synthetic bus test |
| Durable commit | ≤ 2 ms p95, ≤ 10 ms p99 | WAL, NORMAL |
| Ephemeral delta latency (provider→SSE) | ≤ 20 ms p95 | local echo provider |
| Startup network calls | 0 on critical path | trace assert |
| Idle CPU | < 0.5 % of one core | 5 min sample |
| History load per step | O(new rows), ≤ 2 ms p95 | 5k-message replay |
| LSP idle RSS | 0 when unused; ≤ 1 server default | `max_servers` |
| Plugin sidecar | 0 unless configured; ≤ 90 MB | configured/no plugins |
| MCP children | 0 until first use if `lazy_mcp`; ≤ 8 | config |
| PTY buffer | ≤ 1 MB/terminal, ≤ 16 exited retained | daemon |

## Mechanism map

| Problem | Mechanism |
|---|---|
| Upstream copies the 7.8 MB model catalog per location | one `Arc<Catalog>` globally; locations hold `Arc` + a small overlay |
| 55-service graph per location | `Location` is a plain struct: config snapshot, agent map, skill index, MCP handles; built lazily, ≤ 50 ms warm |
| Full transcript re-read per step | per-session watermark (`through_seq`) + decoded tail; only new rows are read |
| Every part re-serialized on each event | parts are written once at `*.ended`; ordinal diff only for changed rows |
| JSON per subscriber | serialize once to `Bytes`, fan out `Arc<Bytes>`/`Bytes::clone` |
| Per-delta DB writes | deltas are ephemeral; one transaction per durable event |
| Snapshot capture twice per step | capture once per step, reuse the tree id for diffs; no git call when nothing changed |
| npm/network at boot | no network in the critical path; catalog snapshot embedded; refresh in background |
| Eager MCP/LSP | lazy connect; bounded concurrency |
| Watcher explosion | ≤ 1 recursive watcher per config root, ≤ 256 file watches/location, TTL sweep |
| Search index rebuild every 10 s | incremental index, 4 MB/location cap, one shared worker |
| Resume storm | ≤ 8 concurrent resumes at boot, FIFO queue |
| Allocator fragmentation | `yimalloc` (`Yimalloc` global allocator) |
| Tokio oversubscription | worker threads `min(cores, 8)`, blocking pool only for SQLite/fs |

## Allocation rules (compiled code)

- No `.clone()` of a message/part/event payload on the hot path. Use `Arc` or
  move. A clone is acceptable only at a durable boundary.
- Streaming: read provider chunks into a reusable buffer; do not `format!` per
  delta; text deltas are `&str` slices appended to a `String` once.
- Serialize deltas directly into a pre-sized `Vec<u8>`; skip serialization for
  subscribers whose `types` filter excludes the event (check before encode).
- `serde_json::value::RawValue` for opaque config/persisted payloads: never
  parse what we only store and return.
- File reads: `read` tool streams into a bounded buffer; never load a 2 GB file
  to truncate it.
- Base64: encode only when the client did not negotiate `experimental-media-uri`.
- Avoid `spawn` per tool call for trivial tools; use the step `JoinSet`.
- Bounded everything: `HashMap` → `lru`/`moka` with a documented cap; no
  unbounded `Vec` keyed by session or event.

## Hot paths and their tests

| Path | Test |
|---|---|
| `POST /prompt` → first SSE delta | mock provider, 1 tool call, assert p95 |
| 50 concurrent SSE subscribers, 1k events | fanout CPU + RSS + overflow behavior |
| 5k-message session, 10 steps | history load time stays flat |
| 100 sessions idle, 1 active | RSS ≤ 80 MB |
| 20 locations | RSS delta ≤ 40 MB |
| Crash at every durable boundary | restart → no duplicate/missing events |
| 10k memory rows | FTS recall ≤ 3 ms |
| 8 subagents, 3 deep | observer tick ≤ 1 ms CPU (no LLM call) |
| LSP spawn/evict × 20 | no zombie processes, RSS returns to baseline |
| MCP server crash × 10 | no reconnect storm, tools drop once |

## Benchmark harness

- `oc-bench` is a separate binary in `escape-testkit`, not shipped.
- Fake provider: local HTTP server that streams deterministic chunks with
  configurable delays; no API keys in CI.
- `startup`: spawn with a temp data dir, poll `/api/info` every 1 ms, record
  first 200 and ready; run 20×, report p50/p95.
- `rss`: sample the OS counter (Windows `GetProcessMemoryInfo`, Linux
  `/proc/self/status`) after forced GC-equivalent (drop caches) and 30 s idle.
- `sse`: one process, N subscribers, emit M events, measure wall time and max
  RSS; assert the 4096 overflow closes exactly the slow subscriber.
- `history`: seed SQLite directly, then run steps through the fake provider.
- Results are stored as JSON and compared against `bench/baseline.json`; a >10 %
  regression fails unless the PR carries a `perf:` justification.

## What we will not do

- Cache full transcripts in RAM to hit latency; correctness across revert/fork
  and memory blowup are worse.
- Hold a SQLite connection across a provider call.
- Run the JS sidecar by default "just in case".
- Bundle an embedding model or a language server.
- Trade durability for speed on durable events (terminal events after commit).

## Measured

Measured 2026-11-01 with `oc-bench` on a Release build, Linux x86_64.

| Gate | Budget | Measured | Status |
|---|---|---|---|
| Idle RSS, no session, no LSP, no plugins (after 60 s) | ≤ 60 MB | 54.39 MB | PASS |
| Idle RSS, repeat run | ≤ 60 MB | 54.56 MB | PASS |
| Idle RSS, fresh release binary | ≤ 60 MB | 53.32 MB | PASS |

The documented condition is met. For reference, the long-lived production server
(pid 1112807, 213-message transcript, active sessions) sits at ~712 MB, which is a
different workload than the budget describes and is not the gate this table measures.

`oc-bench` is wired into CI as a blocking `idle-rss` gate. A measurement is only
comparable when it uses the documented condition: a freshly spawned server on a
temporary data directory with no session. Sampling a long-lived server that carries
a live transcript measures a different thing and must not be reported against this
budget.

## Web bundle

`ui/perf/check-dist-budget.mjs` runs in `ui/build.sh` after `ui/verify-dist.mjs` and fails the build when:

- any `*.map` file exists in dist;
- dist total exceeds 110 MiB;
- the entry chunk (`_assets/index-*.js`) exceeds 220 KiB gzip -9;
- `index.html` has more than 75 `rel="modulepreload"` links;
- the service-worker precache exceeds 3 MiB;
- `google.com/s2/favicons` appears in any `_assets/*.js`.

Measured 2026-11-07 (see `ui/perf/baseline.json`): dist 88,493,398 B (84.4 MiB), 0 maps,
entry gzip 201,297 B (197.1 KiB), 71 preloads, SW precache 1,447,817 B (1.38 MiB), 0 favicon hits.

Measured during Wave D (`bash ui/build.sh` after the Session Audit panel): **85.7 MiB total, 0 maps, 193.9 KiB entry gzip, 73 preloads, 1.38 MiB
service-worker precache** — within all budgets (110 MiB / 220 KiB / ≤75
preloads / 3 MiB). The added audit dialog is lazy-loaded (not in the entry
preload graph beyond its small chunk) and adds no dependency.

## Mission Runtime additions (P0–P2 shipped)

- Durable commit paths add only small indexed rows/projections in the existing
  transaction (one per durable event; ephemeral events write nothing);
  progress heartbeats are in-memory and throttled ≤ 1/s; WaitManager is
  in-memory per session.
- Mission ledger/delivery reads are bounded (plan nodes, unverified states,
  waits, open jobs/children, checkpoint rows, `list` cap 500); `mission_delivery`
  claims are a primary-key `INSERT OR IGNORE`.
- Session Audit (`GET /api/session/{sid}/audit`) is on-demand and bounded:
  recent lists ≤ 20, job/observer/mutation/verification scans ≤ 500 newest,
  per-session usage event scans ≤ 500 newest, tree scope ≤ 200 sessions, no
  mutable counter table, no full-history scan; manifest budget sampling runs
  only on demand. It adds no hot-path work to turns streaming.
- Safe deploy runs off the turn loop in a job worker; `deploy_run` phase writes
  are synchronous at transition boundaries (one row update + one ledger event +
  one ephemeral SSE frame); staging copy excludes `.git`/`target`/live+
  protected paths/DB sidecars and uses atomic same-filesystem rename.
- UI build/budget numbers are recorded above; `oc-bench` results are compared
  against `bench/baseline.json` with the same >10 % regression rule. Wave D
  reported no benchmark regression; full workspace gates are run by the fresh
  verifier after the docs commit (Wave C recorded 112 suites / 2,057 passed /
  2 ignored).
