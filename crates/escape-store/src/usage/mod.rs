//! Per-model usage rollups over the assistant message log.
//!
//! `session_message.data` already carries `model`, `cost` and `tokens`, so the
//! rollup is a `json_extract` GROUP BY and needs no extra table. The message
//! discriminator lives in the `type` column, not in `data`.

use std::fmt::Write as _;

use rusqlite::Connection;
use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlValue;

use crate::db::Store;
use crate::error::StoreError;

/// Hard cap on grouped `(provider, model)` rows returned by [`model_usage`],
/// so one pathological database cannot produce an unbounded response.
pub const MAX_USAGE_ROWS: usize = 2000;

pub(crate) const FIVE_HOURS_MS: i64 = 5 * 3_600_000;
pub(crate) const ONE_DAY_MS: i64 = 86_400_000;
pub(crate) const SEVEN_DAYS_MS: i64 = 7 * 86_400_000;
pub(crate) const THIRTY_DAYS_MS: i64 = 30 * 86_400_000;

/// One `(provider, model)` usage rollup.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelUsageRow {
    /// Provider id from `data.model.providerID`.
    pub provider_id: String,
    /// Model id from `data.model.id`.
    pub model_id: String,
    /// Number of assistant messages.
    pub requests: i64,
    /// Summed `data.tokens.input`.
    pub tokens_in: i64,
    /// Summed `data.tokens.output`.
    pub tokens_out: i64,
    /// Summed `data.tokens.reasoning`.
    pub tokens_reasoning: i64,
    /// Summed `data.cost` in USD.
    pub cost: f64,
}

/// One `(provider, model_group, served_model)` usage rollup over routed turns
/// carrying `$.native.routing.servedModel`.
#[derive(Debug, Clone, PartialEq)]
pub struct ServedModelUsageRow {
    /// Provider id from `data.model.providerID`.
    pub provider_id: String,
    /// Requested model or router alias from `data.model.id` (e.g. `auto`).
    pub model_group: String,
    /// Serving model reported via `FireRouter` headers or routed body.
    pub served_model: String,
    /// Number of assistant messages.
    pub requests: i64,
    /// Summed `data.tokens.input`.
    pub tokens_in: i64,
    /// Summed `data.tokens.output`.
    pub tokens_out: i64,
    /// Summed `data.tokens.reasoning`.
    pub tokens_reasoning: i64,
    /// Summed `data.cost` in USD.
    pub cost: f64,
}

/// Token, step and spend totals for one time window.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct WindowSum {
    pub steps: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cache_read_tokens: i64,
    pub cache_write_tokens: i64,
    pub cost_usd: f64,
}

/// Multi-window local usage grouped by `(provider_id, model_id)` in SQLite.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalModelUsageRow {
    pub provider_id: String,
    pub model_id: String,
    pub five_hours: WindowSum,
    pub day: WindowSum,
    pub week: WindowSum,
    pub month: WindowSum,
    pub all_time: WindowSum,
}

/// Cumulative local usage grouped by `(provider_id, credential_id)` in SQLite.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalKeyUsageRow {
    pub provider_id: String,
    pub credential_id: String,
    pub requests: u64,
    pub cost_usd: f64,
}

const SQL: &str = "
SELECT json_extract(m.data,'$.model.providerID') provider_id,
       json_extract(m.data,'$.model.id') model_id,
       CAST(COUNT(*) AS INTEGER) requests,
       CAST(SUM(COALESCE(json_extract(m.data,'$.tokens.input'),0)) AS INTEGER) tokens_in,
       CAST(SUM(COALESCE(json_extract(m.data,'$.tokens.output'),0)) AS INTEGER) tokens_out,
       CAST(SUM(COALESCE(json_extract(m.data,'$.tokens.reasoning'),0)) AS INTEGER) tokens_reasoning,
       CAST(SUM(COALESCE(json_extract(m.data,'$.cost'),0.0)) AS REAL) cost
