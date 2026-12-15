use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use crate::db::{Store, in_tx, now_ms};
use crate::error::StoreError;
use crate::secret::ensure_no_secret;

use super::query::query_box;
use super::resolve::{
    clean, clean_ref, decode_tags, encode_tags, ensure_box_metadata_no_secret,
    ensure_session_exists, project_for_session, resolve_live_box_for_write, resolve_project_id,
    validate_key, validate_kind, validate_scope,
};
use super::types::BoxMetaPatch;

impl Store {
    /// Update metadata, lifetime kind, scope, or key name without rewriting content.
    #[allow(clippy::too_many_lines)] // Single atomic transaction checking conflicts and reviving/promoting.
    pub async fn update_box_meta(&self, patch: BoxMetaPatch) -> Result<Value, StoreError> {
        validate_key(&patch.key)?;
        if let Some(new_key) = patch.new_key.as_deref() {
            validate_key(new_key)?;
        }
        let scope = patch
            .scope
            .as_deref()
            .map(|value| validate_scope(Some(value)))
            .transpose()?;
        let new_scope = patch
            .new_scope
            .as_deref()
            .map(|value| validate_scope(Some(value)))
            .transpose()?;
        if let Some(kind) = patch.kind.as_deref() {
            validate_kind(kind)?;
        }
        let explicit_empty_desc = patch
            .description
            .as_deref()
            .is_some_and(|text| text.trim().is_empty());
        let title = clean(patch.title);
        let description = clean(patch.description);
        let raw_tags = patch.tags.clone();
        let tags = match patch.tags {
            Some(tags) => Some(encode_tags(&tags)?),
            None => None,
        };
        if patch.new_key.is_none()
            && new_scope.is_none()
            && patch.kind.is_none()
            && title.is_none()
            && description.is_none()
            && tags.is_none()
            && !patch.revive
        {
            return Err(StoreError::Invalid(
                "box_meta requires at least one change (kind, scope, new_key, title, description, tags, or revive)".to_owned(),
            ));
        }

        let requested_project = clean(patch.project_id);
        let time = now_ms();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let resolved_project = match requested_project.as_deref() {
                    Some(project_id) => Some(project_id.to_owned()),
                    None => project_for_session(transaction, clean_ref(&patch.root_id))?,
                };
                let Some(target) = resolve_live_box_for_write(
                    transaction,
                    clean_ref(&patch.root_id),
                    resolved_project.as_deref(),
                    scope.as_deref(),
                    clean_ref(&patch.owner_session),
                    &patch.key,
                )?
                else {
                    return Err(StoreError::NotFound(format!("box `{}`", patch.key)));
                };
                if target.time_expired.is_some() && !patch.revive {
                    return Err(StoreError::Invalid(format!(
                        "box `{}` is expired; pass revive=true to restore it",
                        patch.key
                    )));
                }
                if let Some(expected) = patch.expected_revision
                    && target.revision != expected
                {
                    return Err(StoreError::Invalid(format!(
                        "revision conflict on box `{}`: expected revision {expected}, actual {}",
                        patch.key, target.revision
                    )));
                }

                let target_scope = new_scope.unwrap_or_else(|| target.scope.clone());
                let target_key = patch.new_key.clone().unwrap_or_else(|| target.key.clone());

                if target_scope == "project" {
                    if patch.kind.as_deref() == Some("temporary") {
                        return Err(StoreError::Invalid(
                            "project boxes must use kind = \"stable\"".to_owned(),
                        ));
                    }
                    if explicit_empty_desc
                        || description
                            .as_deref()
                            .or(target.description.as_deref())
                            .is_none()
                    {
                        return Err(StoreError::Invalid(
                            "project boxes require a non-empty `description`".to_owned(),
                        ));
                    }
                    ensure_no_secret(&target.content)?;
                    let effective_tags = match raw_tags.as_deref() {
                        Some(tags) => Some(tags.to_vec()),
                        None => Some(decode_tags(&target.tags)?),
                    };
                    ensure_box_metadata_no_secret(
                        title.as_deref().or(target.title.as_deref()),
                        description.as_deref().or(target.description.as_deref()),
                        effective_tags.as_deref(),
                    )?;
                }

                let (next_project, next_root, next_owner): (
                    Option<String>,
                    Option<String>,
                    Option<String>,
                ) = if target_scope == "project" {
                    let project_id = resolve_project_id(
                        transaction,
                        requested_project
                            .as_deref()
                            .or(target.project_id.as_deref())
                            .or(resolved_project.as_deref()),
                        target
                            .root_id
                            .as_deref()
                            .or_else(|| clean_ref(&patch.root_id)),
                    )?;
                    let owner = clean_ref(&patch.owner_session)
                        .map(str::to_owned)
                        .or(target.owner_session);
                    (Some(project_id), None, owner)
                } else {
                    let root_id = target
                        .root_id
                        .clone()
                        .or_else(|| clean_ref(&patch.root_id).map(str::to_owned))
                        .ok_or_else(|| {
                            StoreError::Invalid(
                                "`root_id` is required when moving a box to tree/session scope"
                                    .to_owned(),
                            )
                        })?;
                    ensure_session_exists(transaction, &root_id)?;
                    let owner = if target_scope == "session" && target.scope == "session" {
                        target.owner_session.clone()
                    } else {
                        clean_ref(&patch.owner_session)
                            .map(str::to_owned)
                            .or(target.owner_session)
                    }
                    .ok_or_else(|| {
                        StoreError::Invalid(
                            "`owner_session` is required for tree/session boxes".to_owned(),
                        )
                    })?;
                    (None, Some(root_id), Some(owner))
                };

                if target_scope != target.scope || target_key != target.key {
                    let collision: Option<(String, i64)> = match target_scope.as_str() {
                        "session" => transaction
                            .query_row(
                                "SELECT id, deleted FROM context_box
                                 WHERE root_id = ?1 AND scope = 'session'
                                   AND owner_session = ?2 AND key = ?3 AND id != ?4",
                                params![
                                    next_root.as_deref(),
                                    next_owner.as_deref(),
                                    &target_key,
                                    &target.id
                                ],
                                |row| Ok((row.get(0)?, row.get(1)?)),
                            )
                            .optional()?,
                        "project" => transaction
                            .query_row(
                                "SELECT id, deleted FROM context_box
                                 WHERE project_id = ?1 AND scope = 'project'
                                   AND key = ?2 AND id != ?3",
                                params![next_project.as_deref(), &target_key, &target.id],
                                |row| Ok((row.get(0)?, row.get(1)?)),
                            )
                            .optional()?,
                        _ => transaction
                            .query_row(
                                "SELECT id, deleted FROM context_box
                                 WHERE root_id = ?1 AND scope = 'tree'
                                   AND key = ?2 AND id != ?3",
                                params![next_root.as_deref(), &target_key, &target.id],
                                |row| Ok((row.get(0)?, row.get(1)?)),
                            )
                            .optional()?,
                    };
                    if let Some((other_id, deleted)) = collision {
                        if deleted == 0 {
                            return Err(StoreError::Invalid(format!(
                                "target box `{target_key}` already exists in scope `{target_scope}`"
                            )));
                        }
                        // Drop soft-deleted tombstone so partial unique index stays clean.
                        transaction
                            .execute("DELETE FROM context_box WHERE id = ?1", [&other_id])?;
                    }
                }

                let next_kind = if target_scope == "project" {
                    Some("stable".to_owned())
                } else {
                    patch.kind
                };
                let clear_expired = patch.revive || target_scope == "project";

                transaction.execute(
                    "UPDATE context_box
                     SET project_id = ?2,
                         root_id = ?3,
                         scope = ?4,
                         key = ?5,
                         owner_session = ?6,
                         kind = coalesce(?7, kind),
                         title = coalesce(?8, title),
                         description = coalesce(?9, description),
                         tags = coalesce(?10, tags),
                         time_expired = CASE WHEN ?11 = 1 THEN NULL ELSE time_expired END,
                         revision = revision + 1,
                         time_updated = ?12
                     WHERE id = ?1",
                    params![
                        &target.id,
                        next_project.as_deref(),
                        next_root.as_deref(),
                        &target_scope,
                        &target_key,
                        next_owner.as_deref(),
                        next_kind,
                        title,
                        description,
                        tags,
                        i64::from(clear_expired),
                        time,
                    ],
                )?;
                query_box(transaction, &target.id)
            })
        })
        .await
    }
}
