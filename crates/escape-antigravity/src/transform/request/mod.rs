//! End-to-end transformation of `escape_llm::LlmRequest` into a Cloud Code Assist
//! `v1internal` request envelope.

mod convert;

#[cfg(test)]
mod tests;

use crate::accounts::ModelFamily;
use crate::config::AntigravityConfig;
use crate::constants::{ANTIGRAVITY_SYSTEM_INSTRUCTION, HeaderStyle};
use crate::signature_cache::SignatureCache;
use crate::thinking::{
    close_tool_loop_for_thinking, needs_thinking_recovery, repair_contents_thinking_with_options,
};
use crate::transform::claude::transform_claude_request;
use crate::transform::cross_model::sanitize_cross_model_contents;
use crate::transform::gemini::transform_gemini_request;
use crate::transform::model_resolver::{
    ResolvedTargetModel, ThinkingMode, resolve_antigravity_model,
};
use convert::{
    apply_catalog_variant_options, apply_style_override, generate_simple_uuid,
    messages_to_cloud_code_contents,
};
use escape_llm::LlmRequest;
use serde_json::{Map, Value, json};

/// Complete Cloud Code Assist envelope plus resolved routing metadata.
#[derive(Debug, Clone)]
pub struct TransformedRequest {
    /// Target model metadata (`actual_model`, `family`, `header_style`, `thinking`).
    pub resolved: ResolvedTargetModel,
    /// Full v1internal JSON payload ready to POST to `/v1internal:streamGenerateContent?alt=sse`.
    pub envelope: Value,
    /// Stable session key used for prompt caching & signature lookups.
    pub session_key: String,
    /// Generated `requestId` (`agent-<uuid>`).
    pub request_id: String,
}

/// Build the full Cloud Code Assist v1internal envelope from `request`.
#[allow(clippy::too_many_arguments)]
pub fn build_cloud_code_request(
    request: &LlmRequest,
    project_id: &str,
    session_key: &str,
    cfg: &AntigravityConfig,
    override_style: Option<HeaderStyle>,
    signature_cache: Option<&mut SignatureCache>,
    force_strip_thinking: bool,
    now_ms: i64,
) -> TransformedRequest {
    let variant = request.model.variant.as_ref().map(|v| v.id.as_str());
    let mut resolved = resolve_antigravity_model(&request.model.model.id, variant, cfg.cli_first);

    // Respect variant raw settings/body thinkingConfig / thinkingLevel / thinkingBudget options if supplied.
    if let Some(var) = request.model.variant.as_ref() {
        if let Some(settings) = var.settings.as_deref() {
            apply_catalog_variant_options(&mut resolved, settings);
        }
        if let Some(body) = var.body.as_deref() {
            apply_catalog_variant_options(&mut resolved, body);
        }
    }

    if let Some(style) = override_style {
        apply_style_override(&mut resolved, style);
    }

    let mut contents = messages_to_cloud_code_contents(&request.messages);

    // Cross-model hygiene + tool ID pairing.
    sanitize_cross_model_contents(&mut contents, resolved.family, cfg.tool_id_recovery);

    let thinking_enabled =
        !force_strip_thinking && !matches!(resolved.thinking, ThinkingMode::Disabled);
    let effective_thinking = if force_strip_thinking {
        ThinkingMode::Disabled
    } else {
        resolved.thinking.clone()
    };

    let allow_synthetic = !cfg.disable_synthetic_thought_signature;
    if cfg.session_recovery && needs_thinking_recovery(&contents, resolved.family) {
        repair_contents_thinking_with_options(
            &mut contents,
            resolved.family,
            thinking_enabled,
            cfg.keep_thinking && !force_strip_thinking,
            allow_synthetic,
            session_key,
            signature_cache,
            now_ms,
        );
        if resolved.family == ModelFamily::Claude
            && needs_thinking_recovery(&contents, resolved.family)
        {
            close_tool_loop_for_thinking(&mut contents);
        }
    } else {
        repair_contents_thinking_with_options(
            &mut contents,
            resolved.family,
            thinking_enabled,
            cfg.keep_thinking && !force_strip_thinking,
            allow_synthetic,
            session_key,
            signature_cache,
            now_ms,
        );
    }

    if cfg.disable_synthetic_thought_signature {
        remove_synthetic_thought_signatures(&mut contents);
    }

    let mut req_obj = Map::new();
    req_obj.insert("contents".to_owned(), Value::Array(contents));
    insert_system_instruction(&mut req_obj, &resolved, request);
    insert_tools_and_gen_config(&mut req_obj, request, session_key);

    match resolved.family {
        ModelFamily::Claude => transform_claude_request(
            &mut req_obj,
            &effective_thinking,
            cfg.claude_tool_hardening,
            cfg.tool_id_recovery,
        ),
        ModelFamily::Gemini => transform_gemini_request(&mut req_obj, &effective_thinking),
    }

    let request_id = format!("agent-{}", generate_simple_uuid());
    let user_agent = match resolved.header_style {
        HeaderStyle::Antigravity => "antigravity",
        HeaderStyle::GeminiCli => "gemini-cli",
    };

    let envelope = json!({
        "project": project_id,
        "model": resolved.actual_model,
        "request": Value::Object(req_obj),
        "requestType": "agent",
        "userAgent": user_agent,
        "requestId": request_id
    });

    TransformedRequest {
        resolved,
        envelope,
        session_key: session_key.to_owned(),
        request_id,
    }
}

