//! The keyset list query over `session_v2`.
//!
//! The walk is frozen at its first page: that page reads
//! `snapshot = max(time_updated)` over the filtered rows in the same statement as
//! the page, and every later page bounds itself by the value carried in the
//! cursor. See [`super::pagination`] for the exact contract, including the residual
//! hazard that a row touched to a time still inside the snapshot can move across
//! the cursor.

use std::fmt::Write as _;

use rusqlite::params_from_iter;
use rusqlite::types::Value as SqlValue;
use serde_json::Value;

use crate::cursor::{Direction, Order};
use crate::db::Store;
use crate::error::StoreError;

use super::pagination;
use super::value::session_value;
use super::{SESSION_COLUMNS, SessionPage, SessionQuery};

/// Appends `value` and returns the numbered placeholder that binds it.
///
/// Numbered parameters are what let one filter fragment be referenced twice (in
/// the snapshot CTE and in the outer `WHERE`) while its value is pushed once. The
/// snapshot CTE appears textually before the filters, so the numbering — not the
/// textual order — has to determine the binding.
fn escape_like(raw: &str) -> String {
    let mut escaped = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    escaped
}

fn placeholder(values: &mut Vec<SqlValue>, value: SqlValue) -> String {
    values.push(value);
    format!("?{}", values.len())
}

/// Column alias of the walk's frozen `max(time_updated)`; appended after
/// [`SESSION_COLUMNS`] so every positional index in `session_value` stays put.
const SNAPSHOT_ALIAS: &str = "snapshot_bound";

impl Store {
    /// Lists sessions with keyset pagination.
    #[allow(clippy::too_many_lines)] // one linear keyset query; splitting hides the cursor contract
    pub async fn list_sessions(&self, query: SessionQuery) -> Result<SessionPage, StoreError> {
        let mut query = query;
        let anchor = pagination::resolve(&mut query)?;
        let effective = anchor.sql_order();

        let mut conditions: Vec<String> = Vec::new();
        let mut values: Vec<SqlValue> = Vec::new();
        if let Some(search) = &anchor.filters.search {
            let escaped = escape_like(search);
            let bound = placeholder(&mut values, SqlValue::Text(format!("%{escaped}%")));
            conditions.push(format!("title LIKE {bound} ESCAPE '\\'"));
        }
        match &anchor.filters.parent {
            Some(Some(parent)) => {
                let bound = placeholder(&mut values, SqlValue::Text(parent.clone()));
                conditions.push(format!(
                    "(parent_id = {bound} OR json_extract(metadata, '$.peerID') = {bound})"
                ));
            }
            Some(None) => conditions.push(
                "parent_id IS NULL AND nullif(trim(coalesce(json_extract(metadata, '$.peerID'), '')), '') IS NULL"
                    .to_owned(),
            ),
            None => {}
        }
        if let Some(archived) = anchor.filters.archived {
            let condition = if archived {
                "time_archived IS NOT NULL"
            } else {
                "time_archived IS NULL"
            };
            conditions.push(condition.to_owned());
        }
        if let Some(directory) = &anchor.filters.directory {
            let bound = placeholder(&mut values, SqlValue::Text(directory.clone()));
            conditions.push(format!("directory = {bound}"));
        }
        if let Some(project) = &anchor.filters.project {
            let bound = placeholder(&mut values, SqlValue::Text(project.clone()));
            conditions.push(format!("project_id = {bound}"));
        }
        if let Some(subpath) = &anchor.filters.subpath {
            let bound = placeholder(&mut values, SqlValue::Text(subpath.clone()));
            conditions.push(format!("path = {bound}"));
        }
        if let Some((time, id)) = &anchor.position {
            let comparator = if effective == Order::Asc { ">" } else { "<" };
            let at = placeholder(&mut values, SqlValue::Integer(*time));
            let after = placeholder(&mut values, SqlValue::Text(id.clone()));
            conditions.push(format!(
                "(time_updated {comparator} {at} OR (time_updated = {at} AND id {comparator} {after}))"
            ));
        }

        let filter_sql = conditions.join(" AND ");
        // The first page always bounds the walk; a cursor bounds it only when it
        // carries a snapshot. A cursor without one predates the field and keeps
        // the pre-freeze, unbounded behaviour for the rest of its walk.
        let bounded = anchor.position.is_none() || anchor.snapshot.is_some();

        let mut sql = String::new();
        if let Some(snapshot) = anchor.snapshot {
            let bound = placeholder(&mut values, SqlValue::Integer(snapshot));
            write!(sql, "WITH snapshot(v) AS (SELECT {bound}) ")
                .expect("writing to a String cannot fail");
        } else if anchor.position.is_none() {
            // Same statement as the page, so the bound and the rows come from one
            // implicit read transaction: a second round trip could observe a
            // different database state and freeze a bound the page never saw.
            let scope = if filter_sql.is_empty() {
                String::new()
            } else {
                format!(" WHERE {filter_sql}")
            };
            write!(
                sql,
                "WITH snapshot(v) AS (SELECT max(time_updated) FROM session_v2{scope}) "
            )
            .expect("writing to a String cannot fail");
        }
        write!(sql, "SELECT {SESSION_COLUMNS}").expect("writing to a String cannot fail");
        if bounded {
            write!(sql, ", (SELECT v FROM snapshot) AS {SNAPSHOT_ALIAS}")
                .expect("writing to a String cannot fail");
        } else {
            write!(sql, ", NULL AS {SNAPSHOT_ALIAS}").expect("writing to a String cannot fail");
        }
        sql.push_str(" FROM session_v2");
        let mut where_sql = filter_sql;
        if bounded {
            if !where_sql.is_empty() {
                where_sql.push_str(" AND ");
            }
            where_sql.push_str("time_updated <= (SELECT v FROM snapshot)");
        }
        if !where_sql.is_empty() {
            sql.push_str(" WHERE ");
            sql.push_str(&where_sql);
        }
        let limit = placeholder(
            &mut values,
            SqlValue::Integer(i64::try_from(query.limit + 1).unwrap_or(i64::MAX)),
        );
        write!(
            sql,
            " ORDER BY time_updated {}, id {} LIMIT {limit}",
            effective.sql(),
            effective.sql()
        )
        .expect("writing to a String cannot fail");

        let (rows, frozen) = self
            .read(move |connection| {
                let mut statement = connection.prepare_cached(&sql)?;
                let mut mapped = statement.query(params_from_iter(values.iter()))?;
                let mut items: Vec<(i64, String, Value)> = Vec::new();
                let mut frozen: Option<i64> = None;
                while let Some(row) = mapped.next()? {
                    let id: String = row.get(0)?;
                    let time: i64 = row.get(26)?;
                    let bound: Option<i64> = row.get(SNAPSHOT_ALIAS)?;
                    frozen = bound.or(frozen);
                    items.push((time, id, session_value(row)?));
                }
                Ok((items, frozen))
            })
            .await?;

        let has_more = rows.len() > query.limit;
        let mut rows = rows;
        rows.truncate(query.limit);
        if anchor.direction == Direction::Previous {
            rows.reverse();
        }

        let page_cursor = pagination::page_cursor(
            &rows,
            anchor.direction,
            anchor.order,
            anchor.position.as_ref(),
            frozen.or(anchor.snapshot),
            has_more,
            &anchor.filters,
        )?;

        Ok(SessionPage {
            items: rows.into_iter().map(|(_, _, value)| value).collect(),
            cursor: page_cursor,
        })
    }
}

#[cfg(test)]
mod tests;
