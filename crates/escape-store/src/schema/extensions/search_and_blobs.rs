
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
