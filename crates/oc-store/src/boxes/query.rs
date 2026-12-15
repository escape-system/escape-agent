use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, Row};
use serde_json::{Map, Value, json};

use crate::error::StoreError;

use super::BOX_COLUMNS;
use super::resolve::{clean_opt_str, decode_tags};

#[derive(Clone, Copy)]
pub(super) struct BoxFilterArgs<'a> {
    pub(super) root_id: Option<&'a str>,
    pub(super) project_id: Option<&'a str>,
    pub(super) scope: Option<&'a str>,
    pub(super) session_id: Option<&'a str>,
    pub(super) kind: Option<&'a str>,
    pub(super) include_expired: bool,
    pub(super) prefix: Option<&'a str>,
    pub(super) tag: Option<&'a str>,
}

pub(super) fn append_filter_clauses(
    sql: &mut String,
    values: &mut Vec<SqlValue>,
    args: BoxFilterArgs<'_>,
) -> Result<(), StoreError> {
    let sid = args.session_id.and_then(clean_opt_str);
    match args.scope {
        Some("project") => {
            let pid = args.project_id.ok_or_else(|| {
                StoreError::Invalid("`project_id` is required when `scope=\"project\"`".to_owned())
            })?;
            sql.push_str(" AND scope = 'project' AND project_id = ?");
            values.push(SqlValue::Text(pid.to_owned()));
        }
        Some("tree") => {
            let root = args.root_id.ok_or_else(|| {
                StoreError::Invalid("`root_id` is required when `scope=\"tree\"`".to_owned())
            })?;
            sql.push_str(" AND root_id = ? AND scope = 'tree'");
            values.push(SqlValue::Text(root.to_owned()));
        }
        Some("session") => {
            let root = args.root_id.ok_or_else(|| {
                StoreError::Invalid("`root_id` is required when `scope=\"session\"`".to_owned())
            })?;
            sql.push_str(" AND root_id = ? AND scope = 'session'");
            values.push(SqlValue::Text(root.to_owned()));
            if let Some(sid) = sid {
                sql.push_str(" AND owner_session = ?");
                values.push(SqlValue::Text(sid.to_owned()));
            }
        }
        Some(_) | None => match (args.root_id, args.project_id) {
            (Some(root), Some(pid)) => {
                if let Some(sid) = sid {
                    sql.push_str(
                        " AND ((root_id = ? AND (scope = 'tree' OR (scope = 'session' AND owner_session = ?))) OR (scope = 'project' AND project_id = ?))",
                    );
                    values.push(SqlValue::Text(root.to_owned()));
                    values.push(SqlValue::Text(sid.to_owned()));
                    values.push(SqlValue::Text(pid.to_owned()));
                } else {
                    sql.push_str(
                        " AND ((root_id = ? AND scope IN ('tree', 'session')) OR (scope = 'project' AND project_id = ?))",
                    );
                    values.push(SqlValue::Text(root.to_owned()));
                    values.push(SqlValue::Text(pid.to_owned()));
                }
            }
            (Some(root), None) => {
                sql.push_str(" AND root_id = ?");
                values.push(SqlValue::Text(root.to_owned()));
                if let Some(sid) = sid {
                    sql.push_str(
                        " AND (scope = 'tree' OR (scope = 'session' AND owner_session = ?))",
                    );
                    values.push(SqlValue::Text(sid.to_owned()));
                }
            }
            (None, Some(pid)) => {
                sql.push_str(" AND scope = 'project' AND project_id = ?");
                values.push(SqlValue::Text(pid.to_owned()));
            }
            (None, None) => {
                return Err(StoreError::Invalid(
                    "`root_id` or `project_id` is required to query boxes".to_owned(),
                ));
            }
        },
    }
    if let Some(kind) = args.kind {
        sql.push_str(" AND kind = ?");
        values.push(SqlValue::Text(kind.to_owned()));
    }
    if !args.include_expired {
        sql.push_str(" AND time_expired IS NULL");
    }
    if let Some(prefix) = args.prefix.and_then(clean_opt_str) {
        sql.push_str(" AND key LIKE ? ESCAPE '\\'");
        values.push(SqlValue::Text(format!("{}%", escape_like(prefix))));
    }
    if let Some(tag) = args.tag.and_then(clean_opt_str) {
        sql.push_str(" AND EXISTS (SELECT 1 FROM json_each(context_box.tags) WHERE value = ?)");
        values.push(SqlValue::Text(tag.to_owned()));
    }
    Ok(())
}

