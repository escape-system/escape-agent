
async fn create_handoff_session(
    store: &Store,
    source: &Value,
    source_id: &str,
    level: HandoffLevel,
    explicit_title: Option<&str>,
    model: &ModelRef,
    created: i64,
) -> Result<(String, String, Value), ErrorResponse> {
    let new_session_id = SessionId::new().into_inner();
    let directory = source
        .pointer("/location/directory")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let project_id = source
        .get("projectID")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let source_title = source.get("title").and_then(Value::as_str);
    let model_json = serde_json::to_value(model).map_err(|error| {
        ErrorResponse::from(ApiError::internal(format!(
            "model serialization failed: {error}"
        )))
    })?;
    let new_session = store
        .create_session(NewSession {
            id: new_session_id.clone(),
            parent_id: None,
            project_id: project_id.clone(),
            directory,
            title: Some(build_handoff_title(source_title, explicit_title, level)),
            agent: source
                .get("agent")
                .and_then(Value::as_str)
                .map(str::to_owned),
            model: Some(model_json),
            metadata: Some(build_handoff_metadata(
                source.get("metadata"),
                source_id,
                level,
                source_title,
                created,
            )),
            permissions: non_null(source.get("permissions")),
            time_created: created,
        })
        .await?;
    Ok((new_session_id, project_id, new_session))
}

/// `POST /api/session/:sid/handoff`
pub async fn handoff(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<HandoffBody>, JsonRejection>,
) -> Result<Json<Value>, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let level = parse_level(body.level.as_deref())?;
    let copy_existing = body.copy_existing_boxes.unwrap_or(true);
    let store = require_store(&state)?;
    let runtime = state.runtime().ok_or_else(runtime_unavailable)?;
    let source = require_session(store, &session_id).await?;
    let source_title = source.get("title").and_then(Value::as_str);

    let summarized = runtime
        .summarize_for_handoff(&session_id, level, body.note.as_deref(), body.model.clone())
        .await
        .map_err(map_handoff_runtime_error)?;
    let source_boxes = if copy_existing {
        list_source_portable_boxes(store, &session_id).await?
    } else {
        Vec::new()
    };
    let created = now_millis();
    let (new_session_id, project_id, new_session) = create_handoff_session(
        store,
        &source,
        &session_id,
        level,
        body.title.as_deref(),
        &summarized.model,
        created,
    )
    .await?;
    let (boxes, skipped) = persist_handoff_boxes(
        store,
        &new_session_id,
        &project_id,
        level,
        &summarized,
        &source_boxes,
    )
    .await;
    let message_id = MessageId::new().into_inner();
    let compaction_data = build_compaction_data(
        created,
        &session_id,
        source_title,
        level,
        &summarized,
        &boxes,
        &skipped,
    );
    store
        .append_message(NewMessage {
            id: message_id.clone(),
            session_id: new_session_id.clone(),
            kind: "compaction".to_owned(),
            data: compaction_data,
            time_created: created,
        })
        .await?;

    let event_data = created_event_data(&new_session, &state.info().version);
    publish_durable(
        &state,
        &new_session_id,
        escape_types::SessionCreated::TYPE,
        event_data,
        escape_types::SessionCreated::VERSION,
    )
    .await?;

    let mut handoff_payload = json!({
        "fromSessionID": session_id,
        "level": level.as_str(),
        "model": summarized.model,
        "messageID": message_id,
        "copyExistingBoxes": copy_existing,
        "boxes": boxes,
    });
    if !skipped.is_empty() {
        handoff_payload["skippedBoxes"] = json!(skipped);
    }
    Ok(Json(json!({
        "data": {
            "session": project_session(new_session),
            "handoff": handoff_payload,
        }
    })))
}