FROM session_message m
WHERE m.type='assistant'
  AND m.time_created >= ?1
  AND (CASE
         WHEN json_type(m.data,'$.time') IS NULL THEN m.time_created
         WHEN json_type(m.data,'$.time.created') IN ('integer','real') THEN CAST(json_extract(m.data,'$.time.created') AS INTEGER)
         ELSE 0
       END) >= ?1
  AND json_extract(m.data,'$.model.id') IS NOT NULL
GROUP BY 1,2 ORDER BY cost DESC LIMIT ?2";

const LOCAL_USAGE_SQL: &str = "
WITH rows AS (
  SELECT
    json_extract(m.data, '$.model.providerID') AS provider_id,
    CASE
      WHEN json_type(m.data, '$.model.id') = 'text' THEN json_extract(m.data, '$.model.id')
      ELSE ''
    END AS model_id,
    CASE
      WHEN json_type(m.data, '$.time') IS NULL THEN m.time_created
      WHEN json_type(m.data, '$.time.created') IN ('integer', 'real') THEN CAST(json_extract(m.data, '$.time.created') AS INTEGER)
      ELSE 0
    END AS ts,
    s.time_created AS session_created,
    CASE WHEN json_type(m.data, '$.tokens.input') = 'integer' THEN json_extract(m.data, '$.tokens.input') ELSE 0 END AS t_in,
    CASE WHEN json_type(m.data, '$.tokens.output') = 'integer' THEN json_extract(m.data, '$.tokens.output') ELSE 0 END AS t_out,
    CASE WHEN json_type(m.data, '$.tokens.reasoning') = 'integer' THEN json_extract(m.data, '$.tokens.reasoning') ELSE 0 END AS t_reas,
    CASE WHEN json_type(m.data, '$.tokens.cache.read') = 'integer' THEN json_extract(m.data, '$.tokens.cache.read') ELSE 0 END AS t_cr,
    CASE WHEN json_type(m.data, '$.tokens.cache.write') = 'integer' THEN json_extract(m.data, '$.tokens.cache.write') ELSE 0 END AS t_cw,
    CASE WHEN json_type(m.data, '$.cost') IN ('integer', 'real') THEN CAST(json_extract(m.data, '$.cost') AS REAL) ELSE 0.0 END AS cost_val
  FROM session_message m
  JOIN session_v2 s ON s.id = m.session_id
  WHERE m.type = 'assistant'
    AND json_type(m.data, '$.model.providerID') = 'text'
    AND json_extract(m.data, '$.model.providerID') != ''
)
SELECT
  provider_id,
  model_id,
  CAST(SUM(CASE WHEN ts >= ?1 THEN 1 ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?1 THEN t_in ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?1 THEN t_out ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?1 THEN t_reas ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?1 THEN t_cr ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?1 THEN t_cw ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?1 THEN cost_val ELSE 0.0 END) AS REAL),
  CAST(SUM(CASE WHEN ts >= ?2 THEN 1 ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?2 THEN t_in ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?2 THEN t_out ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?2 THEN t_reas ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?2 THEN t_cr ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?2 THEN t_cw ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?2 THEN cost_val ELSE 0.0 END) AS REAL),
  CAST(SUM(CASE WHEN ts >= ?3 THEN 1 ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?3 THEN t_in ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?3 THEN t_out ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?3 THEN t_reas ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?3 THEN t_cr ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?3 THEN t_cw ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?3 THEN cost_val ELSE 0.0 END) AS REAL),
  CAST(SUM(CASE WHEN ts >= ?4 THEN 1 ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?4 THEN t_in ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?4 THEN t_out ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?4 THEN t_reas ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?4 THEN t_cr ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?4 THEN t_cw ELSE 0 END) AS INTEGER),
  CAST(SUM(CASE WHEN ts >= ?4 THEN cost_val ELSE 0.0 END) AS REAL),
  CAST(COUNT(*) AS INTEGER),
  CAST(SUM(t_in) AS INTEGER),
  CAST(SUM(t_out) AS INTEGER),
  CAST(SUM(t_reas) AS INTEGER),
  CAST(SUM(t_cr) AS INTEGER),
  CAST(SUM(t_cw) AS INTEGER),
  CAST(SUM(cost_val) AS REAL)
