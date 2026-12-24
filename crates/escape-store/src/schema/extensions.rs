/// Durable context boxes (`docs/25-context-boxes.md`).
///
/// A box belongs to a session tree (`root_id`), is addressed by `key` inside
/// it, and carries a `stable`/`temporary` lifetime. Compaction stamps
/// `time_expired` on `temporary` rows instead of deleting them, so the audit
/// trail survives while reads and the prompt index hide them by default.
pub(super) const CONTEXT_BOX: &str = r"
CREATE TABLE context_box (
  id TEXT PRIMARY KEY,
  root_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
  owner_session TEXT NOT NULL,
  key TEXT NOT NULL,
  title TEXT,
  description TEXT,
  kind TEXT NOT NULL CHECK (kind IN ('stable', 'temporary')),
  tags TEXT NOT NULL DEFAULT '[]',
  content TEXT NOT NULL,
  revision INTEGER NOT NULL DEFAULT 1,
  time_created INTEGER NOT NULL,
  time_updated INTEGER NOT NULL,
  time_expired INTEGER,
  deleted INTEGER NOT NULL DEFAULT 0,
  UNIQUE(root_id, key)
);
CREATE INDEX context_box_root_key_idx ON context_box(root_id, key);
CREATE INDEX context_box_root_live_idx ON context_box(root_id, deleted, time_expired);
";

pub(super) const CONTEXT_BOX_SCOPE: &str = r"
CREATE TABLE context_box_new (
  id TEXT PRIMARY KEY,
  root_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
  owner_session TEXT NOT NULL,
  scope TEXT NOT NULL DEFAULT 'tree' CHECK (scope IN ('tree', 'session')),
  key TEXT NOT NULL,
  title TEXT,
  description TEXT,
  kind TEXT NOT NULL CHECK (kind IN ('stable', 'temporary')),
  tags TEXT NOT NULL DEFAULT '[]',
  content TEXT NOT NULL,
  revision INTEGER NOT NULL DEFAULT 1,
  time_created INTEGER NOT NULL,
  time_updated INTEGER NOT NULL,
  time_expired INTEGER,
  deleted INTEGER NOT NULL DEFAULT 0
);
INSERT INTO context_box_new (
  id, root_id, owner_session, scope, key, title, description, kind, tags, content,
  revision, time_created, time_updated, time_expired, deleted
)
SELECT
  id, root_id, owner_session, 'tree', key, title, description, kind, tags, content,
  revision, time_created, time_updated, time_expired, deleted
FROM context_box;
DROP TABLE context_box;
ALTER TABLE context_box_new RENAME TO context_box;
CREATE INDEX context_box_root_key_idx ON context_box(root_id, key);
CREATE INDEX context_box_root_live_idx ON context_box(root_id, deleted, time_expired);
CREATE UNIQUE INDEX context_box_tree_key_uniq
  ON context_box(root_id, key) WHERE scope = 'tree';
CREATE UNIQUE INDEX context_box_session_key_uniq
  ON context_box(root_id, owner_session, key) WHERE scope = 'session';
CREATE INDEX context_box_root_scope_live_idx
  ON context_box(root_id, scope, owner_session, deleted, time_expired);
";

/// Durable reason for the last idle outcome. Distinguishes a user-initiated
/// stop from other interrupts so the observer does not resume a stopped
/// session. Internal only; never serialised onto the wire session shape.
///
/// Deliberately not part of `WIRE`: `0001_wire` is frozen because its checksum
/// is recorded in every existing database. Fresh databases get the column by
/// running `0001` and then this migration, so they reach the same shape.
pub(super) const SESSION_IDLE_REASON: &str = "ALTER TABLE session_v2 ADD COLUMN idle_reason TEXT;";

/// Partial covering index on assistant message timestamps so `model_usage`
/// and local quota rollups use a narrow range scan instead of walking the full
/// `session_message` table.
pub(super) const MESSAGE_ASSISTANT_TIME_IDX: &str = r"
CREATE INDEX IF NOT EXISTS message_assistant_time_idx
  ON session_message(time_created) WHERE type = 'assistant';
