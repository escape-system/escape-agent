/// Additive tables for our own features (`docs/03-storage.md`).
pub(super) const ADDITIVE: &str = r"
CREATE TABLE goal (
  id TEXT PRIMARY KEY,
  root_id TEXT NOT NULL,
  objective TEXT NOT NULL,
  criteria TEXT NOT NULL,
  status TEXT NOT NULL,
  rounds INTEGER DEFAULT 0,
  stalls INTEGER DEFAULT 0,
  last_progress INTEGER,
  evidence TEXT,
  model TEXT,
  time_created INTEGER,
  time_updated INTEGER
);
CREATE UNIQUE INDEX goal_active_root ON goal(root_id) WHERE status = 'active';

CREATE TABLE observation (
  id TEXT PRIMARY KEY,
  root_id TEXT,
  session_id TEXT,
  tool_call_id TEXT,
  tool TEXT,
  why TEXT,
  expect_s INTEGER,
  intervene_s INTEGER,
  started INTEGER,
  settled INTEGER,
  state TEXT,
  outcome TEXT,
  parent_call TEXT,
  synthetic INTEGER DEFAULT 0
);
CREATE INDEX observation_root_active ON observation(root_id, state, started);

CREATE TABLE observer_repair (
  id TEXT PRIMARY KEY,
  root_id TEXT,
  target_id TEXT,
  kind TEXT,
  reason TEXT,
  args_hash TEXT,
  attempt INTEGER,
  time_created INTEGER
);

CREATE TABLE memory (
  id TEXT PRIMARY KEY,
  scope TEXT NOT NULL,
  scope_id TEXT,
  kind TEXT NOT NULL,
  text TEXT NOT NULL,
  tags TEXT NOT NULL DEFAULT '[]',
  importance INTEGER,
  confidence REAL,
  source TEXT,
  source_session TEXT,
  source_message TEXT,
  hash TEXT NOT NULL,
  created INTEGER,
  updated INTEGER,
  last_used INTEGER,
  uses INTEGER DEFAULT 0,
  deleted INTEGER DEFAULT 0,
  UNIQUE(scope, scope_id, hash)
);
CREATE VIRTUAL TABLE memory_fts USING fts5(text, tags, content='memory', content_rowid='rowid');

CREATE TABLE lane_ticket (
  id TEXT PRIMARY KEY,
  lane TEXT NOT NULL,
  command TEXT NOT NULL,
  cwd TEXT,
  priority INTEGER,
  owner_session TEXT,
  state TEXT,
  queued INTEGER,
  started INTEGER,
  finished INTEGER,
  exit_code INTEGER
);
";

/// Memory FTS sync (`docs/06-memory.md`). A separate migration so databases
/// created before memory support get the triggers and indices too.
pub(super) const MEMORY_FTS: &str = r"
DROP TABLE IF EXISTS memory_fts;
CREATE VIRTUAL TABLE memory_fts USING fts5(
  text, tags, content='memory', content_rowid='rowid', tokenize='unicode61'
);
CREATE TRIGGER IF NOT EXISTS memory_fts_ai AFTER INSERT ON memory BEGIN
  INSERT INTO memory_fts(rowid, text, tags) VALUES (new.rowid, new.text, new.tags);
END;
CREATE TRIGGER IF NOT EXISTS memory_fts_ad AFTER DELETE ON memory BEGIN
  INSERT INTO memory_fts(memory_fts, rowid, text, tags)
  VALUES ('delete', old.rowid, old.text, old.tags);
END;
CREATE TRIGGER IF NOT EXISTS memory_fts_au AFTER UPDATE OF text, tags ON memory BEGIN
  INSERT INTO memory_fts(memory_fts, rowid, text, tags)
  VALUES ('delete', old.rowid, old.text, old.tags);
  INSERT INTO memory_fts(rowid, text, tags) VALUES (new.rowid, new.text, new.tags);
END;
CREATE UNIQUE INDEX IF NOT EXISTS memory_scope_hash_idx
  ON memory(scope, coalesce(scope_id, ''), hash);
