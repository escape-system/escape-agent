# Mission runtime incident replay fixture

`incident.jsonl` is a **constructed, schema-faithful, anonymized** fixture. The
raw 16-hour / 52-session transcript from the reported incident is not available
in this repository, so the fixture was assembled from the incident shape in
`docs/34-mission-runtime.md` §1.1 and the current durable wire/projection
schemas (`policy.denied`, `verification.nudge`, `verification.recorded`,
`wait.*` `mission_event` rows, `observer_repair`, `session.node` tree ids).
It contains no real paths, prompts, user data, keys or hostnames.

## Anonymization

- Session/tree ids: `ses_fixture_root`, `ses_fixture_worker_1..3`
- Message id: `msg_fixture_assistant_001`
- Event/repair/verification ids: `evt_fixture_*`, `rep_fixture_*`, `ver_fixture_*`
- Tool call ids: `call_fixture_*`; wait ids: `wait_fixture_*`
- Repository root: `/anon/workspace`; session directory: `/anon/workspace`

## Record schema (one JSON object per line, `record` discriminator)

| `record` | Fields | Replayed into |
|---|---|---|
| `session` | `id`, optional `parentID`, `directory`, `agent`, `created` | `session_v2` + session tree (root + 3 children) |
| `message` | `id`, `sessionID`, `kind`, `created`, `data` | `session_message` (`append_message`) |
| `tool_inventory` | `sessionID`, `tools[]`, `created` | folded only: asserts core tools are listed |
| `policy_denial` | `id`, `sessionID`, `tool`, `action`, `resource`, `reasonCode`, `source`, `message`, `alternative`, `created` | durable `policy.denied` event -> `policy_denied` projection |
| `wait_registered` / `wait_detached` | `id`, `sessionID`, `waitID`, optional `toolCallID`, `created` | mission ledger `wait.registered` / `wait.detached` `mission_event` |
| `background_request` | `id`, `sessionID`, `waitID`, `detachedWaitIDs[]`, `noop`, `created` | mission ledger `wait.background_requested` `mission_event` |
| `verify_nudge` | `id`, `sessionID`, `repoRoot`, `snapshotHash`, `blockerKey`, `count`, `created` | durable `verification.nudge` event -> `verify_nudge` projection |
| `verification_recorded` | `id`, `sessionID`, `verificationID`, `repoRoot`, `snapshotHash`, `scope`, `command`, `source`, `status`, `exitCode`, `durationMs`, `created` | durable `verification.recorded` event -> `verification_record` projection |
| `observer_repair` | `id`, `rootID`, `targetID`, `kind`, `reason`, `argsHash`, `attempt`, `created` | `observer_repair` row (`record_repair`) |
| `tool_observation` | `sessionID`, `toolCallID`, `tool`, `state`, `progressed`, `progressCount`, `lastProgressAt`, `created` | folded only: progressing tools must not be observer-cancelled |

## Counts and expected incident shape

- 1 root session + 3 worker sessions (anonymized sample of the 52-session tree)
- 25 `policy_denial` records: 10 `live_path_protected/write`, 10
  `capability_not_in_profile/write`, 4 `complex_side_effect_denied/edit`,
  1 `protected_artifact/write`; every denial carries a non-empty alternative
- 3 `wait_registered`, 2 `wait_detached`, 5 `background_request` records:
  2 effective detaches (`noop:false`) + 3 duplicate/idempotent `noop:true`
  requests after the waits were already detached (raw no-op metrics remain > 0
  for the audit warning; after dedupe no effective no-op detach remains)
- 5 `verify_nudge` rows (one row reached count 3 -> one nudge loop) and
  3 wrapped passed verification records (`flock`, `timeout` + `bash -lc`,
  `xargs`)
- 6 `observer_repair` rows: 2 `notify`, 1 `steer`, 1 `checkpoint`,
  2 `cancel_tool` targeting only silent calls
- 3 `tool_observation` rows marking progressing builds/tools; none of the
  cancelled call ids match a progressing observation
- 2 `tool_inventory` rows listing all primary core tools
  (`read`, `glob`, `grep`, `code_intel`, `code_map`, `shell`, `job`, `lane`)

## Replay assertions (`crates/oc-server/tests/fault_injection/fault_replay_fixture.rs`)

The replay seeds a temp SQLite database from the JSONL, runs the real Session
Audit builder (`oc_runtime::audit::build_session_audit_report`, tree scope, fixed
`generated`, high-resource fake probe) and folds the records through the
incident checks:

- 0 capability-loss findings: inventories keep all core tools, no denial
  removes a core capability action, and every denial has a structured
  alternative
- 0 effective no-op detaches after dedupe (duplicate background requests for an
  already-detached wait are deduped); audit warning metrics still reflect the
  incident shape (`policy_denial_pattern`, `verify_nudge_loop`,
  `background_noop`, `observer_cancellations`)
- 0 progressing tools observer-cancelled (no `cancel_tool` target intersects a
  progressing `toolCallID`)
- deterministic repeated replay: identical report JSON and fold metrics
