mod policy;
mod quota;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::time::Duration;

use escape_config::{ConfigService, SessionFlags};
use escape_llm::{Activation, Catalog, ModelInfo, SharedLlmClient};
use escape_subagents::{Limits, ModelDefaults, Role};
use escape_tools::ToolError;
use escape_types::ModelRef;
use serde_json::{Map, Value};

use crate::runtime::Runtime;

use super::tree::{json_error, optional_str};

pub(crate) use policy::normalize_model_ref;
use policy::parse_models_policy;
pub use policy::{FallbackPolicy, ModelsPolicy, models_policy};
pub(crate) use quota::QuotaPolicy;

/// Resolved `subagents` configuration plus the per-agent overrides the tools
/// need.
#[derive(Debug, Clone, Default)]
pub(crate) struct SubagentSettings {
    pub(crate) limits: Limits,
    pub(super) timeout: Duration,
    pub(super) background_default: bool,
    pub(super) digest_model: Option<String>,
    pub(super) siblings_wake: bool,
    pub(super) overrides: BTreeMap<String, AgentOverride>,
    /// Cap on the child's final text embedded in the parent report.
    // 0 = unlimited (default)
    pub report_char_limit: usize,
    /// `models` control-plane policy (chains, quota, fallback).
    pub(crate) models: ModelsPolicy,
}

/// One `subagents.agents.<id>` entry.
#[derive(Debug, Clone, Default)]
pub(super) struct AgentOverride {
    pub(super) model: Option<String>,
    pub(super) role: Option<String>,
    pub(super) allow_spawn: Option<bool>,
    pub(super) max_children: Option<u32>,
}

/// Read the `subagents` config section, honoring the legacy
/// `experimental.subagent_depth` when `subagents.max_depth` is absent.
pub(crate) fn load_settings(config: &ConfigService) -> SubagentSettings {
    let merged = config.merged();
    let section = merged.get("subagents");
    let field = |name: &str| section.and_then(|value| value.get(name));

    let legacy_depth = merged
        .pointer("/experimental/subagent_depth")
        .and_then(Value::as_u64);
    let configured_depth = field("max_depth").and_then(Value::as_u64);
    if legacy_depth.is_some() {
        if configured_depth.is_some() {
            tracing::warn!(
                "both subagents.max_depth and experimental.subagent_depth are set; \
                 subagents.max_depth wins"
            );
        } else {
            tracing::warn!(
                "experimental.subagent_depth is deprecated; set subagents.max_depth instead"
            );
        }
    }
    let max_depth = configured_depth.or(legacy_depth).unwrap_or(3);

    let siblings = field("siblings");
    let sibling_field = |name: &str| siblings.and_then(|value| value.get(name));

    let limits = Limits {
        enabled: field("enabled").and_then(Value::as_bool).unwrap_or(true),
        max_depth: u32::try_from(max_depth).unwrap_or(u32::MAX),
        max_children: u32::try_from(
            field("max_children_per_session")
                .and_then(Value::as_u64)
                .unwrap_or(8),
        )
        .unwrap_or(u32::MAX),
        allow_spawn: field("allow_spawn")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        default_model: field("default_model")
            .and_then(Value::as_str)
            .map(str::to_owned),
        default_agent: field("default_agent")
            .and_then(Value::as_str)
            .unwrap_or("general")
            .to_owned(),
        siblings_enabled: sibling_field("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        allow_parent: sibling_field("allow_parent")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        max_messages_per_min: u32::try_from(
            sibling_field("max_messages_per_min")
                .and_then(Value::as_u64)
                .unwrap_or(20),
        )
        .unwrap_or(u32::MAX),
        max_writes_per_min: u32::try_from(
            sibling_field("max_writes_per_min")
                .and_then(Value::as_u64)
                .unwrap_or(20),
        )
        .unwrap_or(u32::MAX),
    };

    let timeout_seconds = field("timeout_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(600)
        .max(1);
    let mut overrides = BTreeMap::new();
    if let Some(agents) = field("agents").and_then(Value::as_object) {
        for (id, value) in agents {
            let canonical = escape_config::normalize_agent_id(id).to_owned();
            overrides.insert(canonical, parse_override(value));
        }
    }

    SubagentSettings {
        limits,
        timeout: Duration::from_secs(timeout_seconds),
        background_default: field("background_default")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        digest_model: field("digest_model")
            .and_then(Value::as_str)
            .map(str::to_owned),
        siblings_wake: sibling_field("wake")
            .and_then(Value::as_bool)
            .unwrap_or(true),
        overrides,
        // 0 = unlimited (default): nothing is dropped unless configured.
        report_char_limit: field("report_char_limit")
            .and_then(Value::as_u64)
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(0),
        models: parse_models_policy(&config.models_section()),
    }
}

fn parse_override(value: &Value) -> AgentOverride {
    AgentOverride {
        model: value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned),
        role: value.get("role").and_then(Value::as_str).map(str::to_owned),
        allow_spawn: value.get("allow_spawn").and_then(Value::as_bool),
        max_children: value
            .get("max_children")
            .and_then(Value::as_u64)
            .and_then(|value| u32::try_from(value).ok()),
    }
}

