
#[allow(clippy::too_many_arguments)]
async fn execute_subagent_prompt(
    service: &AutomationService,
    row: &AutomationRow,
    prompt_text: &str,
    subagent: &str,
    model_override: Option<&str>,
    cause: AutomationRunCause,
    preserve_next_due: bool,
    started_ms: i64,
) -> Result<(), AutomationError> {
    let Some(parent_id) = row.session_id.as_ref() else {
        return settle_failure(
            service,
            row,
            cause,
            started_ms,
            "subagent automation requires a creator sessionID",
        )
        .await;
    };
    let parent_info = match service.load_session_info(parent_id.as_str()).await {
        Ok(info) => info,
        Err(error) => {
            return settle_failure(
                service,
                row,
                cause,
                started_ms,
                &format!("creator session unavailable: {error}"),
            )
            .await;
        }
    };
    let parent_node = service
        .inner
        .store
        .session_node(parent_id.as_str())
        .await?
        .ok_or_else(|| AutomationError::SessionNotFound(parent_id.as_str().to_owned()))?;
    let (next_status, next_due_at) =
        match next_schedule_after_launch(row, started_ms, preserve_next_due) {
            Ok(pair) => pair,
            Err(err) => return settle_failure(service, row, cause, started_ms, &err).await,
        };

    let next_run = row.run_count.saturating_add(1);
    let child_id = automation_run_session_id(&row.id, next_run);
    let msg_id = MessageId::new();
    let outcome = launch_outcome(row, cause, started_ms);
    let claim_status = if next_status == AutomationStatus::Done {
        AutomationStatus::Active
    } else {
        next_status
    };
    if !claim_prompt_run(
        service,
        row,
        claim_status,
        next_due_at,
        next_run,
        outcome,
        &child_id,
        &msg_id,
        started_ms,
    )
    .await?
    {
        return Ok(());
    }

    if let Err(err) = ensure_automation_child_session(
        service,
        row,
        &parent_info,
        parent_id,
        &parent_node.root_id,
        parent_node.depth,
        &child_id,
        next_run,
        subagent,
        model_override,
        started_ms,
    )
    .await
    {
        return record_claimed_prompt_failure(
            service,
            row,
            claim_status,
            next_run,
            cause,
            started_ms,
            &err,
        )
        .await;
    }

    let payload = json!({
        "text": prompt_text,
        "metadata": {
            "source": "automation",
            "automationID": row.id.as_str(),
            "automationName": row.name,
            "parentID": parent_id.as_str(),
            "cause": cause.as_str(),
        },
    });
    if let Err(error) = enqueue_prompt(service, &child_id, &msg_id, payload).await {
        return record_claimed_prompt_failure(
            service,
            row,
            claim_status,
            next_run,
            cause,
            started_ms,
            &format!("failed to enqueue subagent prompt: {error}"),
        )
        .await;
    }

    let mut claimed = row.clone();
    claimed.status = claim_status;
    claimed.run_count = next_run;
    let final_status = match service.inner.store.get_automation(&row.id).await? {
        Some(fresh) if fresh.status == AutomationStatus::Paused => AutomationStatus::Paused,
        _ => next_status,
    };
    let final_next_due = if final_status == AutomationStatus::Paused {
        None
    } else {
        next_due_at
    };
    settle_and_record_prompt(
        service,
        &claimed,
        cause,
        started_ms,
        true,
        PromptSettlement {
            status: final_status,
            next_due_at: final_next_due,
            run_count: next_run,
            outcome,
            output: format!("Started subagent {}", child_id.as_str()),
            target_session: child_id,
            message_id: msg_id,
        },
    )
    .await
}

async fn enqueue_prompt(
    service: &AutomationService,
    session_id: &SessionId,
    msg_id: &MessageId,
    payload: Value,
) -> Result<(), crate::RuntimeError> {
    service
        .inner
        .runtime
        .enqueue_and_emit(NewInbox {
            id: msg_id.as_str().to_owned(),
            session_id: session_id.as_str().to_owned(),
            kind: "synthetic".to_owned(),
            payload,
            delivery: Delivery::Steer,
        })
        .await?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn ensure_automation_child_session(
    service: &AutomationService,
    row: &AutomationRow,
    parent_info: &SessionInfo,
    parent_id: &SessionId,
    parent_root_id: &str,
    parent_depth: u32,
    child_id: &SessionId,
    run_number: u64,
    subagent: &str,
    model_override: Option<&str>,
    started_ms: i64,
) -> Result<(), String> {
    if service
        .inner
        .store
        .get_session(child_id.as_str())
        .await
        .map_err(|error| format!("failed to check automation child session: {error}"))?
        .is_some()
    {
        return Ok(());
    }
    let normalized_agent = escape_config::normalize_agent_id(subagent).to_owned();
    let model_ref = resolve_subagent_model(model_override, parent_info);
    let model_value = model_ref
        .as_ref()
        .and_then(|m| serde_json::to_value(m).ok());
    let title = format!("{} (#{run_number})", row.name);
    let metadata = json!({
        "automationID": row.id.as_str(),
        "automationRun": run_number,
    });
    let created_meta = metadata.as_object().cloned();
    service
        .inner
        .store
        .create_session_with_tree(
            NewSession {
                id: child_id.as_str().to_owned(),
                parent_id: Some(parent_id.as_str().to_owned()),
                project_id: parent_info.project_id.to_string(),
                directory: parent_info.location.directory.clone(),
                title: Some(title.clone()),
                agent: Some(normalized_agent.clone()),
                model: model_value,
                metadata: Some(metadata),
                permissions: None,
                time_created: started_ms,
            },
            NewSessionTree {
                root_id: parent_root_id.to_owned(),
                depth: parent_depth.saturating_add(1),
                role: "subagent".to_owned(),
                spawn_allowed: false,
            },
        )
        .await
        .map_err(|error| format!("failed to create automation child session: {error}"))?;
    let slug_tail = &child_id.as_str()[child_id.as_str().len().saturating_sub(6)..];
    let _ = service
        .inner
        .runtime
        .emit(
            child_id.as_str(),
            &parent_info.location.directory,
            escape_types::payload::SessionCreated {
                session_id: child_id.clone(),
                project_id: parent_info.project_id.clone(),
                location: parent_info.location.clone(),
                subpath: parent_info.subpath.clone(),
                parent_id: Some(parent_id.clone()),
                slug: format!("automation-{slug_tail}"),
                title: Some(title),
                agent: Some(normalized_agent),
                model: model_ref,
                metadata: created_meta,
                permissions: None,
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        )
        .await;
    Ok(())
}

fn resolve_subagent_model(
    model_override: Option<&str>,
    parent: &SessionInfo,
) -> Option<escape_types::ModelRef> {
    if let Some(raw) = model_override.map(str::trim).filter(|s| !s.is_empty()) {
        return crate::prompt::model_ref(&Value::String(raw.to_owned()));
    }
    parent.model.clone()
}
