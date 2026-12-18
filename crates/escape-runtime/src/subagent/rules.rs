//! Harness orchestration rules (organizer nesting/level, foreman singleton,
//! sibling grants, foreman topic gating) and their structured `PolicyDenial`
//! mapping.

use escape_subagents::{MessageError, Role, SessionNode};
use escape_tools::ToolError;
use escape_types::payload::PolicyDenied;
use escape_types::{PolicyAlternative, PolicyDenial};
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::tree::{message_error, store_error};

pub(crate) const ALLOWED_CONVEYOR_TOPICS: [&str; 6] =
    ["build", "test", "conveyor", "deploy", "verification", "job"];

fn canonical_agent(agent: &str) -> String {
    escape_config::normalize_agent_id(agent.trim())
        .trim()
        .to_ascii_lowercase()
}

pub(crate) fn is_organizer_agent(agent: &str) -> bool {
    canonical_agent(agent) == "organizer"
}

pub(crate) fn is_foreman_agent(agent: &str) -> bool {
    canonical_agent(agent) == "foreman"
}

pub(crate) fn organizer_level_ok(flags: escape_config::SessionFlags) -> bool {
    flags.complex.allows_organizer()
}

fn append_reason(message: &str, denial: &PolicyDenial) -> String {
    let tag = format!("[reason_code={}", denial.reason_code);
    if message.contains(&tag) {
        return message.to_owned();
    }
    format!(
        "{message} [reason_code={}; {}]",
        denial.reason_code,
        denial.alternative.description.trim()
    )
}

/// Builds the compatible tool error and emits one durable `policy.denied`
/// event (best effort, like the turn-layer helper) for a harness denial.
pub(crate) async fn deny(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    prefix: &str,
    denial: PolicyDenial,
) -> ToolError {
    let payload = PolicyDenied {
        session_id: session.to_owned(),
        assistant_message_id: None,
        tool_call_id: None,
        tool: denial.tool.clone().unwrap_or_else(|| "subagent".to_owned()),
        action: denial.action.clone(),
        resource: denial.resource.clone(),
        reason_code: denial.reason_code.clone(),
        alternative: denial.alternative.clone(),
        message: denial.message.clone(),
        source: denial.source.clone(),
        mission_id: None,
    };
    if let Err(error) = runtime.emit(session, directory, payload).await {
        tracing::warn!(
            session = %session,
            reason_code = %denial.reason_code,
            error = %error,
            "could not publish durable policy.denied event for harness rule"
        );
    }
    let metadata = json!({
        "policy": serde_json::to_value(&denial).unwrap_or(Value::Null),
    });
    ToolError::new(format!(
        "{prefix}: {}",
        append_reason(&denial.message, &denial)
    ))
    .with_metadata(metadata)
}

pub(crate) async fn organizer_nesting_denied(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    caller_agent: &str,
    requested_agent: &str,
    requested_role: Role,
) -> ToolError {
    let denial = PolicyDenial::new(
        "organizer_nesting_denied",
        "subagent.spawn",
        requested_agent,
        PolicyAlternative::delegate(
            "engineer",
            "Delegate to the root session or parent coordinator, which may open an organizer.",
        ),
        format!(
            "organizer {caller_agent} may not spawn or continue another organizer (requested agent {requested_agent}, role {requested_role})"
        ),
        "builtin",
    )
    .with_tool("subagent");
    deny(runtime, session, directory, "SpawnForbiddenError", denial).await
}

pub(crate) async fn organizer_level_required(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    level: u8,
) -> ToolError {
    let denial = PolicyDenial::new(
        "organizer_level_required",
        "subagent.spawn",
        "organizer",
        PolicyAlternative::tool(
            "subagent",
            "enable /complex 4 and open organizer from root",
        ),
        format!(
            "organizer requires flags.complex.enabled=true and level >= {} (current complex level {level})",
            escape_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL
        ),
        "builtin",
    )
    .with_tool("subagent");
    deny(runtime, session, directory, "SpawnForbiddenError", denial).await
}

pub(crate) fn foreman_exists_denial(existing: &str) -> PolicyDenial {
    PolicyDenial::new(
        "foreman_exists",
        "subagent.spawn",
        "foreman",
        PolicyAlternative::tool(
            "subagent",
            format!(
                "Reuse the existing foreman session {existing} via subagent(sessionID=\"{existing}\")."
            ),
        ),
        format!(
            "a foreman session already exists in this session tree: {existing}; continue it instead of spawning another"
        ),
        "builtin",
    )
    .with_tool("subagent")
}

pub(crate) async fn foreman_exists(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    existing: &str,
) -> ToolError {
    deny(
        runtime,
        session,
        directory,
        "SpawnForbiddenError",
        foreman_exists_denial(existing),
    )
    .await
}

