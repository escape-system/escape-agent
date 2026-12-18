use rusqlite::{OptionalExtension, Row, params};
use serde_json::Value;

use crate::db::{Store, in_tx, now_ms};
use crate::error::StoreError;
use crate::secret::ensure_no_secret;

use super::MAX_BOX_CHARS;
use super::query::query_box;
use super::resolve::{
    clean, clean_opt, clean_ref, encode_tags, ensure_box_metadata_no_secret, ensure_session_exists,
    project_for_session, resolve_live_box_for_write, resolve_project_id, validate_key,
    validate_kind, validate_scope,
};
use super::types::{EditBox, NewBox, WriteBox};

impl Store {
    /// Creates or rewrites a tree-scoped box inside `new.root_id`.
    ///
    /// `append = true` joins the new text to the existing content with one
    /// newline. The read-check-write happens in the writer transaction, so two
    /// subagents appending concurrently cannot lose a line. Returns the
    /// committed wire row.
    pub async fn write_box(&self, new: NewBox, append: bool) -> Result<Value, StoreError> {
        self.write_box_scoped(
            WriteBox {
                project_id: None,
                root_id: new.root_id,
                owner_session: new.owner_session,
                scope: Some("tree".to_owned()),
                key: new.key,
                title: new.title,
                description: new.description,
                kind: Some(new.kind),
                tags: Some(new.tags),
                content: new.content,
                expected_revision: None,
            },
            append,
        )
        .await
    }