CREATE INDEX IF NOT EXISTS memory_scope_idx ON memory(scope, scope_id, deleted);
CREATE INDEX IF NOT EXISTS memory_importance_idx ON memory(importance DESC, updated DESC);
CREATE INDEX IF NOT EXISTS memory_last_used_idx ON memory(last_used);
INSERT INTO memory_fts(memory_fts) VALUES ('rebuild');
";

/// Project archival flag for the UI routes. Guarded so a fresh database whose
/// `project` table already carries the column still starts.
pub(super) const PROJECT_ARCHIVED: &str = r"
ALTER TABLE project ADD COLUMN archived INTEGER NOT NULL DEFAULT 0;
CREATE INDEX IF NOT EXISTS project_archived_idx ON project(archived, time_updated DESC);
CREATE INDEX IF NOT EXISTS project_time_idx ON project(time_updated DESC, id DESC);
";

/// Durable forms (`docs/02-protocol.md`, `/api/session/:id/form`). Unlike
/// upstream (in-memory with a ten-minute TTL) forms survive a restart, so a
/// pending question can still be answered after a crash.
pub(super) const FORM: &str = r"
CREATE TABLE form (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
  title TEXT NOT NULL,
  metadata TEXT,
  fields TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'pending'
    CHECK (status IN ('pending', 'replied', 'cancelled')),
  reply TEXT,
  cancel_message TEXT,
  time_created INTEGER NOT NULL,
  time_updated INTEGER NOT NULL
);
CREATE INDEX form_session_status_time
  ON form(session_id, status, time_created DESC, id DESC);
CREATE INDEX form_status_time ON form(status, time_created DESC, id DESC);
";

/// Lane ticket columns the wire `Ticket` needs beyond the original additive
/// table. Separate migrations so each `ALTER TABLE` has its own column guard.
pub(super) const LANE_TICKET_MESSAGE: &str = "ALTER TABLE lane_ticket ADD COLUMN message TEXT;";
pub(super) const LANE_TICKET_OUTPUT_PATH: &str =
    "ALTER TABLE lane_ticket ADD COLUMN output_path TEXT;";
pub(super) const LANE_TICKET_QUEUED_IDX: &str = r"
CREATE INDEX IF NOT EXISTS lane_ticket_queued_idx
  ON lane_ticket(queued DESC, id DESC);
";

/// Durable schedules (`docs/02-protocol.md`, `/api/experimental/schedule`).
/// `when_json` and `action_json` hold the wire `Schedule.When` /
/// `Schedule.Action` objects verbatim; `tz` is the resolved zone the trigger is
/// evaluated in.
pub(super) const SCHEDULE: &str = r"
CREATE TABLE schedule (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
  name TEXT,
  when_json TEXT NOT NULL,
  tz TEXT NOT NULL,
  action_json TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'active'
    CHECK (status IN ('active', 'paused', 'done')),
  next_due_at INTEGER,
  ends_at INTEGER,
  remaining_runs INTEGER,
  run_count INTEGER NOT NULL DEFAULT 0,
  last_fired_at INTEGER,
  last_outcome TEXT,
  time_created INTEGER NOT NULL,
  time_updated INTEGER NOT NULL
);
CREATE INDEX schedule_status_due_idx ON schedule(status, next_due_at);
CREATE INDEX schedule_session_idx ON schedule(session_id);
";

/// File snapshots captured before a write tool mutates a session file.
///
/// `seq` is the dense sequence number of the message the tool call belongs to,
/// so a revert boundary can find every snapshot taken at or after it. `existed`
/// records whether the path existed before the write; `skipped` marks a path
/// whose content could not be captured (unreadable or above the size cap).
/// `content` is the pre-write bytes, `NULL` when there was nothing to keep.
pub(super) const SNAPSHOT: &str = r"
CREATE TABLE snapshot (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
  message_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  tool_call_id TEXT NOT NULL,
  path TEXT NOT NULL,
  existed INTEGER NOT NULL,
  skipped INTEGER NOT NULL,
  content BLOB,
  time_created INTEGER NOT NULL
);
CREATE INDEX snapshot_session_seq_path ON snapshot(session_id, seq, path);
";
