/// Wire-compatible tables from `docs/03-storage.md`.
pub(super) const WIRE: &str = r#"
CREATE TABLE project (
  id TEXT PRIMARY KEY,
  directory TEXT NOT NULL,
  canonical TEXT NOT NULL,
  name TEXT,
  icon TEXT,
  time_created INTEGER,
  time_updated INTEGER
);
CREATE INDEX project_directory_idx ON project(directory);

CREATE TABLE worktree (
  id TEXT PRIMARY KEY,
  project_id TEXT REFERENCES project(id) ON DELETE CASCADE,
  directory TEXT NOT NULL,
  canonical TEXT,
  branch TEXT,
  name TEXT,
  time_created INTEGER,
  time_updated INTEGER
);
CREATE INDEX worktree_project_idx ON worktree(project_id);

CREATE TABLE session_v2 (
  id TEXT PRIMARY KEY,
  project_id TEXT NOT NULL REFERENCES project(id) ON DELETE CASCADE,
  parent_id TEXT,
  root_id TEXT,
  depth INTEGER NOT NULL DEFAULT 0,
  role TEXT NOT NULL DEFAULT 'primary',
  spawn_allowed INTEGER NOT NULL DEFAULT 1,
  child_count INTEGER NOT NULL DEFAULT 0,
  fork_session_id TEXT,
  fork_boundary TEXT,
  directory TEXT,
  path TEXT,
  title TEXT,
  agent TEXT,
  metadata TEXT,
  permission TEXT,
  model TEXT,
  revert TEXT,
  summary_diffs TEXT,
  cost REAL NOT NULL DEFAULT 0,
  tokens_input INTEGER NOT NULL DEFAULT 0,
  tokens_output INTEGER NOT NULL DEFAULT 0,
  tokens_reasoning INTEGER NOT NULL DEFAULT 0,
  tokens_cache_read INTEGER NOT NULL DEFAULT 0,
  tokens_cache_write INTEGER NOT NULL DEFAULT 0,
  time_created INTEGER NOT NULL,
  time_updated INTEGER NOT NULL,
  time_busy INTEGER,
  time_idle INTEGER,
  time_viewed INTEGER,
  idle_outcome TEXT,
  time_compacting INTEGER,
  time_archived INTEGER,
  time_suspended INTEGER,
  resume_attempts INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX session_project_idx ON session_v2(project_id);
CREATE INDEX session_workspace_idx ON session_v2(directory);
CREATE INDEX session_parent_idx ON session_v2(parent_id);
CREATE INDEX session_time_idx ON session_v2(time_updated DESC, id DESC);
CREATE INDEX session_archived_idx ON session_v2(time_archived, time_updated DESC);

CREATE TABLE session_message (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
  type TEXT NOT NULL,
  seq INTEGER NOT NULL,
  data TEXT NOT NULL,
  time_created INTEGER NOT NULL,
  time_updated INTEGER NOT NULL,
  UNIQUE(session_id, seq)
);
CREATE INDEX message_session_type_seq ON session_message(session_id, type, seq);
CREATE INDEX message_session_time ON session_message(session_id, time_created, id);

CREATE TABLE session_part (
  message_id TEXT NOT NULL REFERENCES session_message(id) ON DELETE CASCADE,
  ordinal INTEGER NOT NULL,
  session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
  type TEXT NOT NULL,
  call_id TEXT,
  data TEXT NOT NULL,
  PRIMARY KEY(message_id, ordinal)
);
CREATE INDEX part_session_message ON session_part(session_id, message_id, ordinal);

CREATE TABLE session_inbox (
  id TEXT PRIMARY KEY,
  session_id TEXT NOT NULL REFERENCES session_v2(id) ON DELETE CASCADE,
  type TEXT NOT NULL,
  payload TEXT NOT NULL,
  delivery TEXT NOT NULL,
  enqueued_seq INTEGER NOT NULL,
  time_created INTEGER NOT NULL,
  UNIQUE(session_id, enqueued_seq)
);
CREATE INDEX inbox_delivery ON session_inbox(session_id, delivery, enqueued_seq);

CREATE TABLE event_sequence (
  aggregate_id TEXT PRIMARY KEY,
  seq INTEGER NOT NULL,
  owner_id TEXT
);

CREATE TABLE event (
  id TEXT PRIMARY KEY,
  aggregate_id TEXT NOT NULL REFERENCES event_sequence(aggregate_id) ON DELETE CASCADE,
  seq INTEGER NOT NULL,
  created INTEGER NOT NULL DEFAULT 0,
  type TEXT NOT NULL,
  data TEXT NOT NULL,
  UNIQUE(aggregate_id, seq)
);
CREATE INDEX event_aggregate_type_seq ON event(aggregate_id, type, seq);

CREATE TABLE blob (
  hash TEXT PRIMARY KEY,
  mime TEXT,
  bytes INTEGER,
  width INTEGER,
  height INTEGER,
  data BLOB NOT NULL,
  time_created INTEGER NOT NULL
);

CREATE TABLE blob_ref (
  session_id TEXT REFERENCES session_v2(id) ON DELETE CASCADE,
  message_id TEXT,
  hash TEXT REFERENCES blob(hash) ON DELETE CASCADE,
  seq INTEGER,
  PRIMARY KEY(session_id, message_id, hash)
);

CREATE TABLE instruction_entry (
  session_id TEXT REFERENCES session_v2(id) ON DELETE CASCADE,
  "key" TEXT,
  "value" TEXT,
  removed INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY(session_id, "key")
);

CREATE TABLE instruction_state (
  session_id TEXT PRIMARY KEY REFERENCES session_v2(id) ON DELETE CASCADE,
  epoch_start INTEGER,
  through_seq INTEGER,
  initial_values TEXT,
  current_values TEXT
);

CREATE TABLE permission_request (
  id TEXT PRIMARY KEY,
  session_id TEXT,
  action TEXT,
  resources TEXT,
  save TEXT,
  metadata TEXT,
  source TEXT,
  message TEXT,
  time_created INTEGER NOT NULL
);
CREATE INDEX permission_request_session_idx ON permission_request(session_id, time_created);

CREATE TABLE permission_saved (
  id TEXT PRIMARY KEY,
  project_id TEXT,
  action TEXT,
  resource TEXT,
  time_created INTEGER NOT NULL,
  time_updated INTEGER NOT NULL,
  UNIQUE(project_id, action, resource)
);

CREATE TABLE credential (
  id TEXT PRIMARY KEY,
  integration_id TEXT,
  label TEXT,
  "value" TEXT,
  active INTEGER
);

CREATE TABLE kv (
  "key" TEXT PRIMARY KEY,
  "value" TEXT NOT NULL
);
"#;
