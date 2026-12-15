use axum::http::{StatusCode, header};
use serde_json::json;

use super::*;

#[tokio::test]
async fn anthropic_and_gemini_tool_then_text_scripts() {
    let fake = FakeProvider::start(Script::ToolThenText {
        tool: "read".to_owned(),
        arguments: json!({"path": "a.txt"}),
        text: "all done".to_owned(),
    })
    .await
    .unwrap();
    let client = reqwest::Client::new();

    // Anthropic turn 1 -> tool_use
    let res1 = client
        .post(format!("{}/messages", fake.base_url()))
        .json(&json!({"messages": [{"role": "user", "content": [{"type": "text", "text": "go"}]}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(res1.status(), StatusCode::OK);
    let body1 = res1.text().await.unwrap();
    assert!(body1.contains("\"type\":\"tool_use\""), "{body1}");
    assert!(body1.contains("\"stop_reason\":\"tool_use\""), "{body1}");

    // Anthropic turn 2 (with tool_result) -> text
    let res2 = client
            .post(format!("{}/messages", fake.base_url()))
            .json(&json!({
                "messages": [{"role": "user", "content": [{"type": "tool_result", "tool_use_id": "call_fake_1", "content": "ok"}]}]
            }))
            .send()
            .await
            .unwrap();
    let body2 = res2.text().await.unwrap();
    assert!(body2.contains("\"text_delta\""), "{body2}");
    assert!(body2.contains("\"message_stop\""), "{body2}");

    // Gemini turn 1 -> functionCall
    let gem1 = client
        .post(format!(
            "{}/models/model:streamGenerateContent?alt=sse",
            fake.gemini_base_url()
        ))
        .json(&json!({"contents": [{"role": "user", "parts": [{"text": "go"}]}]}))
        .send()
        .await
        .unwrap();
    assert_eq!(gem1.status(), StatusCode::OK);
    let gbody1 = gem1.text().await.unwrap();
    assert!(gbody1.contains("\"functionCall\""), "{gbody1}");
    assert!(gbody1.contains("\"finishReason\":\"STOP\""), "{gbody1}");

    // Gemini turn 2 (with functionResponse) -> text
    let gem2 = client
            .post(format!("{}/models/model:streamGenerateContent?alt=sse", fake.gemini_base_url()))
            .json(&json!({"contents": [{"role": "user", "parts": [{"functionResponse": {"name": "read", "response": {"content": "ok"}}}]}]}))
            .send()
            .await
            .unwrap();
    let gbody2 = gem2.text().await.unwrap();
    assert!(gbody2.contains("\"text\":\"all \""), "{gbody2}");
    assert!(gbody2.contains("\"text\":\"done\""), "{gbody2}");
}

#[tokio::test]
async fn retry_after_once_and_premature_eof_scripts() {
    let client = reqwest::Client::new();

    let retry = FakeProvider::start(Script::RetryAfterOnce {
        status: 429,
        retry_after_secs: 2,
        then: Box::new(Script::Text("recovered".to_owned())),
    })
    .await
    .unwrap();
    let first = client
        .post(format!("{}/chat/completions", retry.base_url()))
        .json(&json!({"messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(first.status(), StatusCode::TOO_MANY_REQUESTS);
    assert_eq!(
        first
            .headers()
            .get(header::RETRY_AFTER)
            .unwrap()
            .to_str()
            .unwrap(),
        "2"
    );
    let second = client
        .post(format!("{}/chat/completions", retry.base_url()))
        .json(&json!({"messages": []}))
        .send()
        .await
        .unwrap();
    assert_eq!(second.status(), StatusCode::OK);
    let sbody = second.text().await.unwrap();
    assert!(sbody.contains("data: [DONE]"), "{sbody}");
    assert_eq!(retry.requests().len(), 2);

    let eof = FakeProvider::start(Script::PrematureEof).await.unwrap();
    let oa = client
        .post(format!("{}/chat/completions", eof.base_url()))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(oa.contains("partial") && !oa.contains("[DONE]"), "{oa}");

    let an = client
        .post(format!("{}/messages", eof.base_url()))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        an.contains("partial") && !an.contains("message_stop"),
        "{an}"
    );

    let ge = client
        .post(format!(
            "{}/models/model:streamGenerateContent?alt=sse",
            eof.gemini_base_url()
        ))
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .text()
        .await
        .unwrap();
    assert!(
        ge.contains("partial") && !ge.contains("finishReason"),
        "{ge}"
    );
}