FROM rows
WHERE ts >= session_created
GROUP BY provider_id, model_id";

const LOCAL_KEY_USAGE_SQL: &str = "
WITH rows AS (
  SELECT
    json_extract(m.data, '$.model.providerID') AS provider_id,
    json_extract(m.data, '$.model.credentialID') AS credential_id,
    CASE
      WHEN json_type(m.data, '$.time') IS NULL THEN m.time_created
      WHEN json_type(m.data, '$.time.created') IN ('integer', 'real') THEN CAST(json_extract(m.data, '$.time.created') AS INTEGER)
      ELSE 0
    END AS ts,
    s.time_created AS session_created,
    CASE WHEN json_type(m.data, '$.cost') IN ('integer', 'real') THEN CAST(json_extract(m.data, '$.cost') AS REAL) ELSE 0.0 END AS cost_val
  FROM session_message m
  JOIN session_v2 s ON s.id = m.session_id
  WHERE m.type = 'assistant'
    AND json_type(m.data, '$.model.providerID') = 'text'
    AND json_extract(m.data, '$.model.providerID') != ''
    AND json_type(m.data, '$.model.credentialID') = 'text'
    AND json_extract(m.data, '$.model.credentialID') != ''
)
SELECT
  provider_id,
  credential_id,
  CAST(COUNT(*) AS INTEGER),
  CAST(SUM(cost_val) AS REAL)
FROM rows
WHERE ts >= session_created
GROUP BY provider_id, credential_id";

/// Roll up assistant messages created at or after `since_ms` (epoch ms).
///
/// `since_ms` is an absolute lower bound, not a window length: callers compute
/// `now - hours * 3_600_000` themselves. Rows without a model id are ignored,
/// missing cost and token fields count as zero, and the result is ordered by
/// cost descending with at most [`MAX_USAGE_ROWS`] grouped rows.
pub fn model_usage(
    connection: &Connection,
    since_ms: i64,
) -> Result<Vec<ModelUsageRow>, StoreError> {
    let mut statement = connection.prepare_cached(SQL)?;
    let limit = i64::try_from(MAX_USAGE_ROWS).unwrap_or(i64::MAX);
    let mut rows = statement.query(rusqlite::params![since_ms, limit])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(ModelUsageRow {
            provider_id: row.get(0)?,
            model_id: row.get(1)?,
            requests: row.get(2)?,
            tokens_in: row.get(3)?,
            tokens_out: row.get(4)?,
            tokens_reasoning: row.get(5)?,
            cost: row.get(6)?,
        });
    }
    Ok(out)
}

pub(crate) fn read_window(
    row: &rusqlite::Row<'_>,
    offset: usize,
) -> Result<WindowSum, rusqlite::Error> {
    Ok(WindowSum {
        steps: row.get(offset)?,
        input_tokens: row.get(offset + 1)?,
        output_tokens: row.get(offset + 2)?,
        reasoning_tokens: row.get(offset + 3)?,
        cache_read_tokens: row.get(offset + 4)?,
        cache_write_tokens: row.get(offset + 5)?,
        cost_usd: row.get(offset + 6)?,
    })
}

/// Roll up all five quota windows (`5h`, `24h`, `7d`, `30d`, `all_time`) per
/// `(provider_id, model_id)` directly in SQLite without decoding full messages.
pub fn local_provider_usage(
    connection: &Connection,
    now_ms: i64,
) -> Result<Vec<LocalModelUsageRow>, StoreError> {
    let mut statement = connection.prepare_cached(LOCAL_USAGE_SQL)?;
    let five_h = now_ms.saturating_sub(FIVE_HOURS_MS);
    let day = now_ms.saturating_sub(ONE_DAY_MS);
    let week = now_ms.saturating_sub(SEVEN_DAYS_MS);
    let month = now_ms.saturating_sub(THIRTY_DAYS_MS);
    let mut rows = statement.query(rusqlite::params![five_h, day, week, month])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(LocalModelUsageRow {
            provider_id: row.get(0)?,
            model_id: row.get(1)?,
            five_hours: read_window(row, 2)?,
            day: read_window(row, 9)?,
            week: read_window(row, 16)?,
            month: read_window(row, 23)?,
            all_time: read_window(row, 30)?,
        });
    }
    Ok(out)
}