pub(crate) async fn foreman_partition_denied(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    existing: Option<&str>,
) -> ToolError {
    let alternative = existing.map_or_else(
        || {
            PolicyAlternative::tool(
                "subagent",
                "Spawn a single foreman session (foreman is a singleton per tree).",
            )
        },
        |id| {
            PolicyAlternative::tool(
                "subagent",
                format!(
                    "Reuse the existing foreman session {id} via subagent(sessionID=\"{id}\")."
                ),
            )
        },
    );
    let message = existing.map_or_else(
        || "foreman is a singleton per session tree; partition expansion would create multiple foreman sessions".to_owned(),
        |id| {
            format!(
                "foreman is a singleton per session tree; a foreman session already exists ({id}) and partition expansion is not allowed"
            )
        },
    );
    let denial = PolicyDenial::new(
        "foreman_exists",
        "subagent.spawn",
        "foreman",
        alternative,
        message,
        "builtin",
    )
    .with_tool("subagent");
    deny(runtime, session, directory, "SpawnForbiddenError", denial).await
}

pub(crate) fn peer_messaging_denied_denial(
    from: &str,
    to: &str,
    tool: &str,
    action: &str,
) -> PolicyDenial {
    PolicyDenial::new(
        "peer_messaging_denied",
        action,
        to,
        PolicyAlternative::tool(
            "subagent",
            format!("Ask your organizer to spawn you with allow_peers targeting {to}."),
        ),
        format!("sibling messaging from {from} to {to} requires an explicit allow_peers grant"),
        "builtin",
    )
    .with_tool(tool)
}

pub(crate) async fn message_denial(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    tool: &str,
    error: MessageError,
    to: &str,
) -> ToolError {
    match error {
        MessageError::PeerMessagingDenied { from, to } => {
            let denial = peer_messaging_denied_denial(&from, &to, tool, tool);
            deny(runtime, session, directory, "SiblingScopeError", denial).await
        }
        other => {
            let _ = to;
            message_error(&other)
        }
    }
}

pub(crate) async fn check_foreman_direct(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    tool: &str,
    prefix: &str,
    from: &SessionNode,
    to: &SessionNode,
) -> Result<(), ToolError> {
    if !is_foreman_agent(&to.agent) {
        return Ok(());
    }
    let from_is_root = from.depth == 0 && from.role == Role::Primary;
    if from_is_root || is_organizer_agent(&from.agent) {
        return Ok(());
    }
    let denial = PolicyDenial::new(
        "foreman_direct_denied",
        tool,
        to.id.clone(),
        PolicyAlternative::delegate(
            "organizer",
            "Message your organizer; organizer relays to foreman.",
        ),
        format!(
            "session {} ({}) may not message foreman {} directly; workers report to their organizer",
            from.id, from.agent, to.id
        ),
        "builtin",
    )
    .with_tool(tool);
    Err(deny(runtime, session, directory, prefix, denial).await)
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn check_conveyor_topic(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    tool: &str,
    prefix: &str,
    topic: Option<&str>,
    from: &SessionNode,
    to: &SessionNode,
) -> Result<(), ToolError> {
    let organizer_foreman = (is_organizer_agent(&from.agent) && is_foreman_agent(&to.agent))
        || (is_foreman_agent(&from.agent) && is_organizer_agent(&to.agent));
    if !organizer_foreman {
        return Ok(());
    }
    let valid = topic
        .map(|value| value.trim().to_ascii_lowercase())
        .filter(|value| ALLOWED_CONVEYOR_TOPICS.contains(&value.as_str()));
    if valid.is_some() {
        return Ok(());
    }
    let denial = PolicyDenial::new(
        "conveyor_topic_required",
        tool,
        to.id.clone(),
        PolicyAlternative::tool(
            "talk",
            format!(
                "Pass topic in {} when messaging foreman about conveyor work.",
                ALLOWED_CONVEYOR_TOPICS.join("|")
            ),
        ),
        format!(
            "organizer<->foreman {tool} requires a structured topic in {} (got {topic:?})",
            ALLOWED_CONVEYOR_TOPICS.join("|")
        ),
        "builtin",
    )
    .with_tool(tool);
    Err(deny(runtime, session, directory, prefix, denial).await)
}

/// Find a non-archived foreman session in `root_id`'s tree, excluding `exclude`.
pub(crate) async fn existing_foreman(
    runtime: &Runtime,
    root_id: &str,
    exclude: Option<&str>,
) -> Result<Option<String>, ToolError> {
    let rows = runtime
        .inner
        .config
        .store
        .session_tree(root_id, 1000)
        .await
        .map_err(|error| store_error(&error))?;
    Ok(rows
        .into_iter()
        .find(|row| {
            row.status != "archived"
                && exclude != Some(row.id.as_str())
                && is_foreman_agent(&row.agent)
        })
        .map(|row| row.id))
}

pub(crate) use super::allow_peers::{
    allow_peers_for_session, parse_allow_peers, write_allow_peers_metadata,
};