fn escape_like(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if matches!(ch, '\\' | '%' | '_') {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

pub(super) fn parse_cursor(raw: &str) -> Result<(String, String), StoreError> {
    let Some((key, id)) = raw.split_once(':') else {
        return Err(StoreError::Invalid(
            "invalid box pagination cursor".to_owned(),
        ));
    };
    if key.is_empty() || id.is_empty() {
        return Err(StoreError::Invalid(
            "invalid box pagination cursor".to_owned(),
        ));
    }
    Ok((key.to_owned(), id.to_owned()))
}

pub(super) fn score_box_match(mut item: Value, needle_lower: &str) -> Option<Value> {
    let content = item
        .get("content")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let key = item
        .get("key")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let title = item
        .get("title")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let description = item
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let tags = item
        .get("tags")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(" ")
        })
        .unwrap_or_default();

    let (match_in, match_count, first_char_pos) =
        if let Some((count, pos)) = find_case_insensitive_matches(&content, needle_lower) {
            ("content", count, Some(pos))
        } else if key.to_lowercase().contains(needle_lower) {
            ("key", 1, None)
        } else if title.to_lowercase().contains(needle_lower) {
            ("title", 1, None)
        } else if description.to_lowercase().contains(needle_lower) {
            ("description", 1, None)
        } else if tags.to_lowercase().contains(needle_lower) {
            ("tags", 1, None)
        } else {
            return None;
        };

    let map = item.as_object_mut()?;
    map.insert("matchIn".to_owned(), Value::String(match_in.to_owned()));
    map.insert("matchCount".to_owned(), json!(match_count));
    if let Some(char_offset) = first_char_pos {
        let line = content
            .chars()
            .take(char_offset)
            .filter(|ch| *ch == '\n')
            .count()
            + 1;
        let snippet_start = char_offset.saturating_sub(60);
        let snippet: String = content.chars().skip(snippet_start).take(220).collect();
        let clean_snippet = snippet.split_whitespace().collect::<Vec<_>>().join(" ");
        map.insert("charOffset".to_owned(), json!(char_offset));
        map.insert("line".to_owned(), json!(line));
        map.insert("snippet".to_owned(), Value::String(clean_snippet));
    }
    Some(item)
}

fn find_case_insensitive_matches(haystack: &str, needle_lower: &str) -> Option<(usize, usize)> {
    let needle_chars: Vec<char> = needle_lower.chars().collect();
    if needle_chars.is_empty() {
        return None;
    }
    let mut hay_lower_chars: Vec<(usize, char)> = Vec::new();
    for (char_idx, ch) in haystack.chars().enumerate() {
        for lower in ch.to_lowercase() {
            hay_lower_chars.push((char_idx, lower));
        }
    }
    if hay_lower_chars.len() < needle_chars.len() {
        return None;
    }
    let mut count = 0usize;
    let mut first_pos = None;
    let mut idx = 0usize;
    while idx + needle_chars.len() <= hay_lower_chars.len() {
        let matched = needle_chars
            .iter()
            .enumerate()
            .all(|(offset, target)| hay_lower_chars[idx + offset].1 == *target);
        if matched {
            if first_pos.is_none() {
                first_pos = Some(hay_lower_chars[idx].0);
            }
            count += 1;
            idx += needle_chars.len();
        } else {
            idx += 1;
        }
    }
    first_pos.map(|pos| (count, pos))
}

pub(super) fn query_optional(
    connection: &Connection,
    sql: &str,
    values: impl rusqlite::Params,
) -> Result<Option<Value>, StoreError> {
    let mut statement = connection.prepare(sql)?;
    let mut rows = statement.query(values)?;
    match rows.next()? {
        Some(row) => Ok(Some(box_value(row)?)),
        None => Ok(None),
    }
}

pub(super) fn query_box(
    transaction: &rusqlite::Transaction<'_>,
    id: &str,
) -> Result<Value, StoreError> {
    let sql = format!("SELECT {BOX_COLUMNS} FROM context_box WHERE id = ?1");
    query_optional(transaction, &sql, [id])?
        .ok_or_else(|| StoreError::NotFound(format!("box {id}")))
}

pub(super) fn box_value(row: &Row<'_>) -> Result<Value, StoreError> {
    let id: String = row.get(0)?;
    let project_id: Option<String> = row.get(1)?;
    let root_id: Option<String> = row.get(2)?;
    let owner_session: Option<String> = row.get(3)?;
    let scope: String = row.get(4)?;
    let key: String = row.get(5)?;
    let title: Option<String> = row.get(6)?;
    let description: Option<String> = row.get(7)?;
    let kind: String = row.get(8)?;
    let tags: String = row.get(9)?;
    let content: String = row.get(10)?;
    let revision: i64 = row.get(11)?;
    let time_created: i64 = row.get(12)?;
    let time_updated: i64 = row.get(13)?;
    let time_expired: Option<i64> = row.get(14)?;

    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(id));
    if let Some(project_id) = project_id {
        map.insert("projectID".to_owned(), Value::String(project_id));
    }
    if let Some(root_id) = root_id {
        map.insert("rootID".to_owned(), Value::String(root_id));
    }
    if let Some(owner_session) = owner_session {
        map.insert("ownerSession".to_owned(), Value::String(owner_session));
    }
    map.insert("scope".to_owned(), Value::String(scope));
    map.insert("key".to_owned(), Value::String(key));
    if let Some(title) = title {
        map.insert("title".to_owned(), Value::String(title));
    }
    if let Some(description) = description {
        map.insert("description".to_owned(), Value::String(description));
    }
    map.insert("kind".to_owned(), Value::String(kind));
    map.insert(
        "tags".to_owned(),
        Value::Array(decode_tags(&tags)?.into_iter().map(Value::String).collect()),
    );
    map.insert("content".to_owned(), Value::String(content.clone()));
    map.insert("size".to_owned(), json!(content.chars().count()));
    map.insert("revision".to_owned(), json!(revision));
    map.insert("timeCreated".to_owned(), json!(time_created));
    map.insert("timeUpdated".to_owned(), json!(time_updated));
    if let Some(time_expired) = time_expired {
        map.insert("timeExpired".to_owned(), json!(time_expired));
    }
    Ok(Value::Object(map))
}