pub(super) fn settings(runtime: &Runtime) -> SubagentSettings {
    load_settings(&runtime.inner.config.config)
}

pub(crate) fn apply_flags_to_settings(
    resolved: &mut SubagentSettings,
    flags: SessionFlags,
    explicit_mode: Option<&str>,
) {
    if flags.complex.enabled {
        resolved.limits.max_depth = flags.complex.effective_max_depth();
        if let Some(max_children) = flags.complex.effective_max_children() {
            resolved.limits.max_children = max_children;
        }
        resolved.limits.allow_spawn = true;
        resolved.limits.siblings_enabled = true;
        if let Some(secs) = flags.complex.effective_timeout_secs() {
            let floor = Duration::from_secs(secs);
            if resolved.timeout < floor {
                resolved.timeout = floor;
            }
        }
    } else if flags.complex.max_depth.is_some() || explicit_mode == Some("basic") {
        resolved.limits.max_depth = flags.complex.effective_max_depth();
    }
}

/// Resolve [`SubagentSettings`] for `session_id` using session execution flags
/// (`flags.complex` level/depth and legacy `subagentMode` / `maxDepth`).
pub(crate) async fn settings_for_session(runtime: &Runtime, session_id: &str) -> SubagentSettings {
    let mut resolved = settings(runtime);
    let (flags, explicit_mode) =
        super::flags::session_flags_and_mode(runtime, session_id, None, None).await;
    apply_flags_to_settings(&mut resolved, flags, explicit_mode.as_deref());
    resolved
}

pub(super) fn available_agents_for_flags(
    config: &ConfigService,
    flags: SessionFlags,
) -> Vec<String> {
    let mut list = available_agents(config);
    if !flags.heavy.enabled {
        list.retain(|id| id != "heavy");
    }
    list
}