";

/// Extend `context_box` with durable `project` scope and reset legacy `memory`
/// / `memory_fts` tables now superseded by project-scoped context boxes.
pub(super) const CONTEXT_BOX_PROJECT_RESET_MEMORY: &str = r"
DROP TRIGGER IF EXISTS memory_fts_ai;
DROP TRIGGER IF EXISTS memory_fts_ad;
DROP TRIGGER IF EXISTS memory_fts_au;
DROP TABLE IF EXISTS memory_fts;
DROP TABLE IF EXISTS memory;

CREATE TABLE context_box_new (
  id TEXT PRIMARY KEY,
  project_id TEXT REFERENCES project(id) ON DELETE CASCADE,
  root_id TEXT REFERENCES session_v2(id) ON DELETE CASCADE,
  owner_session TEXT,
  scope TEXT NOT NULL DEFAULT 'tree' CHECK (scope IN ('tree', 'session', 'project')),
  key TEXT NOT NULL,
  title TEXT,
  description TEXT,
  kind TEXT NOT NULL CHECK (kind IN ('stable', 'temporary')),
  tags TEXT NOT NULL DEFAULT '[]',
  content TEXT NOT NULL,
  revision INTEGER NOT NULL DEFAULT 1,
  time_created INTEGER NOT NULL,
  time_updated INTEGER NOT NULL,
  time_expired INTEGER,
  deleted INTEGER NOT NULL DEFAULT 0,
  CHECK (
    (scope IN ('tree', 'session') AND root_id IS NOT NULL AND owner_session IS NOT NULL)
    OR (scope = 'project' AND project_id IS NOT NULL AND root_id IS NULL AND kind = 'stable')
  )
);
INSERT INTO context_box_new (
  id, project_id, root_id, owner_session, scope, key, title, description, kind, tags, content,
  revision, time_created, time_updated, time_expired, deleted
)
SELECT
  id, NULL, root_id, owner_session, scope, key, title, description, kind, tags, content,
  revision, time_created, time_updated, time_expired, deleted
FROM context_box;
DROP TABLE context_box;
ALTER TABLE context_box_new RENAME TO context_box;
CREATE INDEX context_box_root_key_idx ON context_box(root_id, key);
CREATE INDEX context_box_root_live_idx ON context_box(root_id, deleted, time_expired);
CREATE UNIQUE INDEX context_box_tree_key_uniq
  ON context_box(root_id, key) WHERE scope = 'tree';
CREATE UNIQUE INDEX context_box_session_key_uniq
  ON context_box(root_id, owner_session, key) WHERE scope = 'session';
CREATE INDEX context_box_root_scope_live_idx
  ON context_box(root_id, scope, owner_session, deleted, time_expired);
CREATE UNIQUE INDEX context_box_project_key_uniq
  ON context_box(project_id, key) WHERE scope = 'project';
CREATE INDEX context_box_project_live_idx
  ON context_box(project_id, deleted, key) WHERE scope = 'project';
";