    /// Creates, updates, or appends to a `tree`, `session`, or `project`-scoped
    /// box with optional kind/tag preservation and optimistic revision locking.
    #[allow(clippy::too_many_lines)] // One transaction: validate, check revision, revive/append, return committed row.
    pub async fn write_box_scoped(&self, new: WriteBox, append: bool) -> Result<Value, StoreError> {
        validate_key(&new.key)?;
        let scope = validate_scope(new.scope.as_deref())?;
        let requested_kind = match new.kind {
            Some(kind) => {
                validate_kind(&kind)?;
                if scope == "project" && kind == "temporary" {
                    return Err(StoreError::Invalid(
                        "project boxes must use kind = \"stable\"".to_owned(),
                    ));
                }
                Some(kind)
            }
            None => None,
        };
        if new.content.chars().count() > MAX_BOX_CHARS {
            return Err(StoreError::Invalid(format!(
                "box content exceeds {MAX_BOX_CHARS} characters"
            )));
        }
        let explicit_empty_desc = new
            .description
            .as_deref()
            .is_some_and(|text| text.trim().is_empty());
        if scope == "project" && explicit_empty_desc {
            return Err(StoreError::Invalid(
                "project boxes require a non-empty `description`".to_owned(),
            ));
        }
        let title = clean(new.title);
        let description = clean(new.description);
        let raw_tags = new.tags.clone();
        let requested_tags = match new.tags {
            Some(tags) => Some(encode_tags(&tags)?),
            None => None,
        };
        if scope == "project" {
            ensure_box_metadata_no_secret(
                title.as_deref(),
                description.as_deref(),
                raw_tags.as_deref(),
            )?;
        }
        let content = new.content;
        let id = escape_types::ContextBoxId::new().into_inner();
        let created = now_ms();
        let requested_project = clean(new.project_id);
        let root = new.root_id;
        let owner = new.owner_session;
        let key = new.key;
        let expected_revision = new.expected_revision;

        self.write(move |connection| {
            type ExistingRow = (
                String,
                String,
                i64,
                i64,
                String,
                String,
                i64,
                Option<String>,
            );
            in_tx(connection, |transaction| {
                let (effective_project, effective_root, effective_owner): (
                    Option<String>,
                    Option<String>,
                    Option<String>,
                ) = if scope == "project" {
                    let project_id = resolve_project_id(
                        transaction,
                        requested_project.as_deref(),
                        clean_ref(&root),
                    )?;
                    (Some(project_id), None, clean_ref(&owner).map(str::to_owned))
                } else {
                    ensure_session_exists(transaction, &root)?;
                    (None, Some(root.clone()), Some(owner.clone()))
                };

                let parse_existing = |row: &Row<'_>| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                        row.get(5)?,
                        row.get(6)?,
                        row.get(7)?,
                    ))
                };

                let existing: Option<ExistingRow> = match scope.as_str() {
                    "session" => transaction
                        .query_row(
                            "SELECT id, content, deleted, time_created, kind, tags, revision, description
                             FROM context_box
                             WHERE root_id = ?1 AND scope = 'session' AND owner_session = ?2 AND key = ?3",
                            params![&root, &owner, &key],
                            parse_existing,
                        )
                        .optional()?,
                    "project" => transaction
                        .query_row(
                            "SELECT id, content, deleted, time_created, kind, tags, revision, description
                             FROM context_box
                             WHERE project_id = ?1 AND scope = 'project' AND key = ?2",
                            params![effective_project.as_deref(), &key],
                            parse_existing,
                        )
                        .optional()?,
                    _ => transaction
                        .query_row(
                            "SELECT id, content, deleted, time_created, kind, tags, revision, description
                             FROM context_box
                             WHERE root_id = ?1 AND scope = 'tree' AND key = ?2",
                            params![&root, &key],
                            parse_existing,
                        )
                        .optional()?,
                };

                if let Some((
                    existing_id,
                    previous,
                    deleted,
                    previous_created,
                    existing_kind,
                    existing_tags,
                    current_rev,
                    existing_description,
                )) = existing
                {
                    let recreated = deleted != 0;
                    if let Some(expected) = expected_revision {
                        if recreated {
                            return Err(StoreError::Invalid(format!(
                                "revision conflict on box `{key}`: box was deleted (expected revision {expected})"
                            )));
                        }
                        if current_rev != expected {
                            return Err(StoreError::Invalid(format!(
                                "revision conflict on box `{key}`: expected revision {expected}, actual {current_rev}"
                            )));
                        }
                    }
                    let next = if append && !recreated {
                        if previous.is_empty() {
                            content
                        } else if content.is_empty() {
                            previous
                        } else {
                            format!("{previous}\n{content}")
                        }
                    } else {
                        content
                    };
                    if next.chars().count() > MAX_BOX_CHARS {
                        return Err(StoreError::Invalid(format!(
                            "box content exceeds {MAX_BOX_CHARS} characters"
                        )));
                    }
                    let next_description = if recreated {
                        description
                    } else {
                        description.or(existing_description)
                    };
                    if scope == "project" {
                        if next_description.is_none() {
                            return Err(StoreError::Invalid(
                                "project boxes require a non-empty `description`".to_owned(),
                            ));
                        }
                        ensure_no_secret(&next)?;
                    }
                    let kind = match &requested_kind {
                        Some(kind) => kind.clone(),
                        None if !recreated && scope != "project" => existing_kind,
                        None => "stable".to_owned(),
                    };
                    let tags = match &requested_tags {
                        Some(tags) => tags.clone(),
                        None if !recreated => existing_tags,
                        None => "[]".to_owned(),
                    };
                    // A deleted key starts a new history in place: revision 1,
                    // fresh creation time, and cleared title/description when omitted.
                    let revision = if recreated { 1 } else { current_rev + 1 };
                    let time_created = if recreated {
                        created
                    } else {
                        previous_created
                    };
                    transaction.execute(
                        "UPDATE context_box
                         SET content = ?2,
                             title = CASE WHEN ?9 = 1 THEN ?3 ELSE coalesce(?3, title) END,
                             description = CASE WHEN ?9 = 1 THEN ?4 ELSE coalesce(?4, description) END,
                             tags = ?5,
                             revision = ?10,
                             time_created = ?11, time_updated = ?6,
                             owner_session = ?7, deleted = 0, kind = ?8,
                             time_expired = NULL
                         WHERE id = ?1",
                        params![
                            &existing_id,
                            &next,
                            title,
                            next_description,
                            &tags,
                            created,
                            effective_owner.as_deref(),
                            &kind,
                            i64::from(recreated),
                            revision,
                            time_created,
                        ],
                    )?;
                    return query_box(transaction, &existing_id);
                }

                if let Some(expected) = expected_revision {
                    return Err(StoreError::Invalid(format!(
                        "revision conflict on box `{key}`: box does not exist yet (expected revision {expected})"
                    )));
                }
                if scope == "project" {
                    if description.is_none() {
                        return Err(StoreError::Invalid(
                            "project boxes require a non-empty `description`".to_owned(),
                        ));
                    }
                    ensure_no_secret(&content)?;
                }
                let kind = requested_kind.unwrap_or_else(|| "stable".to_owned());
                let tags = requested_tags.unwrap_or_else(|| "[]".to_owned());
                transaction.execute(
                    "INSERT INTO context_box
                        (id, project_id, root_id, owner_session, scope, key, title, description,
                         kind, tags, content, revision, time_created, time_updated, time_expired, deleted)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, 1, ?12, ?12, NULL, 0)",
                    params![
                        &id,
                        effective_project.as_deref(),
                        effective_root.as_deref(),
                        effective_owner.as_deref(),
                        &scope,
                        &key,
                        title,
                        description,
                        &kind,
                        &tags,
                        &content,
                        created,
                    ],
                )?;
                query_box(transaction, &id)
            })
        })
        .await
    }

    /// Targeted find-and-replace on a live, non-expired box.
    pub async fn edit_box(&self, edit: EditBox) -> Result<Value, StoreError> {
        validate_key(&edit.key)?;
        if edit.find.is_empty() {
            return Err(StoreError::Invalid("`find` must not be empty".to_owned()));
        }
        let scope = edit
            .scope
            .as_deref()
            .map(|value| validate_scope(Some(value)))
            .transpose()?;
        let time = now_ms();
        self.write(move |connection| {
            in_tx(connection, |transaction| {
                let resolved_project = match clean_opt(edit.project_id.as_deref()) {
                    Some(project_id) => Some(project_id.to_owned()),
                    None => project_for_session(transaction, clean_ref(&edit.root_id))?,
                };
                let Some(target) = resolve_live_box_for_write(
                    transaction,
                    clean_ref(&edit.root_id),
                    resolved_project.as_deref(),
                    scope.as_deref(),
                    clean_ref(&edit.owner_session),
                    &edit.key,
                )?
                else {
                    return Err(StoreError::NotFound(format!("box `{}`", edit.key)));
                };
                if target.time_expired.is_some() {
                    return Err(StoreError::Invalid(format!(
                        "box `{}` was expired by a compaction; revive it with box_meta or box_write first",
                        edit.key
                    )));
                }
                if let Some(expected) = edit.expected_revision
                    && target.revision != expected
                {
                    return Err(StoreError::Invalid(format!(
                        "revision conflict on box `{}`: expected revision {expected}, actual {}",
                        edit.key, target.revision
                    )));
                }
                let matches = target.content.match_indices(&edit.find).count();
                if matches == 0 {
                    return Err(StoreError::Invalid(format!(
                        "text to replace was not found in box `{}`",
                        edit.key
                    )));
                }
                if matches > 1 && !edit.replace_all {
                    return Err(StoreError::Invalid(format!(
                        "text matched {matches} times in box `{}`; provide more context or set replace_all=true",
                        edit.key
                    )));
                }
                let next = if edit.replace_all {
                    target.content.replace(&edit.find, &edit.replace)
                } else {
                    target.content.replacen(&edit.find, &edit.replace, 1)
                };
                if next.trim().is_empty() {
                    return Err(StoreError::Invalid(
                        "edit would make box empty; call box_delete instead".to_owned(),
                    ));
                }
                if next.chars().count() > MAX_BOX_CHARS {
                    return Err(StoreError::Invalid(format!(
                        "box content exceeds {MAX_BOX_CHARS} characters"
                    )));
                }
                if target.scope == "project" {
                    ensure_no_secret(&next)?;
                }
                let next_owner = clean_ref(&edit.owner_session)
                    .map(str::to_owned)
                    .or(target.owner_session);
                transaction.execute(
                    "UPDATE context_box
                     SET content = ?2, revision = revision + 1, time_updated = ?3,
                         owner_session = ?4
                     WHERE id = ?1",
                    params![&target.id, &next, time, next_owner.as_deref()],
                )?;
                query_box(transaction, &target.id)
            })
        })
        .await
    }
}
