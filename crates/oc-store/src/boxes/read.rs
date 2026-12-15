use std::collections::BTreeSet;

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter};
use serde_json::Value;

use crate::db::Store;
use crate::error::StoreError;

use super::query::{
    BoxFilterArgs, append_filter_clauses, box_value, parse_cursor, query_optional, score_box_match,
};
use super::resolve::{clean, clean_opt, clean_opt_str, clean_ref, validate_kind, validate_scope};
use super::types::{BoxPage, BoxQuery, BoxSearchQuery};
use super::{BOX_COLUMNS, LIST_CAP, LIST_DEFAULT, SEARCH_CAP, SEARCH_DEFAULT};

impl Store {
    /// One live `tree` box by key, or the expired row when `include_expired`.
    pub async fn get_box(
        &self,
        root_id: &str,
        key: &str,
        include_expired: bool,
    ) -> Result<Option<Value>, StoreError> {
        self.get_box_scoped(root_id, Some("tree"), None, key, include_expired)
            .await
    }

    /// One live box resolved by scope (`tree` or `session`). When `scope` is
    /// `None` and `session_id` is given, caller `session` scope is checked
    /// before shared `tree` scope.
    pub async fn get_box_scoped(
        &self,
        root_id: &str,
        scope: Option<&str>,
        session_id: Option<&str>,
        key: &str,
        include_expired: bool,
    ) -> Result<Option<Value>, StoreError> {
        self.get_box_with_project(Some(root_id), None, scope, session_id, key, include_expired)
            .await
    }

    /// One live box resolved across `session` -> `tree` -> `project` scopes.
    pub async fn get_box_with_project(
        &self,
        root_id: Option<&str>,
        project_id: Option<&str>,
        scope: Option<&str>,
        session_id: Option<&str>,
        key: &str,
        include_expired: bool,
    ) -> Result<Option<Value>, StoreError> {
        let scope = scope.map(|value| validate_scope(Some(value))).transpose()?;
        let root_id = clean_opt(root_id).map(str::to_owned);
        let project_id = clean_opt(project_id).map(str::to_owned);
        let session_id = clean_opt(session_id).map(str::to_owned);
        let key = key.to_owned();
        let expired = if include_expired {
            ""
        } else {
            "AND time_expired IS NULL"
        };

        self.read(move |connection| {
            let check_session =
                scope.as_deref() == Some("session") || (scope.is_none() && session_id.is_some());
            if check_session
                && let (Some(root), Some(sid)) = (root_id.as_deref(), session_id.as_deref())
            {
                let sql = format!(
                    "SELECT {BOX_COLUMNS} FROM context_box
                     WHERE root_id = ?1 AND scope = 'session' AND owner_session = ?2
                       AND key = ?3 AND deleted = 0 {expired}"
                );
                if let Some(found) = query_optional(connection, &sql, params![root, sid, &key])? {
                    return Ok(Some(found));
                }
            }
            if scope.as_deref() == Some("session") {
                return Ok(None);
            }

            if scope.as_deref() == Some("tree") || scope.is_none() {
                if let Some(root) = root_id.as_deref() {
                    let sql = format!(
                        "SELECT {BOX_COLUMNS} FROM context_box
                         WHERE root_id = ?1 AND scope = 'tree' AND key = ?2 AND deleted = 0 {expired}"
                    );
                    if let Some(found) = query_optional(connection, &sql, params![root, &key])? {
                        return Ok(Some(found));
                    }
                }
                if scope.as_deref() == Some("tree") {
                    return Ok(None);
                }
            }

            if (scope.as_deref() == Some("project") || scope.is_none())
                && let Some(pid) = project_id.as_deref()
            {
                let sql = format!(
                    "SELECT {BOX_COLUMNS} FROM context_box
                     WHERE project_id = ?1 AND scope = 'project' AND key = ?2 AND deleted = 0 {expired}"
                );
                return query_optional(connection, &sql, params![pid, &key]);
            }
            Ok(None)
        })
        .await
    }

    /// Reads one non-deleted box by its primary `id` (`box_…`).
    pub async fn get_box_by_id(&self, id: &str) -> Result<Option<Value>, StoreError> {
        let id = id.to_owned();
        let sql = format!("SELECT {BOX_COLUMNS} FROM context_box WHERE id = ?1 AND deleted = 0");
        self.read(move |connection| query_optional(connection, &sql, [&id]))
            .await
    }