/// Roll up all-time requests and cost per `(provider_id, credential_id)`.
///
/// Only assistant messages explicitly carrying `model.credentialID` contribute
/// here; historical messages without a credential id are omitted instead of
/// attributed by guess.
pub fn local_key_usage(connection: &Connection) -> Result<Vec<LocalKeyUsageRow>, StoreError> {
    let mut statement = connection.prepare_cached(LOCAL_KEY_USAGE_SQL)?;
    let mut rows = statement.query([])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        let requests: i64 = row.get(2)?;
        out.push(LocalKeyUsageRow {
            provider_id: row.get(0)?,
            credential_id: row.get(1)?,
            requests: u64::try_from(requests).unwrap_or(0),
            cost_usd: row.get(3)?,
        });
    }
    Ok(out)
}

const SERVED_MODEL_SQL: &str = "
SELECT json_extract(m.data,'$.model.providerID') provider_id,
       COALESCE(json_extract(m.data,'$.model.id'), '') model_group,
       json_extract(m.data,'$.native.routing.servedModel') served_model,
       CAST(COUNT(*) AS INTEGER) requests,
       CAST(SUM(COALESCE(json_extract(m.data,'$.tokens.input'),0)) AS INTEGER) tokens_in,
       CAST(SUM(COALESCE(json_extract(m.data,'$.tokens.output'),0)) AS INTEGER) tokens_out,
       CAST(SUM(COALESCE(json_extract(m.data,'$.tokens.reasoning'),0)) AS INTEGER) tokens_reasoning,
       CAST(SUM(COALESCE(json_extract(m.data,'$.cost'),0.0)) AS REAL) cost
FROM session_message m
WHERE m.type='assistant'
  AND m.time_created >= ?1
  AND (CASE
         WHEN json_type(m.data,'$.time') IS NULL THEN m.time_created
         WHEN json_type(m.data,'$.time.created') IN ('integer','real') THEN CAST(json_extract(m.data,'$.time.created') AS INTEGER)
         ELSE 0
       END) >= ?1
  AND json_type(m.data,'$.native.routing.servedModel') = 'text'
  AND json_extract(m.data,'$.native.routing.servedModel') != ''
GROUP BY 1,2,3 ORDER BY cost DESC, requests DESC LIMIT ?2";

pub fn served_model_usage(
    connection: &Connection,
    since_ms: i64,
) -> Result<Vec<ServedModelUsageRow>, StoreError> {
    let mut statement = connection.prepare(SERVED_MODEL_SQL)?;
    let mut rows =
        statement.query([since_ms, i64::try_from(MAX_USAGE_ROWS).unwrap_or(i64::MAX)])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(ServedModelUsageRow {
            provider_id: row.get(0)?,
            model_group: row.get(1)?,
            served_model: row.get(2)?,
            requests: row.get(3)?,
            tokens_in: row.get(4)?,
            tokens_out: row.get(5)?,
            tokens_reasoning: row.get(6)?,
            cost: row.get(7)?,
        });
    }
    Ok(out)
}

impl Store {
    /// Per-model usage since `since_ms` (epoch ms), highest cost first.
    pub async fn model_usage(&self, since_ms: i64) -> Result<Vec<ModelUsageRow>, StoreError> {
        self.read(move |connection| model_usage(connection, since_ms))
            .await
    }

    /// Routed served-model usage since `since_ms` (epoch ms), highest cost first.
    pub async fn served_model_usage(
        &self,
        since_ms: i64,
    ) -> Result<Vec<ServedModelUsageRow>, StoreError> {
        self.read(move |connection| served_model_usage(connection, since_ms))
            .await
    }

