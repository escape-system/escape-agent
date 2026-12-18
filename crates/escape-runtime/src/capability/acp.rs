//! ACP permission-hook parity for the single PDP: the effective capability
//! profile is carried into the external harness `system_append` marker (only
//! when narrowed) and evaluated against ACP permission snapshots.

use escape_types::{CapabilityProfile, PolicyDenial};

use super::denial::capability_denial;
use super::parse::parse_shell_intents;
use super::tools::tool_requires_capability;
use super::types::{
    CapabilityIntent, EffectiveCapabilityProfile, profile_from_wire_json, profile_wire_json,
};

const PROFILE_MARKER: &str = "[Mission Capability Profile]";
const PROFILE_PREFIX: &str = "JSON: ";

/// Returns the system-append block carrying the profile when narrowed.
#[must_use]
pub fn profile_prompt_block(profile: &EffectiveCapabilityProfile) -> Option<String> {
    if profile.is_unrestricted() {
        return None;
    }
    let json = serde_json::to_string(&profile_wire_json(profile)).ok()?;
    Some(format!(
        "{PROFILE_MARKER}\nEffective mission capability profile (server-enforced by the capability PDP):\n{PROFILE_PREFIX}{json}"
    ))
}

/// Parses the profile marker out of `system_append`.
#[must_use]
pub fn parse_profile_block(system_append: Option<&str>) -> Option<(CapabilityProfile, bool)> {
    let text = system_append?;
    let index = text.rfind(PROFILE_MARKER)?;
    let tail = &text[index..];
    let line = tail
        .lines()
        .find_map(|line| line.trim().strip_prefix(PROFILE_PREFIX))?;
    let value: serde_json::Value = serde_json::from_str(line).ok()?;
    profile_from_wire_json(&value)
}

/// ACP permission snapshot inputs relevant to capability evaluation.
#[derive(Debug, Clone, Copy)]
pub struct AcpPermissionInput<'a> {
    pub directory: &'a str,
    pub is_orchestration_mcp: bool,
    pub mcp_tool_name: Option<&'a str>,
    pub kind: Option<&'a str>,
    pub title: Option<&'a str>,
    pub command: Option<&'a str>,
}

/// Evaluates one ACP permission request against the effective profile.
#[must_use]
pub fn evaluate_acp_capability(
    profile: &CapabilityProfile,
    primary: bool,
    input: &AcpPermissionInput<'_>,
) -> Option<PolicyDenial> {
    let effective = EffectiveCapabilityProfile::new(
        "acp",
        "acp",
        None,
        profile.clone(),
        Vec::new(),
        false,
        primary,
    );
    let tool_label = input
        .mcp_tool_name
        .or(input.kind)
        .or(input.title)
        .unwrap_or("acp")
        .to_owned();
    let mut intents: Vec<CapabilityIntent> = Vec::new();
    if let Some(tool) = input.mcp_tool_name
        && let Some(action) = tool_requires_capability(tool)
    {
        intents.push(CapabilityIntent::new(action, tool.to_owned(), None, None));
    }
    if intents.is_empty() && input.is_orchestration_mcp {
        return None;
    }
    let title_lower = input.title.unwrap_or_default().to_ascii_lowercase();
    let kind_lower = input.kind.unwrap_or_default().to_ascii_lowercase();
    if intents.is_empty() {
        let is_mutation = matches!(kind_lower.as_str(), "edit" | "delete" | "move")
            || [
                "replace_file_content",
                "multi_replace_file_content",
                "write_to_file",
                "edit_file",
                "create_file",
                "delete_file",
                "move_file",
                "write file",
                "write to file",
                "create file",
                "replace file",
                "edit file",
            ]
            .iter()
            .any(|needle| title_lower.contains(needle));
        if is_mutation {
            let resource = input
                .command
                .or(input.title)
                .unwrap_or("mutation")
                .to_owned();
            intents.push(CapabilityIntent::new(
                escape_types::CapabilityAction::FsWrite,
                resource.clone(),
                None,
                Some(resource),
            ));
        } else if let Some(command) = input.command
            && !command.trim().is_empty()
            && is_execute_like(&kind_lower, &title_lower)
        {
            intents.extend(parse_shell_intents(command, input.directory));
        }
    }
    for intent in &intents {
        if let Err(reason) = effective.check_intent(input.directory, intent) {
            return Some(capability_denial(&tool_label, intent, &reason));
        }
    }
    None
}

fn is_execute_like(kind_lower: &str, title_lower: &str) -> bool {
    kind_lower == "execute"
        || title_lower.contains("run_command")
        || title_lower.contains("command")
        || title_lower.contains("shell")
        || title_lower.contains("terminal")
        || kind_lower.is_empty()
}