    /// Boxes of one tree and/or project ordered by key. `temporary` rows
    /// expired by a compaction are hidden unless requested.
    pub async fn list_boxes(&self, query: BoxQuery) -> Result<BoxPage, StoreError> {
        let scope = query
            .scope
            .as_deref()
            .map(|value| validate_scope(Some(value)))
            .transpose()?;
        if let Some(kind) = query.kind.as_deref() {
            validate_kind(kind)?;
        }
        let cursor = match clean(query.cursor) {
            Some(raw) => Some(parse_cursor(&raw)?),
            None => None,
        };
        let limit = if query.limit == 0 {
            LIST_DEFAULT
        } else {
            query.limit.min(LIST_CAP)
        };
        let mut sql = format!("SELECT {BOX_COLUMNS} FROM context_box WHERE deleted = 0");
        let mut values: Vec<SqlValue> = Vec::new();
        append_filter_clauses(
            &mut sql,
            &mut values,
            BoxFilterArgs {
                root_id: clean_ref(&query.root_id),
                project_id: query.project_id.as_deref().and_then(clean_opt_str),
                scope: scope.as_deref(),
                session_id: query.session_id.as_deref(),
                kind: query.kind.as_deref(),
                include_expired: query.include_expired,
                prefix: query.prefix.as_deref(),
                tag: query.tag.as_deref(),
            },
        )?;
        if let Some((cursor_key, cursor_id)) = cursor {
            sql.push_str(" AND (key > ? OR (key = ? AND id > ?))");
            values.push(SqlValue::Text(cursor_key.clone()));
            values.push(SqlValue::Text(cursor_key));
            values.push(SqlValue::Text(cursor_id));
        }
        sql.push_str(" ORDER BY key ASC, id ASC LIMIT ?");
        values.push(SqlValue::Integer(
            i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX),
        ));

        self.read(move |connection| {
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params_from_iter(values.iter()))?;
            let mut items = Vec::new();
            while let Some(row) = rows.next()? {
                items.push(box_value(row)?);
            }
            let has_more = items.len() > limit;
            items.truncate(limit);
            let next_cursor = if has_more {
                items.last().and_then(|item| {
                    let key = item.get("key")?.as_str()?;
                    let id = item.get("id")?.as_str()?;
                    Some(format!("{key}:{id}"))
                })
            } else {
                None
            };
            Ok(BoxPage {
                items,
                has_more,
                next_cursor,
            })
        })
        .await
    }

    /// Search boxes by case-insensitive substring across key, metadata, tags,
    /// and content. Returns full box rows annotated with `matchIn`,
    /// `matchCount`, and optional `line`, `charOffset`, and `snippet`.
    pub async fn search_boxes(&self, query: BoxSearchQuery) -> Result<Vec<Value>, StoreError> {
        let needle = query.query.trim().to_owned();
        if needle.is_empty() {
            return Err(StoreError::Invalid("`query` must not be empty".to_owned()));
        }
        let scope = query
            .scope
            .as_deref()
            .map(|value| validate_scope(Some(value)))
            .transpose()?;
        if let Some(kind) = query.kind.as_deref() {
            validate_kind(kind)?;
        }
        let limit = if query.limit == 0 {
            SEARCH_DEFAULT
        } else {
            query.limit.min(SEARCH_CAP)
        };
        let mut sql = format!("SELECT {BOX_COLUMNS} FROM context_box WHERE deleted = 0");
        let mut values: Vec<SqlValue> = Vec::new();
        append_filter_clauses(
            &mut sql,
            &mut values,
            BoxFilterArgs {
                root_id: clean_ref(&query.root_id),
                project_id: query.project_id.as_deref().and_then(clean_opt_str),
                scope: scope.as_deref(),
                session_id: query.session_id.as_deref(),
                kind: query.kind.as_deref(),
                include_expired: query.include_expired,
                prefix: query.prefix.as_deref(),
                tag: query.tag.as_deref(),
            },
        )?;
        sql.push_str(" ORDER BY time_updated DESC, key ASC");

        let needle_lower = needle.to_lowercase();
        self.read(move |connection| {
            let mut statement = connection.prepare(&sql)?;
            let mut rows = statement.query(params_from_iter(values.iter()))?;
            let mut hits = Vec::new();
            while let Some(row) = rows.next()? {
                let item = box_value(row)?;
                if let Some(hit) = score_box_match(item, &needle_lower) {
                    hits.push(hit);
                    if hits.len() >= limit {
                        break;
                    }
                }
            }
            Ok(hits)
        })
        .await
    }

    /// Every distinct live box key of the tree, used for index probes and
    /// tests.
    pub async fn box_keys(&self, root_id: &str) -> Result<BTreeSet<String>, StoreError> {
        let root_id = root_id.to_owned();
        self.read(move |connection| {
            let mut statement = connection.prepare(
                "SELECT key FROM context_box
                 WHERE root_id = ?1 AND deleted = 0 AND time_expired IS NULL
                 ORDER BY key ASC",
            )?;
            let mut rows = statement.query([&root_id])?;
            let mut keys = BTreeSet::new();
            while let Some(row) = rows.next()? {
                keys.insert(row.get::<_, String>(0)?);
            }
            Ok(keys)
        })
        .await
    }

    /// Every distinct live `project`-scoped box key of `project_id`.
    pub async fn project_box_keys(&self, project_id: &str) -> Result<BTreeSet<String>, StoreError> {
        let project_id = project_id.to_owned();
        self.read(move |connection| {
            let mut statement = connection.prepare(
                "SELECT key FROM context_box
                 WHERE project_id = ?1 AND scope = 'project' AND deleted = 0
                 ORDER BY key ASC",
            )?;
            let mut rows = statement.query([&project_id])?;
            let mut keys = BTreeSet::new();
            while let Some(row) = rows.next()? {
                keys.insert(row.get::<_, String>(0)?);
            }
            Ok(keys)
        })
        .await
    }
}
