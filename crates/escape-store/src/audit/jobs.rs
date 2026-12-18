//! Job state counts and queue-to-start lock-wait statistics.

use escape_types::audit::{JobAudit, LockWaitAudit, LongestWaitAudit};
use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlValue;

use crate::db::Store;
use crate::error::StoreError;

use super::{scope_cte, to_u64};

const SCOPE_JOB: &str = "(notify_session_id IN (SELECT id FROM scope) \
    OR json_extract(payload_json, '$.ownerSession') IN (SELECT id FROM scope) \
    OR json_extract(payload_json, '$.sessionID') IN (SELECT id FROM scope))";

impl Store {
    /// Job state counts and lock wait statistics bounded to tree sessions.
    ///
    /// Terminal job rows are pruned at boot (`delete_terminal_jobs`), so
    /// `failed`/`succeeded` reflect only retained rows.
    pub async fn audit_jobs(
        &self,
        session_ids: &[String],
        since: Option<i64>,
    ) -> Result<JobAudit, StoreError> {
        let Some((cte, base)) = scope_cte(session_ids) else {
            return Ok(JobAudit::default());
        };
        self.read(move |conn| {
            let mut args = base.clone();
            let since_sql = if let Some(since) = since {
                args.push(SqlValue::Integer(since));
                " AND COALESCE(json_extract(payload_json, '$.queuedMs'), queued) >= ?"
            } else {
                ""
            };
            let bound = format!(
                "SELECT id, lane, state_kind, queued, payload_json FROM job WHERE {SCOPE_JOB}{since_sql} ORDER BY queued DESC, id DESC LIMIT 500"
            );
            let counts_sql = format!(
                "{cte}, bound AS ({bound}) SELECT state_kind, COUNT(*) FROM bound GROUP BY state_kind ORDER BY state_kind ASC"
            );
            let mut audit = JobAudit::default();
            let mut stmt = conn.prepare(&counts_sql)?;
            let mut rows = stmt.query(params_from_iter(args.iter()))?;
            while let Some(row) = rows.next()? {
                let state: String = row.get(0)?;
                let count = to_u64(row.get(1)?);
                match state.as_str() {
                    "queued" | "scheduled" | "waiting_dep" | "held" | "pending_restart" => {
                        audit.queued += count;
                    }
                    "running" => audit.running += count,
                    "failed" => audit.failed += count,
                    "succeeded" => audit.succeeded += count,
                    _ => {}
                }
            }
            let waits_sql = format!(
                "{cte}, bound AS (SELECT id, lane, CAST(COALESCE(json_extract(payload_json, '$.queuedMs'), queued) AS INTEGER) AS queued_ms, CAST(json_extract(payload_json, '$.startedMs') AS INTEGER) AS started_ms FROM job WHERE {SCOPE_JOB}{since_sql} ORDER BY queued DESC, id DESC LIMIT 500) SELECT id, lane, queued_ms, started_ms FROM bound WHERE started_ms IS NOT NULL ORDER BY queued_ms ASC, id ASC"
            );
            let mut stmt = conn.prepare(&waits_sql)?;
            let mut rows = stmt.query(params_from_iter(args.iter()))?;
            let mut waits = Vec::new();
            let mut longest: Option<LongestWaitAudit> = None;
            while let Some(row) = rows.next()? {
                let id: String = row.get(0)?;
                let lane: String = row.get(1)?;
                let queued_ms: i64 = row.get(2)?;
                let started_ms: i64 = row.get(3)?;
                let waited = to_u64(started_ms.saturating_sub(queued_ms));
                waits.push(waited);
                if waited > 0
                    && longest
                        .as_ref()
                        .is_none_or(|best| waited > best.waited_ms)
                {
                    longest = Some(LongestWaitAudit {
                        job_id: id,
                        lane,
                        waited_ms: waited,
                    });
                }
            }
            let total: u64 = waits.iter().sum();
            let max = waits.iter().copied().max().unwrap_or(0);
            waits.sort_unstable();
            audit.lock_wait_ms = LockWaitAudit {
                total,
                max,
                p95: nearest_rank_p95(&waits),
            };
            audit.longest_wait = longest;
            Ok(audit)
        })
        .await
    }
}

/// Nearest-rank p95 over an ascending wait list (`ceil(0.95 * n) - 1`).
pub fn nearest_rank_p95(sorted: &[u64]) -> u64 {
    if sorted.is_empty() {
        return 0;
    }
    let n = sorted.len() as u128;
    let rank = ((95 * n).div_ceil(100)).max(1) as usize;
    sorted[rank.saturating_sub(1).min(sorted.len() - 1)]
}
