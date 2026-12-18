//! Subagent spawn `capabilities` grant parsing, validation and ledger
//! recording (`mission.capability.delegated`).

use escape_types::{CapabilityGrant, PolicyAlternative, PolicyDenial};
use serde_json::Value;

use crate::runtime::Runtime;

use super::types::parse_action;

/// Failure while validating optional `capabilities` input.
pub(crate) enum CapabilityInputError {
    Invalid(String),
    Denied(Box<PolicyDenial>),
}

/// Parses the optional `capabilities` spawn/continuation input (array of
/// dotted action strings or `{action, paths?, commands?}` grants) and validates
/// that the caller's effective profile holds every requested action.
pub(crate) async fn parse_capabilities_input(
    runtime: &Runtime,
    caller: &str,
    input: &Value,
) -> Result<Option<Vec<CapabilityGrant>>, CapabilityInputError> {
    let Some(raw) = input.get("capabilities").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let items = raw.as_array().ok_or_else(|| {
        CapabilityInputError::Invalid(
            "capabilities must be an array of capability grants or dotted action strings"
                .to_owned(),
        )
    })?;
    if items.is_empty() {
        return Ok(None);
    }
    let mut grants = Vec::with_capacity(items.len());
    for item in items {
        let grant = parse_grant(item)?;
        grants.push(grant);
    }
    let profile = runtime
        .effective_capability_profile(caller)
        .await
        .map_err(|error| {
            CapabilityInputError::Invalid(format!("capability profile lookup failed: {error}"))
        })?;
    for grant in &grants {
        let Some(action) = parse_action(&grant.action) else {
            return Err(CapabilityInputError::Invalid(format!(
                "unknown capability action {:?}",
                grant.action
            )));
        };
        if !profile.holds_action(action) {
            let denial = PolicyDenial::new(
                "capability_not_in_profile",
                action.as_str(),
                "capabilities",
                PolicyAlternative::delegate(
                    "organizer",
                    "Delegate the task to an organizer or update the mission capability profile.",
                ),
                format!(
                    "Action `{}` cannot be delegated to a child: session {caller} does not hold it in the effective mission capability profile.",
                    action.as_str()
                ),
                "capability_profile",
            )
            .with_tool("subagent");
            return Err(CapabilityInputError::Denied(Box::new(denial)));
        }
    }
    Ok(Some(grants))
}

fn parse_grant(item: &Value) -> Result<CapabilityGrant, CapabilityInputError> {
    if let Some(action) = item.as_str() {
        let action = action.trim();
        if action.is_empty() || parse_action(action).is_none() {
            return Err(CapabilityInputError::Invalid(format!(
                "unknown capability action {action:?}"
            )));
        }
        return Ok(CapabilityGrant {
            action: action.to_owned(),
            paths: None,
            commands: None,
        });
    }
    let Some(object) = item.as_object() else {
        return Err(CapabilityInputError::Invalid(
            "capability entries must be dotted action strings or objects {action, paths?, commands?}"
                .to_owned(),
        ));
    };
    let Some(action) = object
        .get("action")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    else {
        return Err(CapabilityInputError::Invalid(
            "capability grant object requires a non-empty `action`".to_owned(),
        ));
    };
    if parse_action(action).is_none() {
        return Err(CapabilityInputError::Invalid(format!(
            "unknown capability action {action:?}"
        )));
    }
    let paths = parse_string_list(object.get("paths"), "paths")?;
    let commands = parse_string_list(object.get("commands"), "commands")?;
    Ok(CapabilityGrant {
        action: action.to_owned(),
        paths,
        commands,
    })
}

fn parse_string_list(
    value: Option<&Value>,
    field: &str,
) -> Result<Option<Vec<String>>, CapabilityInputError> {
    let Some(value) = value.filter(|v| !v.is_null()) else {
        return Ok(None);
    };
    let items = value.as_array().ok_or_else(|| {
        CapabilityInputError::Invalid(format!("capability `{field}` must be an array of strings"))
    })?;
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let text = item.as_str().map(str::trim).unwrap_or_default();
        if text.is_empty() {
            return Err(CapabilityInputError::Invalid(format!(
                "capability `{field}` entries must be non-empty strings"
            )));
        }
        out.push(text.to_owned());
    }
    if out.is_empty() {
        return Ok(None);
    }
    Ok(Some(out))
}

/// Records a `mission.capability.delegated` ledger event for `child`.
pub(crate) async fn record_delegation(
    runtime: &Runtime,
    caller: &str,
    child: &str,
    grants: &[CapabilityGrant],
) -> Result<(), String> {
    let mission = runtime
        .ensure_active_mission(child, None)
        .await
        .map_err(|error| format!("could not resolve active mission for delegation: {error}"))?;
    runtime
        .delegate_capabilities(&mission.id, child, Some(caller), grants.to_vec())
        .await
        .map(|_| ())
        .map_err(|error| format!("could not record mission capability delegation: {error}"))
}
