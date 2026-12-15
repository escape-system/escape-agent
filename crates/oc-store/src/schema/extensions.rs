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
