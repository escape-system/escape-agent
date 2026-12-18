use escape_llm::{Catalog, ContentPart, LlmClient, LlmEvent, LlmRequest};
use serde_json::json;

use crate::support::{FIXTURE, collect, find_tool_call, request, spawn};

#[tokio::test(flavor = "multi_thread")]
async fn openai_stream_text_tool_and_usage() {
    let (base, server, fake) = spawn().await;
    let client = LlmClient::new().unwrap();
    let events = collect(client.stream(request("test/alpha", base)).await.unwrap()).await;
    server.abort();

    assert!(events.contains(&LlmEvent::TextStart));
    assert!(events.contains(&LlmEvent::TextDelta {
        delta: "Hello ".to_string()
    }));
    assert!(events.contains(&LlmEvent::TextEnd {
        text: "Hello world".to_string()
    }));
    let (id, name, input) = find_tool_call(&events);
    assert_eq!((id, name), ("call_1", "read"));
    assert_eq!(input, &json!({"path": "a.txt"}));
    let finish = events
        .iter()
        .find_map(|event| match event {
            LlmEvent::Finish { reason, usage } => Some((reason, usage)),
            _ => None,
        })
        .expect("finish");
    assert_eq!(finish.0, "tool-calls");
    assert_eq!(finish.1.input_tokens, Some(10));
    assert_eq!(finish.1.output_tokens, Some(5));
    assert_eq!(finish.1.total_tokens, Some(15));
    assert_eq!(finish.1.cache_read_input_tokens, Some(2));

    let bodies = fake.bodies.lock().unwrap();
    let body = bodies.last().expect("request body");
    assert_eq!(body["model"], "alpha");
    assert_eq!(body["stream"], true);
    assert_eq!(body["tools"][0]["function"]["name"], "read");
    assert_eq!(body["messages"][0]["role"], "system");
}

#[tokio::test(flavor = "multi_thread")]
async fn openai_hungerg_max_effort_reaches_the_wire() {
    let (base, server, fake) = spawn().await;
    let client = LlmClient::new().unwrap();
    let events = collect(
        client
            .stream(request("test/hungerg-free#max", base))
            .await
            .unwrap(),
    )
    .await;
    server.abort();

    assert!(events.iter().any(|event| matches!(
        event,
        LlmEvent::Finish { reason, .. } if reason == "tool-calls"
    )));
    let bodies = fake.bodies.lock().unwrap();
    let body = bodies.last().expect("request body");
    assert_eq!(body["model"], "hungerg-free");
    assert_eq!(body["reasoning_effort"], "max");
}

