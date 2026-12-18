//! Bounded, indexed Session Audit queries (`docs/34-mission-runtime.md` §6.3).
//!
//! Every query is scoped to a bounded set of session ids (tree or single
//! session), applies the optional `since` epoch-ms cutoff where applicable and
//! returns at most 20 recent rows or an aggregate. Submodules hold the larger
//! verification, job and usage sections.

mod jobs;
mod usage;
mod verify;

use escape_types::PolicyAlternative;
use escape_types::audit::{
    BackgroundAudit, ObserverAudit, ObserverRepairsAudit, PolicyAudit, PolicyRecentAudit,
};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, params_from_iter};

use crate::db::Store;
use crate::error::StoreError;

/// One aggregated policy-denial pattern (`reason_code`, `tool`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PolicyPatternCount {
    pub reason_code: String,
    pub tool: Option<String>,
    pub count: u64,
}

/// Policy section plus pattern counts used by audit warnings.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PolicyAuditData {
    pub policy: PolicyAudit,
    pub patterns: Vec<PolicyPatternCount>,
}

const SCOPE_MISSION: &str = "(session_id IN (SELECT id FROM scope) \
    OR actor_session_id IN (SELECT id FROM scope) \
    OR ((session_id IS NULL OR session_id = '') \
        AND (actor_session_id IS NULL OR actor_session_id = '') \
        AND mission_id IN (SELECT id FROM mission WHERE root_session_id IN (SELECT id FROM scope))))";

pub(super) fn scope_cte(session_ids: &[String]) -> Option<(String, Vec<SqlValue>)> {
    if session_ids.is_empty() {
        return None;
    }
    let marks = vec!["(?)"; session_ids.len()].join(",");
    let values = session_ids
        .iter()
        .map(|id| SqlValue::Text(id.clone()))
        .collect();
    Some((format!("WITH scope(id) AS (VALUES {marks}) "), values))
}

