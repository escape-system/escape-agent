//! Durable usage event aggregation (`session.step.ended`, mission budget
//! extensions, step-limit hits and compactions).

use std::collections::BTreeMap;

use escape_types::audit::{ContextAudit, SessionTokensAudit, StepsAudit, TokensAudit, UsageAudit};
use rusqlite::params;

use crate::db::Store;
use crate::error::StoreError;

use super::to_u64;

const STEP_TYPE: &str = "session.step.ended.1";
const EXTENSION_TYPE: &str = "session.execution.mission_step_extended.1";
const LIMIT_TYPE: &str = "session.execution.step_limit.1";
const COMPACTION_TYPE: &str = "session.compaction.ended.1";

const STEP_SQL_SINCE: &str = "SELECT COUNT(*), COALESCE(SUM(CAST(COALESCE(json_extract(data, '$.tokens.input'), 0) AS INTEGER)), 0), COALESCE(SUM(CAST(COALESCE(json_extract(data, '$.tokens.output'), 0) AS INTEGER)), 0), COALESCE(MAX(CAST(COALESCE(json_extract(data, '$.tokens.input'), 0) AS INTEGER) + CAST(COALESCE(json_extract(data, '$.tokens.output'), 0) AS INTEGER)), 0) FROM (SELECT data FROM event WHERE aggregate_id = ?1 AND type = ?2 AND created >= ?3 ORDER BY created DESC, id DESC LIMIT 500)";
const STEP_SQL_ALL: &str = "SELECT COUNT(*), COALESCE(SUM(CAST(COALESCE(json_extract(data, '$.tokens.input'), 0) AS INTEGER)), 0), COALESCE(SUM(CAST(COALESCE(json_extract(data, '$.tokens.output'), 0) AS INTEGER)), 0), COALESCE(MAX(CAST(COALESCE(json_extract(data, '$.tokens.input'), 0) AS INTEGER) + CAST(COALESCE(json_extract(data, '$.tokens.output'), 0) AS INTEGER)), 0) FROM (SELECT data FROM event WHERE aggregate_id = ?1 AND type = ?2 ORDER BY created DESC, id DESC LIMIT 500)";
const COUNT_SQL_SINCE: &str = "SELECT COUNT(*) FROM (SELECT id FROM event WHERE aggregate_id = ?1 AND type = ?2 AND created >= ?3 ORDER BY created DESC, id DESC LIMIT 500)";
const COUNT_SQL_ALL: &str = "SELECT COUNT(*) FROM (SELECT id FROM event WHERE aggregate_id = ?1 AND type = ?2 ORDER BY created DESC, id DESC LIMIT 500)";

impl Store {
    /// Durable event usage totals scoped to the session set.
    ///
    /// Each session/kind scan is capped at the newest 500 events.
    pub async fn audit_usage(
        &self,
        session_ids: &[String],
        since: Option<i64>,
    ) -> Result<UsageAudit, StoreError> {
        if session_ids.is_empty() {
            return Ok(UsageAudit::default());
        }
        let ids = session_ids.to_vec();
        self.read(move |conn| {
            let mut steps = StepsAudit::default();
            let mut tokens = TokensAudit::default();
            let mut context = ContextAudit::default();
            let mut per_session = BTreeMap::new();
            let mut by_session = BTreeMap::new();
            let mut step_stmt = conn.prepare(if since.is_some() {
                STEP_SQL_SINCE
            } else {
                STEP_SQL_ALL
            })?;
            let mut count_stmt = conn.prepare(if since.is_some() {
                COUNT_SQL_SINCE
            } else {
                COUNT_SQL_ALL
            })?;
            for session_id in &ids {
                let (count, input, output, peak) = match since {
                    Some(since) => {
                        step_stmt.query_row(params![session_id, STEP_TYPE, since], |row| {
                            Ok((
                                row.get::<_, i64>(0)?,
                                row.get::<_, i64>(1)?,
                                row.get::<_, i64>(2)?,
                                row.get::<_, i64>(3)?,
                            ))
                        })?
                    }
                    None => step_stmt.query_row(params![session_id, STEP_TYPE], |row| {
                        Ok((
                            row.get::<_, i64>(0)?,
                            row.get::<_, i64>(1)?,
                            row.get::<_, i64>(2)?,
                            row.get::<_, i64>(3)?,
                        ))
                    })?,
                };
                let (count, input, output, peak) =
                    (to_u64(count), to_u64(input), to_u64(output), to_u64(peak));
                if count > 0 {
                    steps.total += count;
                    per_session.insert(session_id.clone(), count);
                    tokens.input += input;
                    tokens.output += output;
                    by_session.insert(session_id.clone(), SessionTokensAudit { input, output });
                    context.peak_tokens = context.peak_tokens.max(peak);
                }
                for (event_type, target) in [
                    (EXTENSION_TYPE, &mut steps.extensions),
                    (LIMIT_TYPE, &mut steps.limit_hits),
                    (COMPACTION_TYPE, &mut context.compactions),
                ] {
                    let count = match since {
                        Some(since) => count_stmt
                            .query_row(params![session_id, event_type, since], |row| {
                                row.get::<_, i64>(0)
                            })?,
                        None => count_stmt.query_row(params![session_id, event_type], |row| {
                            row.get::<_, i64>(0)
                        })?,
                    };
                    *target += to_u64(count);
                }
            }
            steps.per_session = per_session;
            tokens.by_session = by_session;
            Ok(UsageAudit {
                steps,
                tokens,
                context,
            })
        })
        .await
    }
}
