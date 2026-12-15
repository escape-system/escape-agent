//! Windowed (`5h`, `24h`, `7d`, `30d`, `all_time`) local usage rollup per `(provider_id, credential_id)`.

use rusqlite::Connection;

use crate::error::StoreError;
use crate::usage::{
    FIVE_HOURS_MS, ONE_DAY_MS, SEVEN_DAYS_MS, THIRTY_DAYS_MS, WindowSum, read_window,
};

/// Multi-window local usage grouped by `(provider_id, credential_id)` in SQLite.
#[derive(Debug, Clone, PartialEq)]
pub struct LocalKeyWindowUsageRow {
    pub provider_id: String,
    pub credential_id: String,
    pub five_hours: WindowSum,
    pub day: WindowSum,
    pub week: WindowSum,
    pub month: WindowSum,
    pub all_time: WindowSum,
}

const LOCAL_KEY_WINDOWS_SQL: &str = "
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
    AND json_type(m.data, '$.model.credentialID') = 'text'
    AND json_extract(m.data, '$.model.credentialID') != ''
)
SELECT
  provider_id,
  credential_id,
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
GROUP BY provider_id, credential_id";

/// Roll up all five quota windows (`5h`, `24h`, `7d`, `30d`, `all_time`) per `(provider_id, credential_id)`.
pub fn local_key_usage_windows(
    connection: &Connection,
    now_ms: i64,
) -> Result<Vec<LocalKeyWindowUsageRow>, StoreError> {
    let mut statement = connection.prepare_cached(LOCAL_KEY_WINDOWS_SQL)?;
    let five_h = now_ms.saturating_sub(FIVE_HOURS_MS);
    let day = now_ms.saturating_sub(ONE_DAY_MS);
    let week = now_ms.saturating_sub(SEVEN_DAYS_MS);
    let month = now_ms.saturating_sub(THIRTY_DAYS_MS);
    let mut rows = statement.query(rusqlite::params![five_h, day, week, month])?;
    let mut out = Vec::new();
    while let Some(row) = rows.next()? {
        out.push(LocalKeyWindowUsageRow {
            provider_id: row.get(0)?,
            credential_id: row.get(1)?,
            five_hours: read_window(row, 2)?,
            day: read_window(row, 9)?,
            week: read_window(row, 16)?,
            month: read_window(row, 23)?,
            all_time: read_window(row, 30)?,
        });
    }
    Ok(out)
}
