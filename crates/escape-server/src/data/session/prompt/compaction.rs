
/// `POST /api/session/:sid/synthetic`
pub async fn synthetic(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<SyntheticBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    if body.text.trim().is_empty() {
        return Err(ApiError::new(400, "BadRequestError", "text must not be empty").into());
    }
    let store = require_store(&state)?;
    store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;

    let delivery = delivery_from_wire(body.delivery.as_deref())?;
    let id = body
        .id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| MessageId::new().into_inner());
    if store.get_message(&session_id, &id).await?.is_some() {
        return Err(ApiError::conflict(format!(
            "Synthetic message ID conflicts with an existing durable record: {id}"
        ))
        .into());
    }

    let mut payload = Map::new();
    payload.insert("text".to_owned(), Value::String(body.text));
    if let Some(description) = body.description {
        payload.insert("description".to_owned(), Value::String(description));
    }
    if let Some(metadata) = body.metadata {
        payload.insert("metadata".to_owned(), Value::Object(metadata));
    }

    // Synthetic input is never materialised here, whatever its delivery: the
    // runtime promotes the inbox row (mid-turn for `steer`, at settle for
    // `queue`), so a queued row cannot leak into the running turn.
    let item = store
        .enqueue(NewInbox {
            id: id.clone(),
            session_id: session_id.clone(),
            kind: "synthetic".to_owned(),
            payload: Value::Object(payload),
            delivery,
        })
        .await?;
    let pub_res = publish_enqueued(&state, &session_id, &id, &item).await;
    if pub_res.is_err() {
        tracing::error!(
            session = %session_id,
            inbox_id = %id,
            "failed to publish session.inbox.enqueued after synthetic commit; still notifying runtime"
        );
    }
    if let Some(runtime) = state.runtime() {
        runtime.cancel_session_retry(&session_id).await;
    }
    let notify_res = notify(&state, &session_id).await;
    pub_res?;
    notify_res?;
    Ok(Json(json!({ "data": item })))
}

/// Admit one `compaction` inbox row and wake the runtime.
///
/// Shared by `POST /compact`, `POST /command` (`compact` / `compaction` /
/// `compress`) and the raw slash prompt aliases, so every entry point drives the
/// exact same graded compaction pipeline and coalesces cleanly.
pub(super) async fn admit_compaction(
    state: &AppState,
    session_id: &str,
    id: Option<String>,
    delivery: Option<String>,
    args: CompactionCommandArgs,
) -> Result<Value, ErrorResponse> {
    let store = require_store(state)?;
    store
        .get_session(session_id)
        .await?
        .ok_or_else(|| session_not_found(session_id))?;

    let delivery = delivery_from_wire(delivery.as_deref())?;
    let mut extra_payload = Map::new();
    if args.explicit_level || args.level != CompactionLevel::Standard {
        extra_payload.insert("level".to_owned(), json!(args.level.as_str()));
    }
    if let Some(note) = args
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        extra_payload.insert("note".to_owned(), json!(note));
    }

    // Coalescing: admission is idempotent per session while a `compaction` row
    // is pending. Minting a second id would stack identical queued rows and a
    // second `session.inbox.enqueued`, and the runtime consumes the row before
    // it runs, so `/compact` + `/compaction` + `/compress` still execute one
    // compaction while merging any upgraded delivery, explicit grade, or note.
    // If the actor consumed the pending row mid-coalesce (`NotFound`), fall
    // through and enqueue a fresh compaction row instead of failing the call.
    let pending = store
        .list_inbox(session_id)
        .await?
        .into_iter()
        .find(|item| item.get("type").and_then(Value::as_str) == Some("compaction"));
    if let Some(existing) = pending
        && let Some(coalesced) =
            try_coalesce_compaction(state, store, session_id, existing, delivery, &extra_payload)
                .await?
    {
        return Ok(coalesced);
    }
    let id = id
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| MessageId::new().into_inner());
    let item = store
        .enqueue(NewInbox {
            id: id.clone(),
            session_id: session_id.to_owned(),
            kind: "compaction".to_owned(),
            payload: Value::Object(extra_payload),
            delivery,
        })
        .await?;
    let pub_res = publish_enqueued(state, session_id, &id, &item).await;
    if pub_res.is_err() {
        tracing::error!(
            session = %session_id,
            inbox_id = %id,
            "failed to publish session.inbox.enqueued after compaction commit; still notifying runtime"
        );
    }
    let notify_res = notify(state, session_id).await;
    pub_res?;
    notify_res?;
    let mut item = item;
    // Always present so a client can branch on one field instead of on a
    // missing one; the inbox row itself is unchanged.
    item["coalesced"] = json!(false);
    Ok(item)
}