/// Durable conveyor job table (`docs/33-jobs.md`). Stores queryable index
/// columns alongside canonical wire `payload_json` so optional/extensible fields
/// survive restarts cleanly without schema drift.
pub(super) const JOB: &str = r"
CREATE TABLE job (
  id TEXT PRIMARY KEY,
  kind TEXT NOT NULL DEFAULT 'command',
  lane TEXT NOT NULL,
  state_kind TEXT NOT NULL,
  queued INTEGER NOT NULL,
  run_at INTEGER,
  notify_session_id TEXT,
  payload_json TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS job_queued_idx ON job(queued DESC, id DESC);
CREATE INDEX IF NOT EXISTS job_state_idx ON job(state_kind, run_at);
CREATE INDEX IF NOT EXISTS job_lane_idx ON job(lane, queued DESC);
";

/// Persist observer goal wait timer deadlines across ticks and restarts.
pub(super) const GOAL_WAIT_STARTED: &str = "ALTER TABLE goal ADD COLUMN wait_started_ms INTEGER;";
pub(super) const GOAL_WAIT_UNTIL: &str = "ALTER TABLE goal ADD COLUMN wait_until_ms INTEGER;";

/// Durable verification ledger plus P0 checkpoint and mutation projections
/// (`docs/34-mission-runtime.md` §7.2, §7.3).
///
/// P0 stores the root/session id string in `mission_checkpoint.mission_id` and
/// `mutation_record.mission_id` until P1 introduces the `mission` table;
/// `mutation_record.actor_session_id` falls back to the session id and
/// `tool_call_id` to the empty string when the payload leaves them out.
pub(super) const VERIFICATION_LEDGER: &str = r"
CREATE TABLE verification_record (
  id TEXT PRIMARY KEY,
  created INTEGER NOT NULL,
  session_id TEXT NOT NULL,
  actor_agent TEXT,
  repo_root TEXT NOT NULL,
  snapshot_hash TEXT NOT NULL,
  scope TEXT NOT NULL,
  paths_json TEXT,
  command TEXT NOT NULL,
  recipe_id TEXT,
  job_id TEXT,
  tool_call_id TEXT,
  source TEXT NOT NULL,
  status TEXT NOT NULL,
  exit_code INTEGER,
  duration_ms INTEGER,
  failure_signature TEXT,
  event_id TEXT UNIQUE,
  mission_id TEXT
);
CREATE INDEX verification_repo_snapshot ON verification_record(repo_root, snapshot_hash, created);
CREATE INDEX verification_session_created ON verification_record(session_id, created);
CREATE INDEX verification_mission ON verification_record(mission_id);

CREATE TABLE verify_nudge (
  session_id TEXT NOT NULL,
  repo_root TEXT NOT NULL,
  snapshot_hash TEXT NOT NULL,
  blocker_key TEXT NOT NULL,
  count INTEGER NOT NULL,
  first_at INTEGER NOT NULL,
  last_at INTEGER NOT NULL,
  PRIMARY KEY (session_id, repo_root, snapshot_hash, blocker_key)
);

CREATE TABLE mission_checkpoint (
  id TEXT PRIMARY KEY,
  mission_id TEXT NOT NULL,
  session_id TEXT NOT NULL,
  trigger TEXT NOT NULL,
  step INTEGER,
  state_json TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX mission_checkpoint_mission_created ON mission_checkpoint(mission_id, created);

CREATE TABLE mutation_record (
  event_id TEXT PRIMARY KEY,
  mission_id TEXT NOT NULL,
  session_id TEXT NOT NULL,
  actor_session_id TEXT NOT NULL,
  tool_call_id TEXT NOT NULL,
  tool TEXT NOT NULL,
  action TEXT NOT NULL,
  repo_root TEXT NOT NULL,
  snapshot_hash TEXT NOT NULL,
  files_json TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX mutation_mission_repo_created ON mutation_record(mission_id, repo_root, created);
CREATE INDEX mutation_repo_snapshot ON mutation_record(repo_root, snapshot_hash);
";

/// Durable P1 mission/work ledger: missions, dense mission events, plan DAG
/// nodes, policy-denial audit rows and idempotent delivery claims
/// (`docs/34-mission-runtime.md` §5.1, §7.3).
///
/// Existing `0019_verification_ledger` tables (including `mission_checkpoint`,
/// `mutation_record` and `verification_record.mission_id`) are reused as-is.
pub(super) const MISSION_LEDGER: &str = r"
CREATE TABLE mission (
  id TEXT PRIMARY KEY,
  root_session_id TEXT NOT NULL,
  parent_mission_id TEXT,
  status TEXT NOT NULL,
  objective TEXT NOT NULL,
  constraints_json TEXT NOT NULL,
  capability_profile_json TEXT NOT NULL,
  budget_json TEXT NOT NULL,
  inbox_watermark TEXT,
  outbox_watermark TEXT,
  created INTEGER NOT NULL,
  updated INTEGER NOT NULL,
  version INTEGER NOT NULL DEFAULT 1
);
CREATE UNIQUE INDEX mission_root_active ON mission(root_session_id) WHERE status = 'active';
CREATE INDEX mission_parent ON mission(parent_mission_id);

CREATE TABLE mission_event (
  id TEXT PRIMARY KEY,
  mission_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  created INTEGER NOT NULL,
  kind TEXT NOT NULL,
  session_id TEXT,
  actor_session_id TEXT,
  repo_root TEXT,
  snapshot_hash TEXT,
  data_json TEXT NOT NULL,
  UNIQUE (mission_id, seq)
);
CREATE INDEX mission_event_mission_created ON mission_event(mission_id, created);
CREATE INDEX mission_event_kind_created ON mission_event(kind, created);

CREATE TABLE mission_plan_node (
  id TEXT PRIMARY KEY,
  mission_id TEXT NOT NULL,
  title TEXT NOT NULL,
  status TEXT NOT NULL,
  depends_on_json TEXT NOT NULL,
  owner_session_id TEXT,
  parent_id TEXT,
  created INTEGER NOT NULL,
  updated INTEGER NOT NULL
);
CREATE INDEX mission_plan_mission_status ON mission_plan_node(mission_id, status);

CREATE TABLE policy_denied (
  id TEXT PRIMARY KEY,
  mission_id TEXT,
  session_id TEXT NOT NULL,
  actor_agent TEXT,
  tool_call_id TEXT,
  tool TEXT,
  action TEXT NOT NULL,
  resource TEXT NOT NULL,
  reason_code TEXT NOT NULL,
  alternative_json TEXT,
  source TEXT NOT NULL,
  message TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX policy_denied_session_created ON policy_denied(session_id, created);
CREATE INDEX policy_denied_mission_reason ON policy_denied(mission_id, reason_code);

CREATE TABLE mission_delivery (
  idempotency_key TEXT PRIMARY KEY,
  mission_id TEXT NOT NULL,
  direction TEXT NOT NULL,
  session_id TEXT,
  ref_id TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX mission_delivery_mission ON mission_delivery(mission_id, created);
";

/// P2 safe deploy runs plus audit support indexes
/// (`docs/34-mission-runtime.md` §6.3, §7.4).
///
/// The design index columns `job(lane, queued_ms, started_ms)` and
/// `event(aggregate_id, kind, created)` do not exist in the shipped schema:
/// `job` stores `queued` as epoch ms while started time lives in `payload_json`,
/// and `event` names its kind column `type` (stored as `<kind>.<version>`).
/// The indexes below use the real columns and cover the same access paths;
/// docs reconcile to these exact definitions.
pub(super) const DEPLOY_AUDIT: &str = r"
CREATE TABLE deploy_run (
  id TEXT PRIMARY KEY,
  service_id TEXT NOT NULL,
  repo_id TEXT NOT NULL,
  artifact_path TEXT NOT NULL,
  target_path TEXT NOT NULL,
  artifact_digest TEXT NOT NULL,
  previous_target_path TEXT,
  rollback_path TEXT,
  phase TEXT NOT NULL,
  error TEXT,
  created INTEGER NOT NULL,
  updated INTEGER NOT NULL
);
CREATE INDEX deploy_run_service_created ON deploy_run(service_id, created);
CREATE INDEX deploy_run_phase ON deploy_run(phase);
CREATE INDEX IF NOT EXISTS job_audit_lane_queued ON job(lane, queued);
CREATE INDEX IF NOT EXISTS event_session_kind_created ON event(aggregate_id, type, created);
";

/// Durable automations and bounded run history (`docs/33-jobs.md`), plus the
/// partial root-session index for fast Home listing.
///
/// `automation.session_id` intentionally carries no foreign key so deleting a
/// session preserves its automations. Legacy `schedule` remains intact for
/// `/api/experimental/schedule`; compatible rows (valid JSON triggers/actions
/// without an active `remaining_runs` cap) are copied with `INSERT OR IGNORE`.
pub(super) const AUTOMATION: &str = r"
CREATE TABLE IF NOT EXISTS automation (
  id TEXT PRIMARY KEY,
  project_id TEXT NOT NULL,
  session_id TEXT,
  directory TEXT NOT NULL,
  name TEXT NOT NULL,
  trigger_json TEXT NOT NULL,
  tz TEXT NOT NULL,
  action_json TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'active' CHECK (status IN ('active', 'paused', 'done')),
  next_due_at INTEGER,
  expires_at INTEGER,
  run_count INTEGER NOT NULL DEFAULT 0,
  failures INTEGER NOT NULL DEFAULT 0,
  last_run_at INTEGER,
  last_message_id TEXT,
  last_outcome TEXT CHECK (last_outcome IS NULL OR last_outcome IN ('fired', 'late', 'skipped', 'disabled', 'failed', 'expired')),
  last_output TEXT,
  retry_at INTEGER,
  state_json TEXT,
  event_position_json TEXT,
  time_created INTEGER NOT NULL,
  time_updated INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS automation_project_idx ON automation(project_id);
CREATE INDEX IF NOT EXISTS automation_session_idx ON automation(session_id);
CREATE INDEX IF NOT EXISTS automation_active_idx ON automation(next_due_at) WHERE status = 'active';

CREATE TABLE IF NOT EXISTS automation_run (
  id TEXT PRIMARY KEY,
  automation_id TEXT NOT NULL REFERENCES automation(id) ON DELETE CASCADE,
  cause TEXT NOT NULL CHECK (cause IN ('scheduled', 'manual', 'event', 'resume')),
  started_at INTEGER NOT NULL,
  finished_at INTEGER,
  duration_ms INTEGER,
  outcome TEXT NOT NULL CHECK (outcome IN ('fired', 'late', 'skipped', 'disabled', 'failed', 'expired')),
  output TEXT,
  session_id TEXT,
  message_id TEXT,
  job_id TEXT
);
CREATE INDEX IF NOT EXISTS automation_run_auto_time_idx ON automation_run(automation_id, started_at DESC, id DESC);

CREATE INDEX IF NOT EXISTS session_root_time_idx ON session_v2(time_updated DESC, id DESC) WHERE parent_id IS NULL;

INSERT OR IGNORE INTO automation (
  id, project_id, session_id, directory, name, trigger_json, tz, action_json,
  status, next_due_at, expires_at, run_count, failures, last_run_at,
  last_message_id, last_outcome, last_output, retry_at, state_json,
  event_position_json, time_created, time_updated
)
SELECT
  CASE WHEN sc.id LIKE 'sch_%' THEN 'aut_' || substr(sc.id, 5) ELSE 'aut_' || sc.id END,
  s.project_id,
  sc.session_id,
  COALESCE(NULLIF(s.directory, ''), p.directory, ''),
  COALESCE(sc.name, sc.id),
  CASE
    WHEN json_valid(sc.when_json) AND json_extract(sc.when_json, '$.type') = 'in' THEN
      CASE
        WHEN sc.next_due_at IS NOT NULL THEN json_object('type', 'at', 'at', CAST(sc.next_due_at AS TEXT), 'tz', sc.tz)
        ELSE json_object('type', 'at', 'at', 'in ' || json_extract(sc.when_json, '$.in'), 'tz', sc.tz)
      END
    WHEN json_valid(sc.when_json) AND json_extract(sc.when_json, '$.type') = 'at' THEN
      json_object('type', 'at', 'at', json_extract(sc.when_json, '$.at'), 'tz', sc.tz)
    WHEN json_valid(sc.when_json) AND json_extract(sc.when_json, '$.type') = 'every' THEN
      json_object('type', 'every', 'every', json_extract(sc.when_json, '$.every'), 'tz', sc.tz)
    WHEN json_valid(sc.when_json) AND json_extract(sc.when_json, '$.type') = 'cron' THEN
      json_object('type', 'cron', 'cron', json_extract(sc.when_json, '$.cron'), 'tz', sc.tz)
  END,
  sc.tz,
  CASE
    WHEN json_valid(sc.action_json) AND json_extract(sc.action_json, '$.type') = 'prompt' THEN
      json_object(
        'type', 'prompt',
        'prompt', json_extract(sc.action_json, '$.prompt'),
        'to', json_object('session', sc.session_id)
      )
  END,
  sc.status,
  sc.next_due_at,
  sc.ends_at,
  sc.run_count,
  0,
  sc.last_fired_at,
  NULL,
  CASE
    WHEN sc.last_outcome IN ('fired', 'late', 'skipped', 'disabled', 'failed', 'expired')
      THEN sc.last_outcome
    ELSE NULL
  END,
  NULL,
  NULL,
  NULL,
  NULL,
  sc.time_created,
  sc.time_updated
FROM schedule sc
JOIN session_v2 s ON s.id = sc.session_id
LEFT JOIN project p ON p.id = s.project_id
WHERE (sc.remaining_runs IS NULL OR sc.status = 'done')
  AND CASE
    WHEN json_valid(sc.when_json) THEN
      (json_extract(sc.when_json, '$.type') = 'in' AND json_type(sc.when_json, '$.in') = 'text')
      OR (json_extract(sc.when_json, '$.type') = 'at' AND json_type(sc.when_json, '$.at') = 'text')
      OR (json_extract(sc.when_json, '$.type') = 'every' AND json_type(sc.when_json, '$.every') = 'text')
      OR (json_extract(sc.when_json, '$.type') = 'cron' AND json_type(sc.when_json, '$.cron') = 'text')
    ELSE 0
  END
  AND CASE
    WHEN json_valid(sc.action_json) THEN
      json_extract(sc.action_json, '$.type') = 'prompt'
      AND json_type(sc.action_json, '$.prompt') = 'text'
    ELSE 0
  END;
";

/// Lean FTS5 index for fast cross-session message search without scanning
/// hundreds of megabytes of `session_message` JSON blobs or patch diffs.
/// Created empty so boot migration takes < 1 ms; populated incrementally on
/// write and on demand via `escape-agent db doctor --reindex-fts`.
pub(super) const MESSAGE_FTS: &str = r"
CREATE VIRTUAL TABLE IF NOT EXISTS session_message_fts USING fts5(
  session_id UNINDEXED,
  message_id UNINDEXED,
  body,
  tokenize='unicode61'
);
";

/// Content-addressed compressed blob table (`flate2` deflate, SHA-256 keyed)
/// for deduplicating repeated diff patches across messages and forked sessions.
pub(super) const BLOB_STORE: &str = r"
CREATE TABLE IF NOT EXISTS blob_store (
  hash TEXT PRIMARY KEY,
  raw_bytes INTEGER NOT NULL,
  compressed_bytes INTEGER NOT NULL,
  data BLOB NOT NULL
);
";

/// Indexed FTS rowid mapping so message upserts and session truncation delete
/// by FTS5 `rowid` in O(log N) instead of scanning `UNINDEXED` columns, plus
/// indexes for unfiltered verification listing and terminal job retention pruning.
pub(super) const STORE_PERF_INDEXES: &str = r"
CREATE TABLE IF NOT EXISTS session_message_fts_map (
  session_id TEXT NOT NULL,
  message_id TEXT NOT NULL,
  fts_rowid INTEGER NOT NULL,
  PRIMARY KEY (session_id, message_id)
);
INSERT OR REPLACE INTO session_message_fts_map (session_id, message_id, fts_rowid)
SELECT session_id, message_id, rowid
FROM session_message_fts
WHERE session_id IS NOT NULL AND message_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS verification_created_id_idx
  ON verification_record(created DESC, id DESC);
CREATE INDEX IF NOT EXISTS job_state_queued_idx
  ON job(state_kind, queued);
";
