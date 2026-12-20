use std::path::PathBuf;

use axum::Json;
use axum::extract::rejection::JsonRejection;
use axum::extract::{Path, State};
use axum::response::Response;
use escape_store::SessionPatch;
use escape_types::{
    ApiError, CompactionLevel, EventPayload, ModelRef, SessionAgentSelected, SessionId,
    SessionModelSelected,
};
use serde_json::{Value, json};

use super::super::bodies::CommandBody;
use super::slash::{
    ParsedFlagSlash, apply_foreman_flag, apply_heavy_flag, apply_root_tools_flag,
    apply_subagent_mode, command_flag_action,
};
use super::{admit, admit_compaction, build_prompt_extra};
use crate::AppState;
use crate::data::events::publish_durable;
use crate::data::{no_content, require_config, require_store, schema_error, session_not_found};
use crate::error::ErrorResponse;

pub async fn command(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    body: Result<Json<CommandBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Json(body) = body.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let Some(name) = body.name.filter(|name| !name.trim().is_empty()) else {
        return Err(ApiError::new(400, "BadRequestError", "name must not be empty").into());
    };
    let store = require_store(&state)?;
    let session = store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;
    let directory = session
        .pointer("/location/directory")
        .and_then(Value::as_str)
        .filter(|dir| !dir.is_empty())
        .map_or_else(|| state.directory().to_path_buf(), PathBuf::from);
    let config = require_config(&state)?;
    let scoped_commands = config.commands_for(&directory);
    let found = scoped_commands
        .iter()
        .find(|command| command.name == name)
        .cloned();
    // Unified builtin `/compact` / `/compaction` / `/compress` command with
    // optional grade (`1..=4` | `light|standard|deep|full`) and focus note.
    // A user markdown command with the exact same name keeps precedence.
    if CompactionLevel::is_command_name(&name) && found.is_none() {
        let args = CompactionLevel::parse_command_args(body.text.as_deref().unwrap_or(""));
        admit_compaction(&state, &session_id, None, body.delivery, args).await?;
        return Ok(no_content());
    }
    let raw_cmd_args = body.text.clone().unwrap_or_default();
    if found.is_none()
        && let Some(text) = expand_builtin_automation(config, &name, &raw_cmd_args)
    {
        let extra = build_prompt_extra(body.files, body.agents, body.skills, None)?;
        admit(&state, &session_id, None, text, extra, body.delivery).await?;
        return Ok(no_content());
    }
    if found.is_none()
        && let Some((parsed, arguments)) = command_flag_action(&name, &raw_cmd_args)
    {
        match parsed {
            ParsedFlagSlash::Mode {
                mode,
                depth_override,
                ..
            } => {
                apply_subagent_mode(&state, &session_id, mode, depth_override).await?;
            }
            ParsedFlagSlash::Heavy { action, .. } => {
                apply_heavy_flag(&state, &session_id, action).await?;
            }
            ParsedFlagSlash::Foreman { action, .. } => {
                apply_foreman_flag(&state, &session_id, action).await?;
            }
            ParsedFlagSlash::RootTools { action, .. } => {
                apply_root_tools_flag(&state, &session_id, action).await?;
            }
        }
        if !arguments.trim().is_empty() {
            let extra = build_prompt_extra(body.files, body.agents, body.skills, None)?;
            admit(
                &state,
                &session_id,
                None,
                arguments.trim().to_owned(),
                extra,
                body.delivery,
            )
            .await?;
        }
        return Ok(no_content());
    }
    let Some(command) = found else {
        return Err(ApiError::not_found(
            "CommandNotFoundError",
            format!("Command not found: {name}"),
        )
        .with("command", json!(name))
        .into());
    };
    apply_command_selection(&state, config, store, &session_id, &session, &command).await?;
    let arguments = body.text.unwrap_or_default();
    let text = if command.template.contains("$ARGUMENTS") {
        command.template.replace("$ARGUMENTS", &arguments)
    } else if arguments.trim().is_empty() {
        command.template.clone()
    } else {
        format!("{}\n\n{}", command.template.trim_end(), arguments)
    };
    if text.trim().is_empty() {
        return Err(ApiError::new(400, "BadRequestError", "text must not be empty").into());
    }
    let extra = build_prompt_extra(body.files, body.agents, body.skills, None)?;
    admit(&state, &session_id, None, text, extra, body.delivery).await?;
    Ok(no_content())
}

fn expand_builtin_automation(
    config: &escape_config::ConfigService,
    name: &str,
    raw_args: &str,
) -> Option<String> {
    if !name.eq_ignore_ascii_case("automation") {
        return None;
    }
    let enabled = config
        .merged_arc()
        .get("automations")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    if !enabled {
        return None;
    }
    let trimmed = raw_args.trim();
    Some(if trimmed.is_empty() {
        escape_runtime::AUTOMATION_COMMAND_PROMPT.to_owned()
    } else {
        format!("{}\n\n{trimmed}", escape_runtime::AUTOMATION_COMMAND_PROMPT)
    })
}

async fn apply_command_selection(
    state: &AppState,
    config: &escape_config::ConfigService,
    store: &escape_store::Store,
    session_id: &str,
    session: &Value,
    command: &escape_config::CommandInfo,
) -> Result<(), ErrorResponse> {
    let mut patch = SessionPatch::default();
    let mut events: Vec<(&'static str, Value, u32)> = Vec::new();

    if let Some(raw_agent) = command
        .agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let agent = escape_config::normalize_agent_id(raw_agent).to_owned();
        if config.agent(&agent).is_some() {
            let previous = session
                .get("agent")
                .and_then(Value::as_str)
                .map(str::to_owned);
            if previous.as_deref() != Some(agent.as_str()) {
                patch.agent = Some(agent.clone());
                let payload = SessionAgentSelected {
                    session_id: SessionId::from_wire(session_id),
                    agent,
                    previous,
                };
                events.push((
                    SessionAgentSelected::TYPE,
                    payload.data(),
                    SessionAgentSelected::VERSION,
                ));
            }
        }
    }

    if let Some(raw_model) = command
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        && let Ok(parsed) = escape_llm::parse_reference(raw_model)
    {
        let usable = state
            .catalog()
            .is_none_or(|catalog| catalog.model(&parsed.provider, &parsed.id).is_some());
        if usable {
            let model = ModelRef {
                id: parsed.id,
                provider_id: parsed.provider,
                variant: parsed
                    .variant
                    .filter(|v| !v.eq_ignore_ascii_case("default")),
                credential_id: None,
            };
            let previous = session
                .get("model")
                .and_then(|v| serde_json::from_value::<ModelRef>(v.clone()).ok());
            if previous.as_ref() != Some(&model) {
                patch.model = Some(json!(&model));
                let payload = SessionModelSelected {
                    session_id: SessionId::from_wire(session_id),
                    model,
                    previous,
                };
                events.push((
                    SessionModelSelected::TYPE,
                    payload.data(),
                    SessionModelSelected::VERSION,
                ));
            }
        }
    }

    if patch.agent.is_some() || patch.model.is_some() {
        store.patch_session(session_id, patch).await?;
        for (kind, data, version) in events {
            publish_durable(state, session_id, kind, data, version).await?;
        }
    }
    Ok(())
}