async fn try_coalesce_compaction(
    state: &AppState,
    store: &escape_store::Store,
    session_id: &str,
    mut existing: Value,
    delivery: Delivery,
    extra_payload: &Map<String, Value>,
) -> Result<Option<Value>, ErrorResponse> {
    let mut upgraded_delivery = None;
    if let Some(existing_id) = existing
        .get("id")
        .and_then(Value::as_str)
        .map(str::to_owned)
    {
        if delivery == Delivery::Steer
            && existing.get("delivery").and_then(Value::as_str) != Some("steer")
        {
            match store
                .set_delivery(session_id, &existing_id, Delivery::Steer)
                .await
            {
                Ok(()) => {
                    existing["delivery"] = json!("steer");
                    upgraded_delivery = Some(existing_id.clone());
                }
                Err(StoreError::NotFound(_)) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        }
        if !extra_payload.is_empty() {
            let mut merged_payload = existing
                .get("payload")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            for (k, v) in extra_payload {
                merged_payload.insert(k.clone(), v.clone());
            }
            let updated = Value::Object(merged_payload);
            match store
                .update_inbox_payload(session_id, &existing_id, &updated)
                .await
            {
                Ok(()) => existing["payload"] = updated,
                Err(StoreError::NotFound(_)) => return Ok(None),
                Err(error) => return Err(error.into()),
            }
        }
    }
    let pub_res = if let Some(existing_id) = upgraded_delivery {
        let payload = SessionInboxDeliveryChanged {
            session_id: SessionId::from_wire(session_id),
            inbox_id: MessageId::from_wire(&existing_id),
            delivery: escape_types::Delivery::Steer,
        };
        let res = publish_durable(
            state,
            session_id,
            SessionInboxDeliveryChanged::TYPE,
            payload.data(),
            SessionInboxDeliveryChanged::VERSION,
        )
        .await;
        if res.is_err() {
            tracing::error!(
                session = %session_id,
                inbox_id = %existing_id,
                "failed to publish session.inbox.delivery.changed during compaction coalesce; still notifying runtime"
            );
        }
        res.map(|_| ())
    } else {
        Ok(())
    };
    let notify_res = notify(state, session_id).await;
    pub_res?;
    notify_res?;
    existing["coalesced"] = json!(true);
    Ok(Some(existing))
}

/// `POST /api/session/:sid/compact`
pub async fn compact(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<CompactBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let (level, explicit_level) = match body.level {
        None | Some(Value::Null) => (CompactionLevel::Standard, false),
        Some(value) => match CompactionLevel::parse_value(&value) {
            Some(level) => (level, true),
            None => {
                return Err(ApiError::new(
                    400,
                    "BadRequestError",
                    format!(
                        "invalid compaction level {value}: expected 1..=4 or light|standard|deep|full"
                    ),
                )
                .into());
            }
        },
    };
    let args = CompactionCommandArgs {
        level,
        explicit_level,
        note: body
            .note
            .map(|n| n.trim().to_owned())
            .filter(|n| !n.is_empty()),
    };
    let item = admit_compaction(&state, &session_id, body.id, body.delivery, args).await?;
    Ok(Json(json!({ "data": item })))
}

pub(super) fn build_prompt_extra(
    files: Option<Vec<Value>>,
    agents: Option<Vec<Value>>,
    skills: Option<Vec<Value>>,
    metadata: Option<Map<String, Value>>,
) -> Result<Map<String, Value>, ErrorResponse> {
    let mut extra = Map::new();
    if let Some(files) = files {
        extra.insert(
            "files".to_owned(),
            Value::Array(normalize_prompt_files(files)?),
        );
    }
    if let Some(agents) = agents {
        extra.insert("agents".to_owned(), Value::Array(agents));
    }
    if let Some(skills) = skills {
        extra.insert("skills".to_owned(), Value::Array(skills));
    }
    if let Some(metadata) = metadata {
        extra.insert("metadata".to_owned(), Value::Object(metadata));
    }
    Ok(extra)
}
