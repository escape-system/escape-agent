
fn message_raw_json(
    connection: &rusqlite::Connection,
    data: &str,
    id: &str,
    session_id: &str,
    kind: &str,
    time_created: i64,
) -> Result<Box<serde_json::value::RawValue>, StoreError> {
    let trimmed = data.trim();
    if !trimmed.contains("\"patchRef\"")
        && !trimmed.contains("\"id\"")
        && !trimmed.contains("\"sessionID\"")
        && !trimmed.contains("\"type\"")
        && trimmed.starts_with('{')
        && trimmed.ends_with('}')
    {
        let mut out = String::with_capacity(trimmed.len() + 128);
        let inner = trimmed[1..trimmed.len() - 1].trim();
        let id_json = serde_json::to_string(id).map_err(StoreError::Json)?;
        let sid_json = serde_json::to_string(session_id).map_err(StoreError::Json)?;
        let kind_json = serde_json::to_string(kind).map_err(StoreError::Json)?;
        out.push('{');
        if !inner.is_empty() {
            out.push_str(inner);
            out.push(',');
        }
        out.push_str("\"id\":");
        out.push_str(&id_json);
        out.push_str(",\"sessionID\":");
        out.push_str(&sid_json);
        out.push_str(",\"type\":");
        out.push_str(&kind_json);
        if !trimmed.contains("\"time\"") {
            let _ = std::fmt::Write::write_fmt(
                &mut out,
                format_args!(",\"time\":{{\"created\":{time_created}}}"),
            );
        }
        out.push('}');
        if let Ok(raw) = serde_json::value::RawValue::from_string(out) {
            return Ok(raw);
        }
    }
    let mut value = db::decode_json(data)?;
    if data.contains("\"patchRef\"") {
        crate::blobs::hydrate_patch_refs_conn(connection, &mut value)?;
    }
    let composed = compose(value, id, session_id, kind, time_created)?;
    let encoded = serde_json::to_string(&composed).map_err(StoreError::Json)?;
    serde_json::value::RawValue::from_string(encoded).map_err(StoreError::Json)
}

fn message_value(connection: &rusqlite::Connection, row: &Row<'_>) -> Result<Value, StoreError> {
    let id: String = row.get(0)?;
    let session_id: String = row.get(1)?;
    let kind: String = row.get(2)?;
    let data: String = row.get(3)?;
    let time_created: i64 = row.get(4)?;
    let mut value = db::decode_json(&data)?;
    if data.contains("\"patchRef\"") {
        crate::blobs::hydrate_patch_refs_conn(connection, &mut value)?;
    }
    compose(value, &id, &session_id, &kind, time_created)
}

/// Adds the identity fields a wire message carries on top of its stored body.
pub(crate) fn compose(
    data: Value,
    id: &str,
    session_id: &str,
    kind: &str,
    time_created: i64,
) -> Result<Value, StoreError> {
    let Value::Object(mut map) = data else {
        return Err(StoreError::Corrupt(format!(
            "message {id} body is not a JSON object"
        )));
    };
    map.insert("id".to_owned(), Value::String(id.to_owned()));
    map.insert("sessionID".to_owned(), Value::String(session_id.to_owned()));
    map.insert("type".to_owned(), Value::String(kind.to_owned()));
    if !map.contains_key("time") {
        map.insert("time".to_owned(), json!({ "created": time_created }));
    }
    Ok(Value::Object(map))
}

/// Adds a `time.created` to an inbox payload so it can be promoted to a message.
pub(crate) fn body_with_time(payload: &Value, time_created: i64) -> Result<Value, StoreError> {
    let Value::Object(mut map) = payload.clone() else {
        return Err(StoreError::Invalid(
            "inbox payload must be a JSON object".to_owned(),
        ));
    };
    if !map.contains_key("time") {
        map.insert("time".to_owned(), json!({ "created": time_created }));
    }
    Ok(Value::Object(map))
}
