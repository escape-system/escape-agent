# 05 — Subagents, siblings and build lanes

Upstream v2 already has a `subagent` tool (renamed from `task`) and a session
tree. It deliberately forbids nesting (depth default 1), gives children no way
to talk to each other, and only lets a parent write into a **direct** child.
This document replaces those limits with explicit policy.

## Session tree model

Every session row carries:

```
id, parent_id?, root_id, depth, role ('primary'|'subagent'|'coordinator'),
spawn_allowed, child_count, agent, model, status, title, location, project_id
```

- `root_id` and `depth` are written at creation; no ancestor walks in hot paths
  (upstream uses an ancestor walk for the depth check).
- `child_count` is incremented/decremented transactionally with session
  create/delete; deletion cascades to descendants (upstream behavior).
- `role` is a policy hint, not a security boundary by itself.
- **Coordinator peer placement & main-session worker attachment (`Role::Coordinator`)**:
  - When a non-coordinator caller spawns a `Role::Coordinator` (such as
    `organizer`), `subagent` defaults `spawn.attach` to `"peer"` (explicit
    `"peer" | "parent" | "child"`). The coordinator row sits at the same level
    as the caller (`parent_id = caller.parent_id`, `depth = caller.depth`,
    `root_id = caller.root_id`) with `metadata.peerID = caller.id` — so at root
    (`depth = 0`) `organizer` sits beside root with no `parentID`, while still
    belonging to the same `root_id` (shared tree context boxes, goals, and
    cascading delete when the caller is deleted).
  - When a `Role::Coordinator` spawns a worker subagent and has a logical parent
    (`peer_id` or `parent_id`), `subagent` defaults `spawn.attach` to
    `"parent"`. The worker row is created directly under the coordinator's
    logical parent (`parent_id = peer_id.or(parent_id)`, at `depth + 1` so even
    `/basic` `max_depth = 1` works) with `metadata.coordinatorID = coordinator.id`.
    Completions, failures, timeouts, crash recovery (`recover.rs`), `roster`
    watches, and worker `talk` escalations route to `coordinatorID` — keeping the
    main session unspammed while the coordinator acts as a persistent broker
    and delivers one consolidated synthesis back to its `peerID` / parent.

## Model selection

Resolution order, highest first:

1. `Call` — the `subagent` tool call's explicit `model` (`provider/id[#variant]`).
   When `model` is specified, **only** that reference is evaluated: if it is
   malformed, absent from the catalog, or denied by `models.quota`, the spawn
   refuses loudly with `ModelUnavailableError` and never falls back to another
   model. Chat-picker visibility comes from `models.hidden` plus provider
   connectivity ([13](13-ui.md)), not from chain membership.
