
fn patch_mandatory_reasoning_low(
    wire_body: &serde_json::Value,
    provider_id: &str,
    base_url: &str,
    protocol: Protocol,
) -> Option<serde_json::Value> {
    let mut patched = wire_body.clone();
    let obj = patched.as_object_mut()?;
    match protocol {
        Protocol::OpenAiChat => {
            let is_openrouter = obj.contains_key("reasoning")
                || provider_id.eq_ignore_ascii_case("openrouter")
                || base_url.to_ascii_lowercase().contains("openrouter");
            if is_openrouter {
                obj.insert("reasoning".to_owned(), serde_json::json!({"effort": "low"}));
                if obj
                    .get("reasoning_effort")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|v| v.eq_ignore_ascii_case("none"))
                {
                    obj.remove("reasoning_effort");
                }
            } else {
                obj.insert(
                    "reasoning_effort".to_owned(),
                    serde_json::Value::String("low".to_owned()),
                );
            }
            if obj
                .get("enable_thinking")
                .and_then(serde_json::Value::as_bool)
                == Some(false)
            {
                obj.insert("enable_thinking".to_owned(), serde_json::Value::Bool(true));
            }
            if let Some(thinking) = obj
                .get_mut("thinking")
                .and_then(serde_json::Value::as_object_mut)
                && thinking.get("type").and_then(serde_json::Value::as_str) == Some("disabled")
            {
                thinking.insert(
                    "type".to_owned(),
                    serde_json::Value::String("enabled".to_owned()),
                );
            }
            Some(patched)
        }
        Protocol::OpenAiResponses => {
            let reasoning = obj
                .entry("reasoning".to_owned())
                .or_insert_with(|| serde_json::json!({}));
            if let Some(map) = reasoning.as_object_mut() {
                map.insert(
                    "effort".to_owned(),
                    serde_json::Value::String("low".to_owned()),
                );
                return Some(patched);
            }
            None
        }
        _ => None,
    }
}

fn is_encrypted_reasoning_replay_error(error: &LlmError) -> bool {
    let message = match error {
        LlmError::Http {
            status: 400 | 422,
            message,
            ..
        }
        | LlmError::InvalidRequest { message } => message.to_ascii_lowercase(),
        _ => return false,
    };
    [
        "encrypted_content could not be decrypted",
        "encrypted content could not be decrypted",
        "invalid encrypted_content",
        "invalid encrypted content",
        "could not verify encrypted reasoning",
        "unable to decrypt reasoning",
        "could not decrypt reasoning",
        "reasoning item was not found",
        "unknown reasoning item",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn strip_replayed_reasoning_items(wire_body: &mut serde_json::Value) -> bool {
    let mut removed = false;
    if let Some(items) = wire_body
        .get_mut("input")
        .and_then(serde_json::Value::as_array_mut)
    {
        let before = items.len();
        items.retain(|item| {
            item.get("type").and_then(serde_json::Value::as_str) != Some("reasoning")
        });
        if items.len() != before {
            removed = true;
        }
        for item in items.iter_mut() {
            if let Some(obj) = item.as_object_mut()
                && obj.remove("encrypted_content").is_some()
            {
                removed = true;
            }
        }
    }
    removed
}

fn requested_high_tier_effort(wire_body: &serde_json::Value) -> Option<String> {
    let effort = wire_body
        .get("reasoning_effort")
        .or_else(|| wire_body.pointer("/reasoning/effort"))
        .or_else(|| wire_body.pointer("/output_config/effort"))
        .or_else(|| wire_body.pointer("/generationConfig/thinkingConfig/thinkingLevel"))
        .and_then(serde_json::Value::as_str)?;
    let normalized = effort.trim().to_ascii_lowercase();
    matches!(normalized.as_str(), "max" | "xhigh").then_some(normalized)
}

fn should_downgrade_effort_to_high(
    error: &LlmError,
    requested_effort: &str,
    current_cap: Option<&str>,
) -> bool {
    if current_cap.is_some_and(|cap| protocols::thinking_level_rank(cap) <= 3) {
        return false;
    }
    let message = match error {
        LlmError::Http {
            status: 400 | 422,
            message,
            ..
        }
        | LlmError::InvalidRequest { message } => message.to_ascii_lowercase(),
        _ => return false,
    };
    let mentions_effort = message.contains("reasoning_effort")
        || message.contains("reasoning effort")
        || message.contains("reasoning.effort")
        || message.contains("output_config")
        || message.contains("thinking_level")
        || message.contains("thinkinglevel")
        || message.contains("effort");
    if !mentions_effort {
        return false;
    }
    message.contains("unsupported")
        || message.contains("invalid")
        || message.contains("not supported")
        || message.contains("unknown")
        || message.contains("allowed")
        || message.contains("expected")
        || message.contains("enum")
        || message.contains("one of")
        || message.contains("must be")
        || message.contains(&format!("\"{requested_effort}\""))
        || message.contains(&format!("'{requested_effort}'"))
        || message.contains(&format!("`{requested_effort}`"))
}

fn build_stream_state(
    response: reqwest::Response,
    model: &crate::catalog::ResolvedModel,
    timeouts: &Timeouts,
    deadline: Option<Instant>,
) -> StreamState {
    let routing_meta = crate::fireworks::extract_routing_meta(response.headers());
    let served_model_emitted = routing_meta
        .as_ref()
        .is_some_and(|meta| meta.served_model.is_some());
    let capture_body_model =
        crate::fireworks::is_fireworks_route(&model.provider.id, &model.base_url)
            || model
                .model_id()
                .eq_ignore_ascii_case(crate::fireworks::FIREWORKS_AUTO_MODEL_ID);
    let requested_model = model.model_id().to_owned();
    let mut pending = VecDeque::new();
    if let Some(meta) = routing_meta {
        pending.push_back(crate::event::LlmEvent::ResponseMeta {
            served_model: meta.served_model,
            trace_id: meta.trace_id,
        });
    }
    StreamState {
        body: Box::pin(response.bytes_stream()),
        parser: SseParser::new(),
        decoder: Decoder::new(model.protocol),
        pending,
        chunk_timeout: timeouts.chunk,
        deadline,
        finished: false,
        capture_body_model,
        requested_model,
        served_model_emitted,
    }
}

fn count_media_payload(messages: &[crate::event::LlmMessage]) -> (usize, usize) {
    messages.iter().flat_map(|message| &message.content).fold(
        (0usize, 0usize),
        |(parts, bytes), part| match part {
            crate::event::ContentPart::Image { data, .. }
            | crate::event::ContentPart::Document { data, .. } => {
                (parts + 1, bytes.saturating_add(data.len()))
            }
            _ => (parts, bytes),
        },
    )
}

/// Shared client used by runtimes that clone a handle into each session.
#[derive(Debug, Clone)]
pub struct SharedLlmClient(pub Arc<LlmClient>);

impl SharedLlmClient {
    pub fn new(client: LlmClient) -> Self {
        Self(Arc::new(client))
    }

    /// Borrow the underlying HTTP client pool.
    #[must_use]
    pub fn http_client(&self) -> &Client {
        self.0.http_client()
    }

    /// Return the latest HTTP rate-limit telemetry captured per provider.
    #[must_use]
    pub fn rate_limits(&self) -> Vec<ProviderRateLimit> {
        self.0.rate_limits()
    }
}