#[tokio::test(flavor = "multi_thread")]
async fn openai_replays_reasoning_under_the_configured_field() {
    let (base, server, fake) = spawn().await;
    let client = LlmClient::new().unwrap();
    let mut req = request("test/deepseek-reasoner#high", base);
    req.messages = vec![
        escape_llm::LlmMessage::user("hello"),
        escape_llm::LlmMessage::new(
            escape_llm::Role::Assistant,
            vec![ContentPart::tool_call("prev", "read", json!({"path": "x"}))],
        )
        .with_reasoning("I should read x first."),
        escape_llm::LlmMessage::tool_result("prev", Some("read".to_string()), "ok", false),
    ];
    let _ = collect(client.stream(req).await.unwrap()).await;
    server.abort();

    let bodies = fake.bodies.lock().unwrap();
    let body = bodies.last().expect("request body");
    let assistant = body["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["role"] == "assistant")
        .expect("assistant message");
    // The provider's own field name carries the replayed reasoning.
    assert_eq!(assistant["reasoning_content"], "I should read x first.");
    assert!(assistant.get("reasoning").is_none());
    assert_eq!(body["reasoning_effort"], "high");
}

#[tokio::test(flavor = "multi_thread")]
async fn openai_omits_reasoning_when_model_lacks_scalar_reasoning_field() {
    let (base, server, fake) = spawn().await;
    let client = LlmClient::new().unwrap();
    let replayed_messages = vec![
        escape_llm::LlmMessage::user("hello"),
        escape_llm::LlmMessage::new(
            escape_llm::Role::Assistant,
            vec![ContentPart::tool_call("prev", "read", json!({"path": "x"}))],
        )
        .with_reasoning("I should read x first."),
        escape_llm::LlmMessage::tool_result("prev", Some("read".to_string()), "ok", false),
    ];

    // Standard OpenAI-compatible models without `compatibility.reasoning_field`
    // must not receive `reasoning_content` even when the transcript carries reasoning.
    let mut alpha_req = request("test/alpha", base.clone());
    alpha_req.messages = replayed_messages.clone();
    let _ = collect(client.stream(alpha_req).await.unwrap()).await;

    // Structured `reasoning_details` expects object arrays, never a bare string.
    let mut details_req = request("test/openrouter-structured", base.clone());
    details_req.messages = replayed_messages.clone();
    let _ = collect(client.stream(details_req).await.unwrap()).await;

    // Provider-level `compatibility.reasoningField` overlays are respected too.
    let mut catalog = Catalog::from_snapshot(FIXTURE).unwrap();
    catalog
        .apply_config(&json!({
            "test": {
                "compatibility": { "reasoningField": "reasoning" }
            }
        }))
        .unwrap();
    let mut overlay_model = catalog.resolve("test/alpha").unwrap();
    overlay_model.base_url = base;
    let mut overlay_req = LlmRequest::new(overlay_model);
    overlay_req.messages = replayed_messages;
    overlay_req.options.api_key = Some("test-key".to_string());
    let _ = collect(client.stream(overlay_req).await.unwrap()).await;
    server.abort();

    let bodies = fake.bodies.lock().unwrap();
    assert_eq!(bodies.len(), 3);

    let alpha_assistant = bodies[0]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .unwrap();
    assert!(alpha_assistant.get("reasoning_content").is_none());
    assert!(alpha_assistant.get("reasoning").is_none());

    let details_assistant = bodies[1]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .unwrap();
    assert!(details_assistant.get("reasoning_details").is_none());
    assert!(details_assistant.get("reasoning_content").is_none());

    let overlay_assistant = bodies[2]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|m| m["role"] == "assistant")
        .unwrap();
    assert_eq!(overlay_assistant["reasoning"], "I should read x first.");
    assert!(overlay_assistant.get("reasoning_content").is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn anthropic_content_blocks() {
    let (base, server, fake) = spawn().await;
    let client = LlmClient::new().unwrap();
    let events = collect(
        client
            .stream(request("test/claude-sonnet-4-5", base))
            .await
            .unwrap(),
    )
    .await;
    server.abort();

    assert!(events.contains(&LlmEvent::TextStart));
    assert!(events.contains(&LlmEvent::TextDelta {
        delta: "Hi".to_string()
    }));
    assert!(events.contains(&LlmEvent::TextEnd {
        text: "Hi".to_string()
    }));
    let (id, name, input) = find_tool_call(&events);
    assert_eq!((id, name), ("toolu_1", "read"));
    assert_eq!(input, &json!({"path": "b.txt"}));
    let finish = events
        .iter()
        .find_map(|event| match event {
            LlmEvent::Finish { reason, usage } => Some((reason, usage)),
            _ => None,
        })
        .expect("finish");
    assert_eq!(finish.0, "tool-calls");
    assert_eq!(finish.1.input_tokens, Some(6));
    assert_eq!(finish.1.output_tokens, Some(7));

    let bodies = fake.bodies.lock().unwrap();
    let body = bodies.last().expect("request body");
    assert_eq!(body["model"], "claude-sonnet-4-5");
    assert_eq!(body["stream"], true);
    assert_eq!(body["messages"][1]["role"], "assistant");
    assert_eq!(
        body["tools"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
    assert_eq!(
        body["system"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
    assert_eq!(
        body["messages"][0]["content"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
    assert_eq!(
        body["messages"][2]["content"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn gemini_function_call() {
    let (base, server, fake) = spawn().await;
    let client = LlmClient::new().unwrap();
    let events = collect(
        client
            .stream(request("test/gemini-pro", base))
            .await
            .unwrap(),
    )
    .await;
    server.abort();

    assert!(events.contains(&LlmEvent::TextDelta {
        delta: "Hey".to_string()
    }));
    let (id, name, input) = find_tool_call(&events);
    assert_eq!(id, "tool_1");
    assert_eq!(name, "read");
    assert_eq!(input, &json!({"path": "c.txt"}));
    let finish = events
        .iter()
        .find_map(|event| match event {
            LlmEvent::Finish { reason, usage } => Some((reason, usage)),
            _ => None,
        })
        .expect("finish");
    assert_eq!(finish.0, "tool-calls");
    assert_eq!(finish.1.input_tokens, Some(3));
    assert_eq!(finish.1.output_tokens, Some(3));
    assert_eq!(finish.1.reasoning_tokens, Some(1));

    let bodies = fake.bodies.lock().unwrap();
    let body = bodies.last().expect("request body");
    assert_eq!(body["contents"][0]["role"], "user");
    assert!(body["tools"][0]["functionDeclarations"][0]["parametersJsonSchema"].is_object());
    assert!(body["systemInstruction"]["parts"].is_array());
}

#[tokio::test(flavor = "multi_thread")]
async fn malformed_json_is_a_provider_error() {
    let (base, server, _) = spawn().await;
    let client = LlmClient::new().unwrap();
    let mut request = request("test/alpha", format!("{base}/bad"));
    request.options.api_key = None;
    let events = collect(client.stream(request).await.unwrap()).await;
    server.abort();
    assert!(events.iter().any(|event| matches!(
        event,
        LlmEvent::ProviderError { message } if message.contains("invalid OpenAI stream event")
    )));
}