2. When `model` is omitted: `Agent` (`agents.<id>.model`) → `Agent`
   (`subagents.agents.<id>.model`) → (for `organizer` only: first entry of
   `models.chains.organizer`) → `Default` (`subagents.default_model`) →
   `Parent` (the parent session's current model). `models.chain` /
   `models.chains.<agent>` does not override worker subagent spawns or perform
   fallback hopping.

Standalone roles `scribe`, `observer`, and `compaction` still consult
`chain_for(role)`. `organizer` also resolves a configured single model selection
from `models.chains.organizer[0]` when `agent.organizer.model` /
`subagents.agents.organizer.model` are unset (still with no automatic model
fallback). `compaction` resolves its configured `models.chains.compaction`
(else `models.chain`) entry or the turn's current model with a single attempt
(`COMPACTION_MAX_ATTEMPTS = 1`) and no automatic model fallback; the model it
reports on the completed compaction row and in `session.compaction.ended` is
the one that produced the summary (`crates/escape-runtime/src/turn/compaction.rs`).
A chain candidate whose catalog provider declares credential env names
(`provider.env`) but has no stored or environment credential — and is not owned
by an attached harness/transport hook — is skipped without spending the attempt
(the session's own provider is always attempted), so an unconnected
`models.chain` entry cannot wedge compaction on a 401 while the session's own
model works (`crates/escape-runtime/src/turn/compaction/candidates.rs`).

For omitted `model`, candidates are checked in hierarchy order with
`CandidateFilter.deny` removing quota-denied models variant-insensitively (quota
is tracked per `provider/id`, so denying a model denies every variant of it).
When `model` is explicitly passed, no fallback to lower-precedence sources is
attempted.

Resolution is `oc_subagents::resolve_model_with(.., filter:
Option<&CandidateFilter<'_>>)`; `CandidateFilter { chain, deny }` lets the runtime
express the preference order and hard denials without changing the signature used
by existing callers (`resolve_model` is the unfiltered entry point).
`ModelChoice { reference, source, skipped }` carries the provenance and the
rejects:

- `ModelSource` / `modelSource`: `call | chain | agent | default | parent`
  (the chain variant is `ModelSource::Chain`).
- `ModelSkip { reference, source, reason }`, with `SkipReason` /
  `rejectedModels[].reason`: `malformed | not_available | denied`.

An empty merged list is `ModelError::NoCandidate { chain }`. A non-empty list with
nothing usable is `ModelError::NoUsableCandidate { chain, skipped }`, whose
`Display` names every skipped reference with its reason and source
(`reference (reason, source), …`) plus the full ordered chain — no silent
downgrade and no spawn without a model.

The resolved coordinates are written to the session row at spawn time, and the
child's model is visible in `Session.Info.model` and in the subagent bar.

### Model selection and quota

The candidate list above is filtered by quota before anything is created:

- `models.quota.reserve_percent` keeps that share of a model's window in
  reserve; a model whose remaining budget is at or below the reserve is treated
  as exhausted for selection.
- `models.quota.window_hours` fixes the rolling window (default 5 h) the usage
  rollup (`GET /api/experimental/usage/models`) is compared against.
- `models.quota.default` applies `max_cost_usd`/`max_requests` to every model
  without an explicit `models.quota.models` entry; the per-model entry wins.
- Deny-on-exhaustion: an exhausted model is removed from the candidate list and
  recorded in `rejectedModels` with reason `denied`. The quota arithmetic that
  produced the denial stays in the tool error text (`quota_cost <used>/<limit>`,
  `quota_requests <used>/<limit>`).

### Spawn metadata

The `subagent` tool result metadata carries these fields (each omitted when
unknown — never `null`):

```jsonc
{ "sessionID": "ses_…", "status": "completed",
  "model": { "providerID": "google", "id": "gemini-3-pro" },  // + "variant" when the reference carried one
  "modelSource": "call|chain|agent|default|parent",
  "quota": { "providerID": "google", "remainingPercent": 91.6,
             "limited": false, "spendUsd": 0.42, "windowHours": 5 },
  "rejectedModels": [ { "reference": "anthropic/claude-opus-4-6",
                        "source": "chain", "reason": "not_available" } ] }
```

`model` is the resolved reference as an object: `providerID`, `id`, and
`variant` only when the configured reference carried a `#variant`. `modelSource`
is the winning `ModelSource` (`call | chain | agent | default | parent`).
`quota.providerID`, `quota.windowHours` and `quota.limited` are always present;
`quota.remainingPercent`/`quota.spendUsd` are omitted when the provider gives no
budget figure.

`rejectedModels` is present only when at least one candidate was skipped. Each
entry is `{ "reference", "source", "reason" }`: `reference` is the candidate
reference exactly as it appeared (`provider/id`, or `provider/id#variant`),
`source` is its `ModelSource`, and `reason` is

- `malformed` — not `provider/id[#variant]`;
- `not_available` — well-formed but absent from the catalog;
- `denied` — removed for this spawn: quota exhaustion, or a model the runtime
  currently holds unhealthy (`ModelHealth`).

Entries keep resolution order and are deduplicated by reference. The same shape
appears in the `NoUsableCandidate` tool error, per skip, plus the whole ordered
chain.

### Model health and the runtime fallback

- `oc_llm::classify_provider_message(&str) -> FailureKind` classifies a raw
  provider message (lowercase substring rules, first group wins: model
  unavailable, quota, rate limit, auth, invalid request, else `unknown`).
- When that classification is known, the runtime raises
  `LlmError::Failure { kind, message }` instead of the opaque
  `LlmError::Provider`, both in-band (`LlmEvent::ProviderError`) and on a
  pre-stream (stream-open) error, in `turn/stream.rs` and `turn/compaction.rs`.
  `Http { status: 429 }` keeps its existing retry-after behavior.
- `FailureKind::ModelUnavailable` (`model_unavailable`) is classified and
  reported, but automatic model fallback is disabled: no failure class advances
  the chain mid-turn. `models.fallback.on` and `max_hops` are accepted for wire
  compatibility only (`FallbackPolicy::allows` always returns `false`). A turn
  that fails after same-model key rotation surfaces the typed provider error to
  the caller without switching models (`crates/escape-runtime/src/turn/stream.rs`).
- `oc_llm::ModelHealth` remains shared with `AppState::model_health()` for
  explicit control-plane reporting; it no longer drives turn fallback.

`ModelHealth` is owned by `Runtime` (`Runtime::model_health()`), shared with
`AppState::model_health()` for the registry.

| Kind | Remembered for |
|---|---|
| `model_unavailable` | 24 h |
| `quota` | 5 min |
| `rate_limit` | 60 s |
| `transport` | 30 s |
| `auth`, `invalid_request`, `empty_response`, `unknown` | never marked |

Keys are variant-insensitive `provider/id` (lowercased, `.` folded to `-`), so
marking `Anthropic/Claude.Opus#high` also hides `anthropic/claude-opus`. An entry
expires at exactly `until_ms`, and reads prune expired rows. The resolver skips
unhealthy references (the runtime removes them from the available set and records
a `denied` skip), and `GET /api/models/registry` reports the same table via
`modelHealth` / per-model `unavailable` ([02](02-protocol.md)).

### Key rotation vs model fallback

Two independent axes, and they must not be confused:

- **Key rotation** happens on the *same* model. A provider may hold several
  credentials ([27](27-key-pool.md)); when one is exhausted (`auth`, `quota`,
  `rate_limit`, `transport`) the runtime retries the same model with the next
  key and reuses the same assistant row. It MUST NOT emit
  `session.model.fallback`; that event means the model changed
  (`crates/escape-types/src/payload/meta.rs:55`) and the runtime never publishes it
  automatically (`crates/escape-runtime/src/turn/stream.rs`).
- **Model fallback is disabled.** When every key — and, for Antigravity, every
  account — of the current model is exhausted, the last typed failure is
  surfaced to the caller. Model selection belongs to the caller; the
  `models.chain` / `models.chains.<role>` lists are preference order for the
  picker and standalone roles, never an automatic turn fallback path.

Classification is the same for both paths: `Resource has been exhausted (e.g.
check quota).` classifies as `FailureKind::Quota`, never `RateLimit`
(`crates/escape-llm/src/error.rs:87-98`, asserted at `:439`). Antigravity adds the
in-band rule: Cloud Code can report exhaustion inside a 200 SSE stream as
`{"error":{"message":…}}`, so the message, not the HTTP status, decides the
class. Such a frame is no longer fatal — `classify_in_band_error` maps it to
`StreamDecodeFailure::QuotaExhausted` (or `RateLimited`) and `in_band_or` turns
that into `SingleAttempt::RateLimited { status: 200 }`, which marks the serving
account and rotates to the next account on the *same* model
(`crates/escape-antigravity/src/stream.rs:253-272`,
`crates/escape-antigravity/src/gateway/stream.rs:122-146`; see
[26](26-antigravity-auth.md)). Only a frame with no account attribution stays
`StreamDecodeFailure::Fatal` with its verbatim provider text.

## Configuration

```jsonc
{
  "subagents": {
    "enabled": true,
    "default_agent": "general",
    "default_model": "anthropic/claude-sonnet-4-5",
    "max_depth": 3,                     // 1 reproduces upstream
    "max_children_per_session": 8,
    "allow_spawn": true,                // children may spawn
    "background_default": true,
    "digest_model": "anthropic/claude-haiku-4-5",
    "siblings": {
      "enabled": true,                  // sibling talk also requires an allow_peers grant
      "wake": true,                     // a peer message wakes an idle sibling
      "allow_parent": true,
      "max_messages_per_min": 20,
      "max_writes_per_min": 20          // session_write per sender; 0 denies all
    },
    "agents": {
      "explore": { "allow_spawn": false, "max_children": 0 },
      "organizer": { "model": "…", "role": "coordinator" }
    }
  }
}
```

Legacy `experimental.subagent_depth` is honored when `subagents.max_depth` is
absent; if both exist, `subagents.max_depth` wins and a config warning is
emitted. Upstream `agent.general`/`agent.explore` deny the `subagent` action by
default. This build keeps `explore` read-only (deny) and allows `general` to
spawn children subject to `subagents.max_depth`, `subagents.allow_spawn` and the
per-agent `subagents.agents.<id>.allow_spawn` override (explore disables it).
`subagents.timeout_seconds` (default 600) bounds both the foreground wait and
the background watcher; a child that never starts, dies, or is deleted settles
as `state="failed"` instead of hanging the parent.

## Tool contract

`subagent` (accepts the upstream field set; new fields optional):

```jsonc
{
  "agent": "general",
  "description": "short label shown in the tree",
  "prompt": "task text",
  "model": "provider/model#variant",   // optional
  "key": "cred_… | label | env",       // optional: pin credential for this child (main agent picks)
  "sessionID": "ses_…",                // continue a direct child / descendant
  "background": true,
  "role": "worker",                    // worker | coordinator
  "spawn": {
    "allow": false,
    "max_depth": 1,
    "attach": "parent"                 // optional "peer" | "parent" | "child"; coordinators spawn as "peer" and default worker spawns to "parent"
  },
  "allow_peers": ["ses_…"],            // optional explicit sibling/peer talk grants (root/coordinator/organizer only)
  "capabilities": [                    // optional delegated capability grants (P1 broker; strings or objects)
    { "action": "fs.write", "paths": ["crates/**"] }
  ],
  "lane": "build",                     // hint for the lane service
  "partitions": 3,                     // optional 2..16: graph-partitioned parallel fan-out
  "partition_index": 0,                // optional 0..15: single slice index when fan-out is manual
  "partition_count": 3                 // optional 2..16: paired with partition_index
}
```

When `partitions` (`2..16`, without `sessionID`) is supplied, `subagent` checks
policy + atomic `SpawnBudget::try_spawn_batch` upfront, partitions `prompt` across
disjoint call-graph slices (`ripwire --mcp` `explore(partition=N)` with cached
pure-Rust fallback), and spawns parallel child sessions—each receiving
`<shared_core>` plus its non-overlapping `<partition>` slice. Child session
metadata records `partition_index`, `partition_count`, and `partition_files`.
Background mode returns `{ status: "running", partitions: N, sessions: [...] }`;
foreground mode awaits all children concurrently and aggregates their
`<subagent-partition>` results in index order.

Output (tool result metadata; a background spawn or a foreground wait that was
detached returns immediately, a settled foreground child returns its result):

```jsonc
{ "sessionID": "ses_…", "status": "running" }     // child not settled yet
{ "sessionID": "ses_…", "status": "completed" }   // foreground, child settled
```

Model-visible envelope (`state` is the child's settled state):

```
<subagent sessionID="ses_…" state="completed">final text</subagent>
<subagent sessionID="ses_…" state="failed">final text</subagent>
```

When the child settled `completed` but exhausted its step budget, the state
stays `completed` and exactly one qualifier line is appended:

```
<subagent sessionID="ses_…" state="completed">partial text</subagent>
[step budget exhausted after N steps; result may be incomplete]
```

The parent-facing metadata then also carries `stepLimit: true` and `steps: N`.

The reported state comes from the child session's durable `idle_outcome`, read
through `pub(super) fn child_state(messages: &[Value], durable: Option<&str>) -> Option<&'static str>`
(`succeeded`→`completed`, `failed`→`failed`, `interrupted`→`cancelled`). The
durable row is authoritative; the idle message is consulted only for states the
row does not carry, and a failure from either source wins. `child_state` never
defaults to `completed`: no recorded outcome means the child is not known to
have settled, and callers must not read that as success. A child whose state is
`failed` or `cancelled` is returned as a tool **error**, so the parent publishes
`session.tool.failed` rather than `session.tool.success`; the error text is the
envelope and the metadata carries `sessionID`/`status`. A deleted child reports
`state="failed"` with metadata `status: "failed"`.

The parent sees **only** this text plus the tool metadata (`sessionID`,
`status`, the `model`/`modelSource`/`quota`/`rejectedModels` fields above, and
`stepLimit`/`steps` when the child hit its budget; background delivery uses
`childID`, `agent`, `state` and the same optional fields). Everything else
(tool calls, intermediate reasoning, costs) is retrieved on demand through
`digest`:

```jsonc
// digest tool
{ "session_id": "ses_…", "question": "Which tests failed and why?", "max_tokens": 300,
  "raw": false, "offset": 0, "limit": 20 }
→ LLM summary of the child transcript/tool results (cached by content hash), or
  deterministic paginated raw messages when `raw: true` (works even without a
  configured scribe/digest model).
```

`digest` uses `subagents.digest_model` (or the observer's digest model) when
`raw` is false, and is rate-limited per parent. Passing `raw: true` (with
optional `offset`/`limit`) provides a deterministic inspection fallback when no
scribe model is configured or exact lines are needed.

### Easy subagent model switching (`subagent_model`)

Root/primary sessions and coordinators can call `subagent_model` to switch
models (and/or credential keys) for existing subagents (idle or busy) and/or
set durable session-tree defaults (`metadata.subagentModelOverrides` on the
root session) for future spawns without sending fake prompts:

- `model`: exact `provider/id[#variant]` from `key_health`, `"self"` (copy the
  caller's active model), or `"default"`/`"clear"` (clear tree overrides).
  Unknown references return fuzzy suggestions from connected providers.
- `agent?`: optional role scope (`all`, `general`, `explore`, `heavy`, `ui`,
  `docs`, `organizer`, `foreman`).
- `session_ids?` / `apply_to_existing?`: switch existing non-archived
  subagents in scope immediately (busy subagents hot-reload their patched model
  on the very next step via `refresh_turn_instructions`, and emit
  `session.model.selected`).
- `models.restrict_coordinators` defaults to `false`: `models.chain` and
  `models.favorites` act strictly as preference ordering (never hiding
  connected providers/models in `key_health` or blocking coordinator selection)
  unless `models.restrict_coordinators: true` is explicitly opted in.

## Sibling communication

New tool `talk`:

```jsonc
{ "to": "ses_…", "kind": "note|question|answer", "text": "…", "request_reply": false,
  "topic": "conveyor" } // optional; required for organizer<->foreman (build|test|conveyor|deploy|verification|job)
```

Authorization is centralized in `SessionPolicy::can_message(from, to)` plus the
runtime harness rules (`subagent/rules.rs`):

| Case | Allowed |
|---|---|
| `to.parent_id == from.parent_id` (siblings) | when the sender's `subagent.allowPeers` grant matches the target (`ses_...`, `agent:<id>`, `group:<name>`, `*`), OR when `kind == "answer"` replies back to a peer whose `allow_peers` granted the replier; otherwise default deny `peer_messaging_denied` |
| `to.id == from.parent_id` (child reports up) and `siblings.allow_parent` | yes (workers with an active `coordinatorID` route to their organizer; if that coordinator is terminal `failed`/`interrupted`, escalation to root is permitted) |
| `to.parent_id == from.id` (down to own child) | yes |
| `from.role == coordinator` and `to` is in `from.coordinator_scope` | yes (strictly isolated per coordinator — Org A cannot write/message Org B's workers or sibling coordinators; managed sub-coordinators like class foremen keep `Role::Coordinator` scoped to their own descendants only; organizer↔foreman requires `topic`) |
| non-organizer subagent → foreman | deny `foreman_direct_denied` |
| anything else | **deny** `SiblingScopeError` |

Sibling subagent↔subagent talk requires an explicit organizer `allow_peers`
grant (`subagent.allowPeers` metadata; see "Harness orchestration rules").
Organizer↔foreman `talk`/`session_write` require the structured `topic`
argument (`build|test|conveyor|deploy|verification|job`; missing/invalid →
`conveyor_topic_required`); `job notify` from organizer/foreman is conveyor
work and allowed without topic. Worker → foreman is denied
`foreman_direct_denied`; worker messages route to their own organizer.
`allow_peers` grants peer `talk` messages only (`session_write` to a sibling
remains descendant/coordinator-only).

`coordinator_scope` is the subtree rooted at the coordinator's logical parent
(`peer_id` if present, otherwise `parent_id`; i.e., workers on that parent and
their descendants), fixed at spawn time and stored on the session.

Delivery: a `synthetic` inbox row (`metadata.source="peer"`) carrying
`sender_session_id`, `sender_agent`, `kind`, `messageID`, and optional `topic`,
`replyTo`, and `requestReply`; `peer` was an early inbox kind and legacy rows
are still promoted as `synthetic`, because the message union has no `peer` type.
The target gets a `<peer id="msg_…" from="ses_…" agent="…" kind="…" topic="…" reply_to="…" request_reply="true">text</peer>` block (optional attributes omitted when absent).
`session_write` also supports clean stop via `interrupt: true` with no `text`
(cancels execution without enqueueing a fake prompt) and non-interrupting
writes preserve active `subagent` completion watchers.
Peer messages are not user messages; they never inherit user permissions and
are marked `metadata.source="peer"` in the transcript. `siblings.wake=false`
delivers on the next turn instead of waking an idle sibling.

`roster` tool returns ids/status/titles only (accepts optional `wait_seconds` up
to 300s to wait until a running child settles or a `steer` inbox message arrives):

```jsonc
// input: { "wait_seconds": 60 } (optional)
{ "siblings": [...], "children": [...], "parent": {...} }
```

No transcript access through `roster`.

## Harness orchestration rules (shipped, commit `1a20e88`)

Frozen harness contract implemented in `escape-subagents/src/{spawn,message,node,error}.rs`,
`escape-config/src/flags.rs` + `agents/prompts.rs`,
`escape-runtime/src/subagent/{rules,allow_peers,talk,write,tree,spawn/**,flags}.rs`,
`subagent/roster/entries.rs`, `key_health/selections.rs` and
`escape-tools/src/key_health/mod.rs`; public wire/API contract in
[17](17-interfaces.md#harness-orchestration-rules-shipped-commit-1a20e88).

- **Root multiple organizers / per-class default:** root may open multiple
  organizer peer instances per class/phase (`spawn.attach = "peer"`, depth 0
  beside root, `metadata.peerID`). At Complex Level 4, the **default pattern**
  is one fresh `organizer` per distinct class/phase (for example Class A:
  research/code reading, Class B: implementation/edits, Class C: verification)
  to avoid context bloat; cross-class handoff goes strictly through the tree
  root's context boxes (`box_write`/`box_read`, scope `tree`). Continuing an
  existing `organizer` via `subagent(sessionID=...)` is reserved for follow-up
  waves within the same class.
- **No nested organizer:** organizer → organizer is denied for spawn, continue
  (agent/role changes) and partition expansion; an organizer also cannot promote
  a non-foreman agent to `role: "coordinator"`. Structured reason
  `organizer_nesting_denied` (alternative: delegate to root/parent coordinator;
  `SpawnForbiddenError`). Organizer → foreman with coordinator role remains
  allowed.
- **Organizer Level 4 gate:** organizer spawn/continue/partition requires
  `flags.complex.enabled && flags.complex.level >= 4`
  (`escape_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL = 4`,
  `ComplexFlag::allows_organizer()`); below it denial `organizer_level_required`
  (alternative "enable /complex 4 and open organizer from root",
  `SpawnForbiddenError`).
- **Multi-instance `foreman`, toggle, and no nesting:** the tree-wide
  `foreman_exists` singleton cap is removed. Multiple non-archived `foreman`
  sessions may coexist in one tree (for example one per class organizer via
  `coordinatorID`, or multiple root peers by lane/pipeline), while `escape-jobs`
  lane semaphores keep shared-target builds (`cargo:*`, `node:*`) and
  server-wide `restart`/`deploy` executions strictly serialized. Spawning or
  continuing `foreman` is gated by `flags.effective_foreman_enabled()` (auto:
  `false` at Basic / level 0, `true` at Complex L1–L4; overridable in
  `SessionFlags`); when disabled, spawn/continue denies `foreman_disabled`.
  A `foreman` cannot spawn or continue another `foreman`
  (`foreman_nesting_denied`). Partition expansion on `foreman` is allowed when
  `foreman` is enabled.
- **Root tool mode (`flags.rootTools`):** `SessionFlags` exposes a 3-way
  `rootTools` control (`full` | `readonly` | `orchestrator`; omitted = auto
  from `complex.level`: `full` at Basic/L1, `readonly` at L2–L3, `orchestrator`
  at L4). Manual overrides persist across level changes until reset to auto
  (`null`). `readonly` blocks direct mutation tools (`write`, `edit`, `patch`,
  `symbol_edit`) with `complex_side_effect_denied`. `orchestrator` keeps mutation
  tools returning `complex_side_effect_denied` and additionally blocks direct
  read/search/shell/lane execution tools and mutating `job` actions (allowing
  only `job` `status`/`list`/`wait` alongside orchestration, box, goal, skill,
  digest, and key-health tools) with `complex_orchestrator_tool_denied`.
- **Sibling talk default-deny + `allow_peers`:** sibling subagent↔subagent
  `talk`/peer messages are denied unless the sender's session metadata carries
  an explicit organizer grant. Spawn/continuation input `allow_peers` accepts
  `ses_...` (existing session in the same root tree), `agent:<id>` (configured
  agent) or `*`; only root/coordinator/organizer may set it; stored canonically
  as nested metadata `{"subagent":{"allowPeers":[...]}}` (reader also accepts
  legacy flat `subagent.allowPeers`); continuation may update it. Denial
  `peer_messaging_denied` (alternative "Ask your organizer to spawn you with
  allow_peers targeting X."). Child→own coordinator/organizer, parent/child and
  coordinator-scope rules are preserved; `allow_peers` grants peer `talk`
  messages only (`session_write` to a sibling stays descendant/coordinator-only).
- **Foreman direct + topic:** any non-organizer subagent → foreman
  `talk`/`session_write`/`job notify` is denied `foreman_direct_denied`
  (alternative "Message your organizer; organizer relays to foreman.").
  Organizer↔foreman `talk`/`session_write` requires the optional `topic`
  argument in `build|test|conveyor|deploy|verification|job`; missing/invalid
  denies `conveyor_topic_required`. Organizer/foreman `job notify` is conveyor
  work and allowed without topic; root→foreman needs no topic. Mid-way worker
  messages route to the worker's own organizer; the worker→physical-parent
  bypass denial remains.
- **Model/key visibility & runtime ownership:** `key_health(include_models=true)`
  returns `agentSelections` (`KeyHealthSelection {model, sessionID?,
  credentialID?, credentialLabel?, credentialSource?}`, never key material)
  resolved live for the latest organizer/foreman session per role with
  `agentModels` fallback (including `architect` and `review`), plus
  `sessionSelections` listing every non-archived `organizer`/`foreman` session
  in the tree (`title?`, `peerID?`, `coordinatorID?`, `model`, credential
  ids/labels). Model `quota` (`remainingPercent`, `remainingRequests?`,
  `reservePercent?` when `> 0`, `limited`) shares `QuotaPolicy::evaluate` with
  spawn-time checks. Uncurated models stay visible unless every subagent role
  has an allowlist, and per-role allowlist differences emit `allowedAgents`.
  Roster entries for organizer/foreman add `credentialID?`,
  `credentialLabel?`, `credentialSource?`. Prompts state the runtime owns
  default model/key resolution, waits/retries, budgets and completion routing;
  strict explicit-model and no-fallback invariants are unchanged. Full batch
  orchestration API was intentionally not added (residual).
- **Structured denials:** harness rules reuse `PolicyDenial` +
  `ToolState::Error.metadata.policy`, best-effort durable `policy.denied` v1
  and keep prefixes `SpawnForbiddenError`/`SiblingScopeError`/`WriteScopeError`
  with message suffix `[reason_code=<code>; <alternative.description>]`.
  Reason codes: `organizer_nesting_denied`, `organizer_level_required`,
  `foreman_disabled`, `foreman_nesting_denied`,
  `complex_orchestrator_tool_denied`, `peer_messaging_denied`,
  `foreman_direct_denied`, `conveyor_topic_required`. Tests: `escape-subagents/tests/policy/harness_rules.rs`,
  runtime `tests/runtime/subagents/{harness_rules,harness_talk}.rs`,
  `coordinator/harness_visibility.rs`, `escape-tools/src/key_health/tests.rs`.

## Spawning subagents from subagents

- At child creation: `depth = parent.depth + 1`; reject if
  `depth > subagents.max_depth`.
- `spawn_allowed` on the child = `parent.spawn_allowed && call.spawn.allow
  && agent allows subagent`. A tool call that violates it fails with
  `SpawnForbiddenError` before any session is created.
- `child_count` is checked against `max_children_per_session` (and per-agent
  override) under a transaction; concurrent spawns cannot exceed it.
- The depth/child limits are also enforced by the `subagent` tool wrapper, so a
  model cannot bypass them by calling the HTTP route (HTTP clients are trusted,
  tools are not).

## Writing into subagent sessions

`session_write` tool:

```jsonc
{ "session_id": "ses_…", "text": "…", "delivery": "steer|queue", "interrupt": false,
  "topic": "conveyor" } // required for organizer<->foreman writes
```

Allowed when `SessionPolicy::can_write(from, to)`:

- `to` is any descendant of `from` (not just a direct child);
- or `from.role == coordinator` and `to` is in scope;
- or `to == from` (self-note).

Denied for siblings, parents, and unrelated sessions. This is stricter than the
HTTP `POST /api/session/:id/prompt` route, which stays trusted (loopback +
password) for UI/CLI use.

Every write also consumes a per-sender `WriteBudget` (60 s fixed window,
`subagents.siblings.max_writes_per_min`, default 20) after `can_write` and
before any enqueue or interrupt, so `steer`/`queue` does not buy extra writes
and a refused write leaves no partial row. The budget is in memory: a restart
forgets every window, while inbox rows a write already produced stay durable.
Exhaustion is a structured tool error `BudgetError: rate limit reached (max
N/min); retry after M ms`; `max_writes_per_min: 0` denies every write.

## Build lanes: cargo contention protocol

The problem: N agents each run `cargo test` in the same target directory; cargo
serializes on its lock, agents block, turns stall, tokens burn.

### Mechanism (does not rely on the model cooperating)

1. **Command classifier** parses the shell command (`shell-words`, no shell
   evaluation), unwraps `env` (`-u`/`--unset`/`-C`/`-S`/`VAR=val`), `nice`,
   `timeout`, `stdbuf`, and recursive `sh|bash|zsh|dash -c` wrappers, and maps
   `cargo build|test|clippy|check|fmt|nextest|run|bench|doc`, `rustc`,
   `npm|pnpm|bun|yarn test`, `go test`, `pytest`, `python -m pytest|unittest`,
   `uv run`, `dotnet test`, `gradle`, `mvn` to a resource key:
   `cargo:<canonical workspace>`, `node:<workspace>`, etc. Workspace = nearest
   `Cargo.toml` with `[workspace]` or the package root.
2. **LaneService** owns named lanes with concurrency and queue policy
   (`LaneConfig::concurrency_for` resolves exact lane keys first, then prefix
   overrides such as `cargo` for `cargo:<ws>`). Defaults:
   `cargo:<ws>` = 1, `node:<ws>` = 1, `network` = 4, `gpu` = 1, `default` = 8.
3. The `shell` tool submits classified commands to a lane (after
   `shell_guard::check_shell_command`) and returns a **ticket**. No thread
   blocks; the tool reports progress and streams output when the ticket runs.
   `lane.wait` is an await on a channel with a deadline, returning `outputTail`
   and `outputTruncated` alongside ticket state.
4. **LLM Conveyor Coordinator (`foreman`, built-in `mode: "subagent"`, `role: "coordinator"`; legacy `builder` id alias) gets the `job` tool:**
   - `job(action="queue"|"schedule"|"status"|"list"|"wait"|"order"|"hold"|"release"|"merge"|"split"|"cancel"|"restart"|"notify")`
   - Supervises the conveyor belt (`cargo:*`, `node:*`, `network`, `gpu`, `restart`, `default`), holds/reorders/merges duplicate or batchable queued jobs, splits failing/coarse pipelines, schedules timers & dependency chains, coordinates safe bot self-restarts with boot wakeups, and notifies requester sessions upon completion (see [33](33-jobs.md)).
   - Read-only on source files (`edit`/`write`/`patch` denied); allowed `job`, `shell`, `read`, `glob`, `grep`, `code_intel`, `subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `box:*`, `external_directory`. Legacy alias `builder` normalizes to `foreman`.

   `lane.queue` coalesces identical work: when the caller supplies a non-empty
   `tree_rev` and the same `(lane, normalized command, cwd, tree_rev)` ticket is
   still queued or running, it returns that id with `subscribed: true` instead
   of creating a second ticket, and one run serves every subscriber. Terminal
   tickets are never reused, and a missing `tree_rev` always creates a distinct
   ticket. The `shell` tool computes `tree_rev` for `cargo:` lanes only, from
   the short `HEAD` plus the tracked-tree status, with a 500 ms per-probe
   budget; any git failure simply disables coalescing for that submission.
   Coalescing state is in memory, so a restart drops it but never drops a run:
   `LaneService::restore` replays queued rows in enqueue order, marks `running`
   rows failed with a restart reason, keeps terminal rows as history and
   resumes the id counter above every restored id. Terminal rows are only
   read, never re-published, so a boot cannot wipe `finished`/`output_path`,
   and the next id is always max seen + 1 (persisted ids are never reissued).
   A coalesced subscriber that times out must not cancel the shared run: it
   calls `LaneService::unsubscribe(id, session)`, which cancels only when no
   owner and no subscribers remain.
5. The main agent configures the coordinator and siblings through normal agent
   config and `subagent` calls; `organizer` and `foreman` are built-ins, not
   special code paths.
6. Rust specifics encoded in the built-in `rust-build-test` skill:
   - one `cargo` per target dir; parallel work only via distinct
     `CARGO_TARGET_DIR` or worktrees;
   - `cargo nextest` preferred, fallback `cargo test --no-fail-fast`;
   - `cargo check` before `clippy` before `test`; share `CARGO_BUILD_JOBS`;
   - never run `cargo clean` without the lane's exclusive ticket.

Lane correctness is enforced in Rust (semaphore + ticket table), so even an
agent that bypasses the coordinator cannot run two cargo jobs in one target
dir. The coordinator is the optimization layer, not the safety layer.

### Events and UI

- `job.queued|scheduled|held|started|merged|split|finished|cancelled|restarting|restart_resumed` (alongside compatible `lane.*` events).
- Composer pill `<SessionJobPill />` shows active/held/scheduled jobs and lane queue depth; Settings `Jobs` tab manages lane concurrency and live conveyor jobs.
- Session tree shows coordinator → workers with sibling links.

### Coordinator & Foreman Built-ins (`organizer`, `foreman`)

Both `organizer` (worker & key broker) and `foreman` (conveyor-belt & verification supervisor) default to `role: "coordinator"`. Across arbitrary workspaces without custom project templates, built-in **`foreman`** (`mode: "subagent"`, `role: "coordinator"`, read-only on source files; legacy `builder` id alias) handles serialized verification gates, job merge/split/hold/reorder supervision, scheduled tasks, and controlled self-restart.
The canonical built-in set is:
`engineer`, `architect`, `review`, `general`, `explore`, `ui`, `docs`,
`organizer`, `foreman` (`builder` legacy alias), `heavy`, `compaction`,
`title`, `summary`.

Canonical capability routing for every agent (mirrored in the builtin prompts at
`crates/escape-config/src/agents.rs`): context boxes are session-tree shared, not
private per-session notes, alongside durable `project`-scoped boxes for cross-session project knowledge; `engineer` reads and writes boxes,
`explore` only reads them. Multi-step work uses `goal_set`/`goal_update` with the
observer as the judge of completion, and durable progress notes go into a
`stable` box after each completed file or area. Load a matching skill with the
`skill` tool before a repeatable workflow and save new ones with `skill_write`.
**All builds, tests, clippy and fmt go through the `foreman`/`job` conveyor or
the `lane` tool directly — never parallel ad-hoc cargo from many agents**, with
one ticket per command, scoped `-p <crate>`, lock-protected target
dir and verbatim output tails. Subagents are for disjoint parallel work only:
respect depth and file ownership, use `roster(wait_seconds=...)` instead of
sleep polling, and use `talk`/box notes for peer communication. The spawn model
is `opencode-go/hy4-flash-free` unless the user explicitly approves a change.

## Failure modes

| Failure | Behavior |
|---|---|
| Child crashes mid-turn | Parent gets `<subagent state="failed">`; observer may `restart_subagent` |
| Parent dies | Children are interrupted (`reason:"shutdown"`); on boot each repaired child is settled to the parent as failed exactly once (no automatic resume; observers may `restart_subagent`) |
| Sibling message to a deleted session | Tool error `SessionNotFoundError`; sender is notified |
| Depth/child limit hit | Tool error before session creation; no partial state |
| Model unavailable | Resolution skips the entry; if nothing is usable, `NoUsableCandidate` names every skip with reason and source. A mid-turn provider failure is reported without switching models |
| Every chain model denied by quota | Spawn fails with a tool error naming each denied model and its reason; no child session is created |
| Sibling storm | `max_messages_per_min` per sender, after `can_message`; exhaustion is a tool **error** (`BudgetError: rate limit reached …`), not a queued warning |
| Write storm | `max_writes_per_min` per sender, consumed after `can_write` and before any enqueue/interrupt; exhaustion is the same structured `BudgetError` and no inbox row is written |
| Lane runner interrupted | On boot a `running` ticket becomes `failed` (`exit: -1`, restart reason); queued tickets replay, ids are never reused |

## Roster semantics (updated)

- Active status check: only `status == "busy"` is treated as active; `"completed"`, `"failed"`, `"interrupted"`, `"archived"`, `"suspended"`, and `"idle"` are settled terminal states.
- **Single completion delivery (no double parent wakeups)**: `Role::Coordinator` spawns/continues (`organizer`, `foreman`) enable `skip_if_peer_replied_since` on their watcher; if the coordinator already delivered an explicit `talk(kind="answer"|"note")` reply to its owner since launch/resume and then settles cleanly (`"completed"`), the watcher updates the child record without injecting a duplicate `<subagent state="completed">` wake. `talk` routing (`caller_owns_target`, `coordinator_reports_up`) recognizes both `parent_id` and `peer_id` relationships.
- **ACP-compatible tree lifecycle**: Under serialized harnesses (`antigravity-acp`, `serialize_prompts = 1`), asynchronous `background: true` spawns let the coordinator/root end its harness turn cleanly so queued child turns can acquire the ACP session lock, while the runtime & UI continue tracking `treeWorking` across `root`, `peerID` coordinators, `coordinatorID` workers, and pending `SessionStatus::Retry` schedules.
- `roster(wait_seconds=..., wait_all?, session_ids?)` snapshots active (`status == "busy"`) children (filtered to `session_ids` when supplied) and existing caller inbox ids on entry. When `wait_all` is `false` (default), it wakes as soon as any watched active session leaves `"busy"` OR a **new** unread inbox item arrives (`wakeReason`: `immediate | no_active_children | inbox | child_settled | timeout`). When `wait_all` is `true`, it keeps waiting quietly across child completions until **all** watched children have settled (`wakeReason: "all_settled"`), `wait_seconds` expires, or an urgent `steer` inbox message / child escalation arrives (preventing 0 ms busy-loops and eliminating repeated parent `roster` turns).
- Enriched `roster` entries include `status`, `parentID`, `peerID`, `depth`, `role`, `idleOutcome`, `idleReason`, `lastError`, `model`, `childCount`, `pendingInbox`, and `time`, alongside `counts`, `wakeReason`, and `settledIDs` on the outer response. No transcript body is exposed through `roster`.
- Main-agent / `organizer` `subagent(..., key=...)`: callers can select a specific provider key (`credentialID`, normalized label, or `"env"`) or pass `key: "auto"` to request automatic balanced healthy-key assignment across non-cooling credentials on the chosen provider. When `key` is omitted: if the parent's pinned `credentialID` is currently cooling down in `KeyPool`, OR if the parent has no pinned `credentialID` and multiple healthy keys exist on the provider, `resolve_spawn_credential` automatically balances across healthy non-cooling keys via `KeyPool::pick_balanced_credential` (preserving same-model key rotation without switching models); an active non-cooling parent `credentialID` under `ModelSource::Parent` stays sticky unless `key: "auto"` is requested. Subagent peer messages posted through `POST /api/experimental/subagent/:SID/message` use materialized inbox delivery (`enqueue_materialized`) just like `talk` and `session_write`, guaranteeing timeline persistence across reloads.
