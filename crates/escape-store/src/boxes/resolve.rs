use std::collections::BTreeSet;

use rusqlite::{OptionalExtension, Row, params};

use crate::error::StoreError;
use crate::secret::ensure_no_secret;

use super::{BOX_KINDS, BOX_SCOPES, MAX_BOX_KEY_CHARS};

pub(super) struct LiveBoxTarget {
    pub(super) id: String,
    pub(super) project_id: Option<String>,
    pub(super) root_id: Option<String>,
    pub(super) scope: String,
    pub(super) owner_session: Option<String>,
    pub(super) key: String,
    pub(super) title: Option<String>,
    pub(super) description: Option<String>,
    pub(super) tags: String,
    pub(super) content: String,
    pub(super) revision: i64,
    pub(super) time_expired: Option<i64>,
}

pub(super) fn resolve_live_box_for_write(
    transaction: &rusqlite::Transaction<'_>,
    root_id: Option<&str>,
    project_id: Option<&str>,
    scope: Option<&str>,
    owner_session: Option<&str>,
    key: &str,
) -> Result<Option<LiveBoxTarget>, StoreError> {
    const COLS: &str = "id, project_id, root_id, scope, owner_session, key, title, description, tags, content, revision, time_expired";
    let parse_row = |row: &Row<'_>| {
        Ok(LiveBoxTarget {
            id: row.get(0)?,
            project_id: row.get(1)?,
            root_id: row.get(2)?,
            scope: row.get(3)?,
            owner_session: row.get(4)?,
            key: row.get(5)?,
            title: row.get(6)?,
            description: row.get(7)?,
            tags: row.get(8)?,
            content: row.get(9)?,
            revision: row.get(10)?,
            time_expired: row.get(11)?,
        })
    };
    if (scope == Some("session") || scope.is_none())
        && let (Some(root), Some(owner)) = (root_id, owner_session)
    {
        let found = transaction
            .query_row(
                &format!(
                    "SELECT {COLS} FROM context_box
                     WHERE root_id = ?1 AND scope = 'session' AND owner_session = ?2
                       AND key = ?3 AND deleted = 0"
                ),
                params![root, owner, key],
                parse_row,
            )
            .optional()?;
        if found.is_some() || scope == Some("session") {
            return Ok(found);
        }
    }
    if scope == Some("session") {
        return Ok(None);
    }
    if (scope == Some("tree") || scope.is_none())
        && let Some(root) = root_id
    {
        let found = transaction
            .query_row(
                &format!(
                    "SELECT {COLS} FROM context_box
                     WHERE root_id = ?1 AND scope = 'tree' AND key = ?2 AND deleted = 0"
                ),
                params![root, key],
                parse_row,
            )
            .optional()?;
        if found.is_some() || scope == Some("tree") {
            return Ok(found);
        }
    }
    if scope == Some("tree") {
        return Ok(None);
    }
    if (scope == Some("project") || scope.is_none())
        && let Some(pid) = project_id
    {
        return transaction
            .query_row(
                &format!(
                    "SELECT {COLS} FROM context_box
                     WHERE project_id = ?1 AND scope = 'project' AND key = ?2 AND deleted = 0"
                ),
                params![pid, key],
                parse_row,
            )
            .optional()
            .map_err(Into::into);
    }
    Ok(None)
}

pub(super) fn ensure_session_exists(
    transaction: &rusqlite::Transaction<'_>,
    root: &str,
) -> Result<(), StoreError> {
    if root.trim().is_empty() {
        return Err(StoreError::Invalid("`root_id` is required".to_owned()));
    }
    let root_exists: Option<i64> = transaction
        .query_row("SELECT 1 FROM session_v2 WHERE id = ?1", [root], |row| {
            row.get(0)
        })
        .optional()?;
    if root_exists.is_none() {
        return Err(StoreError::NotFound(format!("session {root}")));
    }
    Ok(())
}