pub(super) fn available_agents(config: &ConfigService) -> Vec<String> {
    config
        .agents()
        .into_iter()
        .filter(|agent| {
            let mode = agent
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("primary");
            let hidden = agent
                .get("hidden")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            !hidden && (mode == "subagent" || mode == "all")
        })
        .filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

pub(super) fn primary_only_agents(config: &ConfigService) -> Vec<String> {
    config
        .agents()
        .into_iter()
        .filter(|agent| {
            let mode = agent
                .get("mode")
                .and_then(Value::as_str)
                .unwrap_or("primary");
            let hidden = agent
                .get("hidden")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            hidden || (mode != "subagent" && mode != "all")
        })
        .filter_map(|agent| agent.get("id").and_then(Value::as_str).map(str::to_owned))
        .collect()
}

pub(super) fn candidate_available_models(
    candidates: &[String],
    catalog: &Catalog,
    client: &SharedLlmClient,
    harness: Option<&dyn crate::runtime::HarnessTurnHook>,
) -> Vec<String> {
    let mut dynamic = client.dynamic_models();
    if let Some(hook) = harness {
        dynamic.extend(hook.dynamic_models());
    }
    let mut available = Vec::with_capacity(candidates.len());
    for raw in candidates {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(parsed) = escape_llm::catalog::parse_reference(trimmed) else {
            continue;
        };
        if catalog
            .provider(&parsed.provider)
            .is_some_and(|p| p.activation == Activation::Disabled)
        {
            continue;
        }
        let dyn_match = dynamic.iter().find(|m| {
            m.provider_id == parsed.provider
                && (m.id == parsed.id
                    || normalize_model_ref(&m.id) == normalize_model_ref(&parsed.id))
        });
        let cat_match = if dyn_match.is_some() {
            None
        } else {
            catalog.model(&parsed.provider, &parsed.id).or_else(|| {
                let target_norm = normalize_model_ref(&parsed.id);
                catalog
                    .provider_models(&parsed.provider)
                    .find(|m| normalize_model_ref(&m.id) == target_norm)
            })
        };
        if let Some(model) = dyn_match.or(cat_match) {
            let chat = model.kind.as_deref().is_none_or(|kind| kind == "chat");
            if !chat || !model.enabled {
                continue;
            }
            push_matched_model(&mut available, model, parsed.variant.as_deref());
            continue;
        }
        if let Some(hook) = harness
            && let Some(resolved) = hook.resolve_model(catalog, trimmed)
        {
            if catalog
                .provider(&resolved.model.provider_id)
                .is_some_and(|p| p.activation == Activation::Disabled)
            {
                continue;
            }
            let chat = resolved
                .model
                .kind
                .as_deref()
                .is_none_or(|kind| kind == "chat");
            if !chat || !resolved.model.enabled {
                continue;
            }
            let variant = resolved.variant.as_ref().map(|v| v.id.as_str());
            push_matched_model(&mut available, &resolved.model, variant);
        }
    }
    available
}

fn push_matched_model(available: &mut Vec<String>, model: &ModelInfo, variant: Option<&str>) {
    let reference = match variant {
        Some(v) if !v.eq_ignore_ascii_case("default") => {
            if !model.variants.iter().any(|existing| existing.id == v) {
                return;
            }
            format!("{}/{}#{v}", model.provider_id, model.id)
        }
        _ => format!("{}/{}", model.provider_id, model.id),
    };
    if !available.contains(&reference) {
        available.push(reference);
    }
}

pub(crate) fn model_defaults_for_agent(
    config: &ConfigService,
    settings: &SubagentSettings,
    agent: &str,
) -> ModelDefaults {
    let canonical = escape_config::normalize_agent_id(agent);
    let mut defaults = ModelDefaults::new();
    if let Some(agent_doc) = config.agent(canonical)
        && let Some(model) = agent_doc.get("model").and_then(crate::prompt::model_ref)
    {
        defaults
            .agent_models
            .insert(canonical.to_owned(), model.to_reference());
    }
    if let Some(over) = settings.overrides.get(canonical)
        && let Some(model) = &over.model
    {
        defaults
            .policy_models
            .insert(canonical.to_owned(), model.clone());
    }
    if let Some(model) = &settings.limits.default_model {
        defaults.default_model = Some(model.clone());
    }
    defaults
}

pub(crate) fn model_defaults(config: &ConfigService, settings: &SubagentSettings) -> ModelDefaults {
    let mut defaults = ModelDefaults::new();
    for agent in config.agents() {
        let Some(id) = agent.get("id").and_then(Value::as_str) else {
            continue;
        };
        if let Some(model) = agent.get("model").and_then(crate::prompt::model_ref) {
            defaults
                .agent_models
                .insert(id.to_owned(), model.to_reference());
        }
    }
    for (id, over) in &settings.overrides {
        if let Some(model) = &over.model {
            defaults.policy_models.insert(id.clone(), model.clone());
        }
    }
    if let Some(model) = &settings.limits.default_model {
        defaults.default_model = Some(model.clone());
    }
    defaults
}

pub(super) fn requested_role(
    input: &Value,
    settings: &SubagentSettings,
    agent: &str,
    caller_role: Role,
) -> Role {
    optional_str(input, "role")
        .or_else(|| {
            settings
                .overrides
                .get(agent)
                .and_then(|over| over.role.clone())
        })
        .map_or_else(
            || {
                if agent == "organizer" || (agent == "foreman" && caller_role != Role::Coordinator)
                {
                    Role::Coordinator
                } else {
                    Role::Subagent
                }
            },
            |role| match role.as_str() {
                "coordinator" => Role::Coordinator,
                _ => Role::Subagent,
            },
        )
}

pub(super) fn model_value(
    reference: &str,
    catalog: &Catalog,
    client: &SharedLlmClient,
    harness: Option<&dyn crate::runtime::HarnessTurnHook>,
) -> Result<Value, ToolError> {
    let resolved = match client.resolve_model(catalog, reference) {
        Ok(resolved) => resolved,
        Err(error) => {
            if let Some(hook) = harness
                && let Some(resolved) = hook.resolve_model(catalog, reference)
            {
                resolved
            } else {
                return Err(json_error(&error));
            }
        }
    };
    let model_ref = ModelRef {
        id: resolved.model.id.clone(),
        provider_id: resolved.model.provider_id.clone(),
        variant: resolved.variant.as_ref().map(|variant| variant.id.clone()),
        credential_id: None,
    };
    let mut value = Map::new();
    value.insert("id".to_owned(), Value::String(model_ref.id));
    value.insert(
        "providerID".to_owned(),
        Value::String(model_ref.provider_id),
    );
    if let Some(variant) = model_ref.variant {
        value.insert("variant".to_owned(), Value::String(variant));
    }
    Ok(Value::Object(value))
}