    /// Multi-window local usage rollup grouped by `(provider_id, model_id)`.
    pub async fn local_provider_usage(
        &self,
        now_ms: i64,
    ) -> Result<Vec<LocalModelUsageRow>, StoreError> {
        self.read(move |connection| local_provider_usage(connection, now_ms))
            .await
    }

    /// All-time local usage rollup grouped by `(provider_id, credential_id)`.
    pub async fn local_key_usage(&self) -> Result<Vec<LocalKeyUsageRow>, StoreError> {
        self.read(|connection| local_key_usage(connection)).await
    }

    /// Multi-window local usage rollup grouped by `(provider_id, credential_id)`.
    pub async fn local_key_usage_windows(
        &self,
        now_ms: i64,
    ) -> Result<Vec<crate::usage_keys::LocalKeyWindowUsageRow>, StoreError> {
        self.read(move |connection| crate::usage_keys::local_key_usage_windows(connection, now_ms))
            .await
    }

    /// Per-model usage since `since_ms` restricted to `session_ids`.
    pub async fn model_usage_for_sessions(
        &self,
        session_ids: &[String],
        since_ms: i64,
    ) -> Result<Vec<ModelUsageRow>, StoreError> {
        if session_ids.is_empty() {
            return Ok(Vec::new());
        }
        let session_ids = session_ids.to_vec();
        self.read(move |connection| {
            let mut sql = String::from(
                "SELECT json_extract(m.data,'$.model.providerID') provider_id,
                        json_extract(m.data,'$.model.id') model_id,
                        CAST(COUNT(*) AS INTEGER) requests,
                        CAST(SUM(COALESCE(json_extract(m.data,'$.tokens.input'),0)) AS INTEGER) tokens_in,
                        CAST(SUM(COALESCE(json_extract(m.data,'$.tokens.output'),0)) AS INTEGER) tokens_out,
                        CAST(SUM(COALESCE(json_extract(m.data,'$.tokens.reasoning'),0)) AS INTEGER) tokens_reasoning,
                        CAST(SUM(COALESCE(json_extract(m.data,'$.cost'),0.0)) AS REAL) cost
                 FROM session_message m
                 WHERE m.type='assistant'
                   AND m.time_created >= ?1
                   AND json_type(m.data,'$.model.providerID') = 'text'
                   AND json_extract(m.data,'$.model.providerID') != ''
                   AND json_type(m.data,'$.model.id') = 'text'
                   AND json_extract(m.data,'$.model.id') != ''
                   AND (CASE
                          WHEN json_type(m.data,'$.time') IS NULL THEN m.time_created
                          WHEN json_type(m.data,'$.time.created') IN ('integer','real') THEN CAST(json_extract(m.data,'$.time.created') AS INTEGER)
                          ELSE 0
                        END) >= ?1
                   AND m.session_id IN (",
            );
            let mut values: Vec<SqlValue> = Vec::with_capacity(session_ids.len() + 2);
            values.push(SqlValue::Integer(since_ms));
            for (idx, sid) in session_ids.iter().enumerate() {
                if idx > 0 {
                    sql.push(',');
                }
                let _ = write!(sql, "?{}", idx + 2);
                values.push(SqlValue::Text(sid.clone()));
            }
            let limit_param = values.len() + 1;
            let _ = write!(
                sql,
                ") GROUP BY 1,2 ORDER BY cost DESC LIMIT ?{limit_param}"
            );
            values.push(SqlValue::Integer(
                i64::try_from(MAX_USAGE_ROWS).unwrap_or(i64::MAX),
            ));
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params_from_iter(values.iter()))?;
            let mut out = Vec::new();
            while let Some(row) = rows.next()? {
                out.push(ModelUsageRow {
                    provider_id: row.get(0)?,
                    model_id: row.get(1)?,
                    requests: row.get(2)?,
                    tokens_in: row.get(3)?,
                    tokens_out: row.get(4)?,
                    tokens_reasoning: row.get(5)?,
                    cost: row.get(6)?,
                });
            }
            Ok(out)
        })
        .await
    }
}

#[cfg(test)]
mod tests;