pub(super) fn project_for_session(
    transaction: &rusqlite::Transaction<'_>,
    session_id: Option<&str>,
) -> Result<Option<String>, StoreError> {
    let Some(sid) = session_id else {
        return Ok(None);
    };
    transaction
        .query_row(
            "SELECT project_id FROM session_v2 WHERE id = ?1",
            [sid],
            |row| row.get(0),
        )
        .optional()
        .map_err(Into::into)
}

pub(super) fn resolve_project_id(
    transaction: &rusqlite::Transaction<'_>,
    explicit: Option<&str>,
    fallback_session: Option<&str>,
) -> Result<String, StoreError> {
    let project_id = match explicit.and_then(clean_opt_str) {
        Some(pid) => pid.to_owned(),
        None => project_for_session(transaction, fallback_session)?.ok_or_else(|| {
            StoreError::Invalid("`project_id` is required for `project`-scoped boxes".to_owned())
        })?,
    };
    let exists: Option<i64> = transaction
        .query_row(
            "SELECT 1 FROM project WHERE id = ?1",
            [&project_id],
            |row| row.get(0),
        )
        .optional()?;
    if exists.is_none() {
        return Err(StoreError::NotFound(format!("project {project_id}")));
    }
    Ok(project_id)
}

pub(super) fn ensure_box_metadata_no_secret(
    title: Option<&str>,
    description: Option<&str>,
    tags: Option<&[String]>,
) -> Result<(), StoreError> {
    if let Some(title) = title {
        ensure_no_secret(title)?;
    }
    if let Some(description) = description {
        ensure_no_secret(description)?;
    }
    if let Some(tags) = tags {
        for tag in tags {
            ensure_no_secret(tag)?;
        }
    }
    Ok(())
}

pub(super) fn validate_kind(kind: &str) -> Result<(), StoreError> {
    if !BOX_KINDS.contains(&kind) {
        return Err(StoreError::Invalid(format!(
            "unknown box kind {kind:?}; expected `stable` or `temporary`"
        )));
    }
    Ok(())
}

pub(super) fn validate_scope(scope: Option<&str>) -> Result<String, StoreError> {
    let scope = scope
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("tree");
    if !BOX_SCOPES.contains(&scope) {
        return Err(StoreError::Invalid(format!(
            "unknown box scope {scope:?}; expected `tree`, `session`, or `project`"
        )));
    }
    Ok(scope.to_owned())
}

pub(super) fn clean_opt(value: Option<&str>) -> Option<&str> {
    value.and_then(clean_opt_str)
}

pub(super) fn clean_ref(value: &str) -> Option<&str> {
    clean_opt_str(value)
}

pub(super) fn clean_opt_str(value: &str) -> Option<&str> {
    let trimmed = value.trim();
    (!trimmed.is_empty()).then_some(trimmed)
}

pub(super) fn validate_key(key: &str) -> Result<(), StoreError> {
    if key.is_empty() || key.chars().count() > MAX_BOX_KEY_CHARS {
        return Err(StoreError::Invalid(format!(
            "box key must be 1..={MAX_BOX_KEY_CHARS} characters"
        )));
    }
    if !key.chars().all(|character| {
        character.is_ascii_lowercase()
            || character.is_ascii_digit()
            || matches!(character, '.' | '_' | '-')
    }) {
        return Err(StoreError::Invalid(
            "box key may only contain lowercase letters, digits, `.`, `_` and `-`".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn clean(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

pub(super) fn encode_tags(tags: &[String]) -> Result<String, StoreError> {
    let mut seen = BTreeSet::new();
    let mut cleaned = Vec::new();
    for tag in tags {
        let tag = tag.trim();
        if tag.is_empty() || !seen.insert(tag.to_owned()) {
            continue;
        }
        cleaned.push(tag.to_owned());
        if cleaned.len() >= 32 {
            break;
        }
    }
    Ok(serde_json::to_string(&cleaned)?)
}

pub(super) fn decode_tags(raw: &str) -> Result<Vec<String>, StoreError> {
    serde_json::from_str(raw)
        .map_err(|error| StoreError::Corrupt(format!("box tags are invalid: {error}")))
}
