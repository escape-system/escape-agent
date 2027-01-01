
#[test]
fn opendesign_style_metadata_and_architecture_parsing() {
    let body = json!({
        "object": "list",
        "data": [
            {
                "id": "deepseek-v4.1-flash-1214",
                "created": 1_797_206_400,
                "owned_by": "opendesign",
                "architecture": {
                    "input_modalities": ["text", "image", "file"],
                    "output_modalities": ["text"]
                },
                "metadata": {
                    "context_limit": 1_050_000,
                    "context_budget": 900_000,
                    "max_output_tokens": 65_536,
                    "capability": {
                        "tools": true,
                        "reasoning_field": "reasoning_content",
                        "supported_reasoning_efforts": ["low", "medium", "high"]
                    }
                }
            },
            {
                "id": "budget-only-model",
                "metadata": {
                    "context_budget": 200_000,
                    "output_limit": 32_768,
                    "capability": ["tool_calling", "vision"]
                }
            }
        ]
    });

    let target = chat_target(
        "opendesign",
        DiscoveryApi::OpenAiCompatible,
        "https://amr-link.open-design.ai/v1",
    )
    .with_package("@ai-sdk/openai-compatible");
    let models = parse_discovery_body(&body.to_string(), &target).expect("opendesign body parses");
    assert_eq!(models.len(), 2);

    let flash = models
        .iter()
        .find(|m| m.id == "deepseek-v4.1-flash-1214")
        .expect("flash");
    assert_eq!(flash.protocol, Protocol::OpenAiChat);
    assert_eq!(flash.limit.context, 1_050_000);
    assert_eq!(flash.limit.output, 65_536);
    assert!(flash.capabilities.tools);
    assert_eq!(flash.capabilities.input, vec!["text", "image", "pdf"]);
    assert_eq!(flash.capabilities.output, vec!["text"]);
    assert_eq!(
        flash
            .compatibility
            .as_deref()
            .and_then(|c| c.reasoning_field.as_deref()),
        Some("reasoning_content")
    );
    let efforts: Vec<&str> = flash.variants.iter().map(|v| v.id.as_str()).collect();
    assert_eq!(efforts, vec!["low", "medium", "high"]);

    let budget = models
        .iter()
        .find(|m| m.id == "budget-only-model")
        .expect("budget");
    assert_eq!(budget.limit.context, 200_000);
    assert_eq!(budget.limit.output, 32_768);
    assert!(budget.capabilities.tools);
    assert_eq!(budget.capabilities.input, vec!["text", "image"]);
}

#[test]
fn discovery_accepts_model_reasoning_coding_and_filters_non_chat_rows() {
    let body = json!({
        "object": "list",
        "data": [
            { "id": "k3.2-flash", "type": "reasoning" },
            { "id": "coder-pro", "type": "coding" },
            { "id": "claude-sonnet-5", "type": "model" },
            { "id": "text-embedding-3-large", "type": "model" },
            { "id": "whisper-large-v3", "type": "model" },
            { "id": "rerank-v3", "type": "model" },
            {
                "id": "bge-m3",
                "type": "model",
                "architecture": { "modality": "text->embeddings" }
            },
            {
                "id": "voice-synth",
                "type": "model",
                "architecture": { "output_modalities": ["audio"] }
            },
            { "id": "explicit-embed", "type": "embedding" },
            { "id": "explicit-audio", "type": "audio" },
            { "id": "explicit-rerank", "type": "rerank" }
        ]
    });
    let target = chat_target(
        "opendesign",
        DiscoveryApi::OpenAiCompatible,
        "https://amr-link.open-design.ai/v1",
    )
    .with_package("@ai-sdk/openai-compatible");
    let models = parse_discovery_body(&body.to_string(), &target).expect("mixed list parses");
    let ids: Vec<&str> = models.iter().map(|m| m.id.as_str()).collect();
    assert_eq!(ids, vec!["claude-sonnet-5", "coder-pro", "k3.2-flash"]);
}