fn insert_system_instruction(
    req_obj: &mut Map<String, Value>,
    resolved: &ResolvedTargetModel,
    request: &LlmRequest,
) {
    let mut sys_parts = Vec::new();
    if resolved.header_style == HeaderStyle::Antigravity {
        sys_parts.push(json!({ "text": ANTIGRAVITY_SYSTEM_INSTRUCTION }));
    }
    for s in &request.system {
        if !s.trim().is_empty() {
            sys_parts.push(json!({ "text": s }));
        }
    }
    if !sys_parts.is_empty() {
        req_obj.insert(
            "systemInstruction".to_owned(),
            json!({
                "role": "user",
                "parts": sys_parts
            }),
        );
    }
}

/// Conservative ceiling for a single Cloud Code output request. Models such as
/// Gemini 4 Hydrogen advertise a 262,144-token output limit; asking for that
/// whole budget up front is rejected upstream / stalls the turn. Callers may
/// request less (their value is honored); anything above is clamped to this cap
/// and to the model's own output limit.
pub const MAX_OUTPUT_TOKENS_CAP: u64 = 32_768;

/// Resolve the effective `maxOutputTokens` sent upstream.
fn effective_max_output_tokens(requested: Option<u64>, model_limit: u64) -> u64 {
    let base = requested.unwrap_or(model_limit.max(8192));
    if model_limit == 0 {
        return base.min(MAX_OUTPUT_TOKENS_CAP);
    }
    base.min(model_limit).min(MAX_OUTPUT_TOKENS_CAP)
}

fn remove_synthetic_thought_signatures(contents: &mut [Value]) {
    for msg in contents.iter_mut() {
        let Some(parts) = msg.get_mut("parts").and_then(Value::as_array_mut) else {
            continue;
        };
        for part in parts.iter_mut() {
            let is_sentinel = part
                .get("thoughtSignature")
                .and_then(Value::as_str)
                .is_some_and(|sig| sig == crate::constants::SKIP_THOUGHT_SIGNATURE);
            if is_sentinel && let Some(obj) = part.as_object_mut() {
                obj.remove("thoughtSignature");
            }
        }
    }
}

fn insert_tools_and_gen_config(
    req_obj: &mut Map<String, Value>,
    request: &LlmRequest,
    session_key: &str,
) {
    if !request.tools.is_empty() {
        let decls: Vec<Value> = request
            .tools
            .iter()
            .map(|t| {
                json!({
                    "name": t.name,
                    "description": t.description,
                    "parameters": t.input_schema
                })
            })
            .collect();
        req_obj.insert(
            "tools".to_owned(),
            json!([{ "functionDeclarations": decls }]),
        );
        if let Some(choice) = request
            .options
            .tool_choice
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let fcc = match choice.to_ascii_lowercase().as_str() {
                "none" => json!({ "mode": "NONE" }),
                "auto" => json!({ "mode": "AUTO" }),
                "required" | "any" => json!({ "mode": "ANY" }),
                _ => json!({
                    "mode": "ANY",
                    "allowedFunctionNames": [choice]
                }),
            };
            req_obj.insert(
                "toolConfig".to_owned(),
                json!({ "functionCallingConfig": fcc }),
            );
        }
    }

    let mut gen_cfg = Map::new();
    if let Some(temp) = request.options.temperature {
        gen_cfg.insert("temperature".to_owned(), json!(temp));
    }
    if let Some(top_p) = request.options.top_p {
        gen_cfg.insert("topP".to_owned(), json!(top_p));
    }
    gen_cfg.insert(
        "maxOutputTokens".to_owned(),
        json!(effective_max_output_tokens(
            request.options.max_output_tokens,
            request.model.model.limit.output,
        )),
    );
    if !gen_cfg.is_empty() {
        req_obj.insert("generationConfig".to_owned(), Value::Object(gen_cfg));
    }

    if !session_key.trim().is_empty() {
        req_obj.insert("sessionId".to_owned(), json!(session_key));
    }
}
