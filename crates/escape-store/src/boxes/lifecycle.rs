use std::collections::BTreeSet;

use rusqlite::types::Value as SqlValue;
use rusqlite::{params, params_from_iter};

use crate::db::{Store, in_tx, now_ms};
use crate::error::StoreError;

use super::OWNER_CHUNK;
use super::resolve::{clean_opt, validate_scope};

impl Store {
    /// Soft-deletes a `tree`-scoped box. Returns whether a live row was changed.
    pub async fn delete_box(&self, root_id: &str, key: &str) -> Result<bool, StoreError> {
        self.delete_box_scoped(root_id, Some("tree"), None, key)
            .await
    }

    /// Soft-deletes a box in `scope`, preferring caller `session` scope before
    /// shared `tree` scope when `scope` is `None`.
    pub async fn delete_box_scoped(
        &self,
        root_id: &str,
        scope: Option<&str>,
        session_id: Option<&str>,
        key: &str,
    ) -> Result<bool, StoreError> {
        self.delete_box_with_project(Some(root_id), None, scope, session_id, key)
            .await
    }

    /// Soft-deletes a box across `session` -> `tree` -> `project` scopes.
    pub async fn delete_box_with_project(
        &self,
        root_id: Option<&str>,
        project_id: Option<&str>,
        scope: Option<&str>,
        session_id: Option<&str>,
        key: &str,
    ) -> Result<bool, StoreError> {
        let scope = scope.map(|value| validate_scope(Some(value))).transpose()?;
        let root_id = clean_opt(root_id).map(str::to_owned);
        let project_id = clean_opt(project_id).map(str::to_owned);
        let session_id = clean_opt(session_id).map(str::to_owned);
        let key = key.to_owned();
        let time = now_ms();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let check_session = scope.as_deref() == Some("session")
                    || (scope.is_none() && session_id.is_some());
                if check_session
                    && let (Some(root), Some(sid)) = (root_id.as_deref(), session_id.as_deref())
                {
                    let changed = transaction.execute(
                        "UPDATE context_box SET deleted = 1, time_updated = ?4
                         WHERE root_id = ?1 AND scope = 'session' AND owner_session = ?2
                           AND key = ?3 AND deleted = 0",
                        params![root, sid, &key, time],
                    )?;
                    if changed > 0 {
                        return Ok(true);
                    }
                }
                if scope.as_deref() == Some("session") {
                    return Ok(false);
                }

                if scope.as_deref() == Some("tree") || scope.is_none() {
                    if let Some(root) = root_id.as_deref() {
                        let changed = transaction.execute(
                            "UPDATE context_box SET deleted = 1, time_updated = ?3
                             WHERE root_id = ?1 AND scope = 'tree' AND key = ?2 AND deleted = 0",
                            params![root, &key, time],
                        )?;
                        if changed > 0 {
                            return Ok(true);
                        }
                    }
                    if scope.as_deref() == Some("tree") {
                        return Ok(false);
                    }
                }

                if (scope.as_deref() == Some("project") || scope.is_none())
                    && let Some(pid) = project_id.as_deref()
                {
                    let changed = transaction.execute(
                        "UPDATE context_box SET deleted = 1, time_updated = ?3
                         WHERE project_id = ?1 AND scope = 'project' AND key = ?2 AND deleted = 0",
                        params![pid, &key, time],
                    )?;
                    return Ok(changed > 0);
                }
                Ok(false)
            })
        })
        .await
    }

    /// Soft-deletes one context box by its primary `id`.
    pub async fn delete_box_by_id(&self, id: &str) -> Result<bool, StoreError> {
        let id = id.to_owned();
        let time = now_ms();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let changed = transaction.execute(
                    "UPDATE context_box SET deleted = 1, time_updated = ?2
                     WHERE id = ?1 AND deleted = 0",
                    params![&id, time],
                )?;
                Ok(changed > 0)
            })
        })
        .await
    }

    /// Expires every live `temporary` box of the tree. Called once per
    /// successful compaction, after the `completed` row commits.
    ///
    /// Returns the number of boxes expired. Stable boxes are never touched;
    /// an already expired row keeps its first expiry time.
    ///
    /// This is the whole-tree form of [`Self::expire_temporary_boxes_for`]; it
    /// expires rows regardless of which session of the tree wrote them.
    pub async fn expire_temporary_boxes(&self, root_id: &str) -> Result<usize, StoreError> {
        self.expire_temporary_boxes_scoped(root_id.to_owned(), None)
            .await
    }

    /// Expires the live `temporary` boxes of `root_id` written by `owners`.
    ///
    /// A compaction is scoped to the compacting session and its descendants,
    /// so a sibling subtree's temporary boxes must survive it (R3). An empty
    /// `owners` expires nothing: the caller asked for a subtree, and an empty
    /// subtree is not the whole tree.
    ///
    /// Owner ids are bound in chunks of [`OWNER_CHUNK`] to stay under SQLite's
    /// host-parameter limit. All chunks run in one transaction, so the expiry
    /// is atomic and idempotent: rows already expired keep their first
    /// `time_expired`.
    pub async fn expire_temporary_boxes_for(
        &self,
        root_id: &str,
        owners: &[String],
    ) -> Result<usize, StoreError> {
        let owners: Vec<String> = owners
            .iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        if owners.is_empty() {
            return Ok(0);
        }
        self.expire_temporary_boxes_scoped(root_id.to_owned(), Some(owners))
            .await
    }

    /// Shared expiry write. `None` owners means the whole tree; `Some` means
    /// only rows whose `owner_session` is in that non-empty list.
    async fn expire_temporary_boxes_scoped(
        &self,
        root_id: String,
        owners: Option<Vec<String>>,
    ) -> Result<usize, StoreError> {
        let time = now_ms();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let Some(owners) = owners else {
                    let changed = transaction.execute(
                        "UPDATE context_box SET time_expired = ?2, time_updated = ?2
                         WHERE root_id = ?1 AND kind = 'temporary' AND deleted = 0
                           AND time_expired IS NULL",
                        params![&root_id, time],
                    )?;
                    return Ok(changed);
                };
                let mut changed = 0usize;
                for chunk in owners.chunks(OWNER_CHUNK) {
                    let placeholders = vec!["?"; chunk.len()].join(", ");
                    let sql = format!(
                        "UPDATE context_box SET time_expired = ?2, time_updated = ?2
                         WHERE root_id = ?1 AND kind = 'temporary' AND deleted = 0
                           AND time_expired IS NULL
                           AND owner_session IN ({placeholders})"
                    );
                    let mut values: Vec<SqlValue> = Vec::with_capacity(chunk.len() + 2);
                    values.push(SqlValue::Text(root_id.clone()));
                    values.push(SqlValue::Integer(time));
                    values.extend(chunk.iter().map(|owner| SqlValue::Text(owner.clone())));
                    changed += transaction.execute(&sql, params_from_iter(values.iter()))?;
                }
                Ok(changed)
            })
        })
        .await
    }
}