pub(super) fn to_u64(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

pub(super) fn push_since(sql: &mut String, args: &mut Vec<SqlValue>, since: Option<i64>) {
    if let Some(since) = since {
        sql.push_str(" AND created >= ?");
        args.push(SqlValue::Integer(since));
    }
}

impl Store {
    /// Policy denial counts, reason breakdown, recent rows and patterns.
    pub async fn audit_policy(
        &self,
        session_ids: &[String],
        since: Option<i64>,
    ) -> Result<PolicyAuditData, StoreError> {
        let Some((cte, base)) = scope_cte(session_ids) else {
            return Ok(PolicyAuditData::default());
        };
        self.read(move |conn| {
            let mut args = base.clone();
            let mut sql = format!(
                "{cte}SELECT reason_code, COUNT(*) FROM policy_denied WHERE session_id IN (SELECT id FROM scope)"
            );
            push_since(&mut sql, &mut args, since);
            sql.push_str(" GROUP BY reason_code ORDER BY reason_code ASC");
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(args.iter()))?;
            let mut by_reason = std::collections::BTreeMap::new();
            let mut denials = 0_u64;
            while let Some(row) = rows.next()? {
                let count = to_u64(row.get(1)?);
                denials += count;
                by_reason.insert(row.get::<_, String>(0)?, count);
            }

            let mut patterns: std::collections::BTreeMap<(String, Option<String>), u64> =
                std::collections::BTreeMap::new();
            let mut args = base.clone();
            let mut sql = format!(
                "{cte}SELECT reason_code, tool, COUNT(*) FROM policy_denied WHERE session_id IN (SELECT id FROM scope)"
            );
            push_since(&mut sql, &mut args, since);
            sql.push_str(" GROUP BY reason_code, tool");
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(args.iter()))?;
            while let Some(row) = rows.next()? {
                let code: String = row.get(0)?;
                let tool: Option<String> = row.get(1)?;
                let tool = tool.filter(|value| !value.is_empty());
                *patterns.entry((code, tool)).or_default() += to_u64(row.get::<_, i64>(2)?);
            }

            let mut args = base.clone();
            let mut sql = format!(
                "{cte}SELECT reason_code, action, resource, tool, alternative_json, created FROM policy_denied WHERE session_id IN (SELECT id FROM scope)"
            );
            push_since(&mut sql, &mut args, since);
            sql.push_str(" ORDER BY created DESC, id DESC LIMIT 20");
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(args.iter()))?;
            let mut recent = Vec::new();
            while let Some(row) = rows.next()? {
                let alternative_json: Option<String> = row.get(4)?;
                recent.push(PolicyRecentAudit {
                    reason_code: row.get(0)?,
                    action: row.get(1)?,
                    resource: row.get(2)?,
                    tool: row.get(3)?,
                    alternative: alternative_json
                        .and_then(|raw| serde_json::from_str::<PolicyAlternative>(&raw).ok()),
                    created: row.get(5)?,
                });
            }
            Ok(PolicyAuditData {
                policy: PolicyAudit {
                    denials,
                    by_reason,
                    recent,
                },
                patterns: patterns
                    .into_iter()
                    .map(|((reason_code, tool), count)| PolicyPatternCount {
                        reason_code,
                        tool,
                        count,
                    })
                    .collect(),
            })
        })
        .await
    }

    /// Wait/background counters from `wait.*` ledger events.
    pub async fn audit_background(
        &self,
        session_ids: &[String],
        since: Option<i64>,
    ) -> Result<BackgroundAudit, StoreError> {
        let Some((cte, base)) = scope_cte(session_ids) else {
            return Ok(BackgroundAudit::default());
        };
        self.read(move |conn| {
            let mut args = base.clone();
            let mut sql = format!(
                "{cte}SELECT COUNT(*), COALESCE(SUM(CASE WHEN json_extract(data_json, '$.noop') IN (1, 'true') THEN 1 ELSE 0 END), 0) FROM mission_event WHERE {SCOPE_MISSION} AND kind = ?"
            );
            args.push(SqlValue::Text("wait.background_requested".to_owned()));
            if let Some(since) = since {
                sql.push_str(" AND created >= ?");
                args.push(SqlValue::Integer(since));
            }
            let (requests, noop): (i64, i64) =
                conn.query_row(&sql, params_from_iter(args.iter()), |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })?;
            let detached = mission_event_count(conn, &cte, &base, "wait.detached", since)?;
            let registered = mission_event_count(conn, &cte, &base, "wait.registered", since)?;
            let mut args = base.clone();
            let mut sql = format!(
                "{cte}SELECT COUNT(DISTINCT json_extract(data_json, '$.wait.id')) FROM mission_event WHERE {SCOPE_MISSION} AND kind = 'wait.detached' AND json_extract(data_json, '$.wait.id') IS NOT NULL"
            );
            if let Some(since) = since {
                sql.push_str(" AND created >= ?");
                args.push(SqlValue::Integer(since));
            }
            let distinct_detached: i64 =
                conn.query_row(&sql, params_from_iter(args.iter()), |row| row.get(0))?;
            Ok(BackgroundAudit {
                requests: to_u64(requests),
                noop_requests: to_u64(noop),
                detached_waits: detached,
                foreground_waits: registered.saturating_sub(to_u64(distinct_detached)),
            })
        })
        .await
    }

    /// Observer repair counts, cancellations and checkpoint totals.
    pub async fn audit_observer(
        &self,
        session_ids: &[String],
        since: Option<i64>,
    ) -> Result<ObserverAudit, StoreError> {
        let Some((cte, base)) = scope_cte(session_ids) else {
            return Ok(ObserverAudit::default());
        };
        self.read(move |conn| {
            let mut args = base.clone();
            let mut sql = format!(
                "{cte}SELECT kind, COUNT(*) FROM (SELECT kind FROM observer_repair WHERE (root_id IN (SELECT id FROM scope) OR target_id IN (SELECT id FROM scope))"
            );
            if let Some(since) = since {
                sql.push_str(" AND COALESCE(time_created, 0) >= ?");
                args.push(SqlValue::Integer(since));
            }
            sql.push_str(
                " ORDER BY COALESCE(time_created, 0) DESC, id DESC LIMIT 500) GROUP BY kind ORDER BY kind ASC",
            );
            let mut stmt = conn.prepare(&sql)?;
            let mut rows = stmt.query(params_from_iter(args.iter()))?;
            let mut repairs = ObserverRepairsAudit::default();
            let mut cancellations = 0_u64;
            while let Some(row) = rows.next()? {
                let kind: Option<String> = row.get(0)?;
                let count = to_u64(row.get(1)?);
                match kind.as_deref().unwrap_or_default() {
                    "notify" => repairs.notify += count,
                    "steer" => repairs.steer += count,
                    "requeue" | "retry_tool" => repairs.requeue += count,
                    "checkpoint" => repairs.checkpoint += count,
                    "cancel_tool" => {
                        repairs.cancel_tool += count;
                        cancellations += count;
                    }
                    "restart_subagent" => {
                        repairs.restart_subagent += count;
                        cancellations += count;
                    }
                    "interrupt" => {
                        repairs.interrupt += count;
                        cancellations += count;
                    }
                    "compact_context" => cancellations += count,
                    _ => {}
                }
            }
            let mut args = base.clone();
            let mut sql = format!(
                "{cte}SELECT COUNT(*) FROM mission_checkpoint WHERE (session_id IN (SELECT id FROM scope) OR mission_id IN (SELECT id FROM mission WHERE root_session_id IN (SELECT id FROM scope)))"
            );
            push_since(&mut sql, &mut args, since);
            let checkpoints: i64 =
                conn.query_row(&sql, params_from_iter(args.iter()), |row| row.get(0))?;
            Ok(ObserverAudit {
                cancellations,
                repairs,
                checkpoints: to_u64(checkpoints),
            })
        })
        .await
    }
}

fn mission_event_count(
    conn: &Connection,
    cte: &str,
    base: &[SqlValue],
    kind: &str,
    since: Option<i64>,
) -> Result<u64, StoreError> {
    let mut args = base.to_vec();
    let mut sql =
        format!("{cte}SELECT COUNT(*) FROM mission_event WHERE {SCOPE_MISSION} AND kind = ?");
    args.push(SqlValue::Text(kind.to_owned()));
    if let Some(since) = since {
        sql.push_str(" AND created >= ?");
        args.push(SqlValue::Integer(since));
    }
    let count: i64 = conn.query_row(&sql, params_from_iter(args.iter()), |row| row.get(0))?;
    Ok(to_u64(count))
}
