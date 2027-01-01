
#[cfg(test)]
mod tests {
    use super::*;
    use escape_llm::{Catalog, Role};

    fn resolve_with_inputs(inputs: &[&str]) -> escape_llm::ResolvedModel {
        let snapshot = serde_json::json!({
            "test": {
                "id": "test",
                "name": "Test",
                "env": ["TEST_KEY"],
                "models": {
                    "m": {
                        "id": "m",
                        "type": "chat",
                        "name": "M",
                        "release_date": "2025-01-01",
                        "modalities": {"input": inputs, "output": ["text"]},
                        "capabilities": {"tools": {"supported": true}, "temperature": true},
                        "limit": {"context": 32000, "output": 4096},
                        "cost": {"text": {"input": {"price": 1}, "output": {"price": 1}}},
                        "api": {
                            "chat-completions": {
                                "base_url": "http://unused.invalid",
                                "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
                            }
                        }
                    }
                }
            }
        });
        let catalog = Catalog::from_snapshot(&snapshot.to_string()).expect("catalog");
        catalog.resolve("test/m").expect("model")
    }

    #[test]
    fn downgrade_unsupported_modalities_replaces_only_unsupported_parts() {
        let messages = vec![
            LlmMessage::new(
                Role::User,
                vec![
                    ContentPart::text("check these"),
                    ContentPart::image("image/png", "AAAA"),
                    ContentPart::document("application/pdf", "BBBB", Some("spec.pdf".to_owned())),
                ],
            ),
            LlmMessage::assistant("ok").with_reasoning("kept thought"),
        ];

        let text_only = resolve_with_inputs(&["text"]);
        let downgraded = downgrade_unsupported_modalities(&text_only, messages.clone());
        assert!(escape_llm::model_supports_request_modalities(
            &text_only,
            &downgraded
        ));
        assert_eq!(downgraded[0].content[0].as_text(), Some("check these"));
        assert_eq!(
            downgraded[0].content[1].as_text(),
            Some("[omitted image/png attachment: model does not support image input]")
        );
        assert_eq!(
            downgraded[0].content[2].as_text(),
            Some(
                "[omitted application/pdf attachment (spec.pdf): model does not support pdf input]"
            )
        );
        assert_eq!(downgraded[1].reasoning.as_deref(), Some("kept thought"));

        let vision_only = resolve_with_inputs(&["text", "image"]);
        let partial = downgrade_unsupported_modalities(&vision_only, messages);
        assert!(escape_llm::model_supports_request_modalities(
            &vision_only,
            &partial
        ));
        assert!(matches!(partial[0].content[1], ContentPart::Image { .. }));
        assert_eq!(
            partial[0].content[2].as_text(),
            Some(
                "[omitted application/pdf attachment (spec.pdf): model does not support pdf input]"
            )
        );
    }

    #[test]
    fn cap_replay_media_keeps_newest_within_count_and_byte_budgets() {
        // Test count cap: 10 small images -> newest 8 kept, oldest 2 omitted.
        let many: Vec<LlmMessage> = (0..10)
            .map(|i| {
                LlmMessage::new(
                    Role::User,
                    vec![
                        ContentPart::text(format!("msg-{i}")),
                        ContentPart::image("image/png", "AAAA"),
                    ],
                )
            })
            .collect();
        let capped = cap_replay_media(many);
        assert_eq!(capped.len(), 10);
        for (i, msg) in capped.iter().enumerate() {
            if i < 2 {
                assert!(
                    msg.content[1]
                        .as_text()
                        .is_some_and(|t| t.contains("omitted image/png attachment")),
                    "expected index {i} to be omitted"
                );
            } else {
                assert!(
                    matches!(msg.content[1], ContentPart::Image { .. }),
                    "expected index {i} to be kept"
                );
            }
        }

        // Test byte cap: 3 x 3.5 MiB images -> newest 2 fit (7 MiB <= 8 MiB), oldest omitted.
        let big = "A".repeat(3 * 1024 * 1024 + 512 * 1024);
        let heavy = vec![
            LlmMessage::new(
                Role::User,
                vec![ContentPart::image("image/png", big.clone())],
            ),
            LlmMessage::new(
                Role::User,
                vec![ContentPart::document(
                    "application/pdf",
                    big.clone(),
                    Some("report.pdf".to_owned()),
                )],
            ),
            LlmMessage::new(Role::User, vec![ContentPart::image("image/jpeg", big)]),
        ];
        let capped_heavy = cap_replay_media(heavy);
        assert!(
            capped_heavy[0].content[0]
                .as_text()
                .is_some_and(|t| t.contains("omitted image/png attachment"))
        );
        assert!(matches!(
            capped_heavy[1].content[0],
            ContentPart::Document { .. }
        ));
        assert!(matches!(
            capped_heavy[2].content[0],
            ContentPart::Image { .. }
        ));
    }

    #[test]
    fn prune_superseded_file_reads_replaces_only_older_duplicate_windows() {
        let body_a = "line A\n".repeat(120);
        let body_b = "line B\n".repeat(120);
        let body_c = "line C\n".repeat(120);
        let messages = vec![
            LlmMessage::new(
                Role::Assistant,
                vec![
                    ContentPart::ToolCall {
                        id: "c1".to_owned(),
                        name: "read".to_owned(),
                        input: serde_json::json!({"path": "src/lib.rs", "offset": 1, "limit": 50}),
                    },
                    ContentPart::ToolCall {
                        id: "c2".to_owned(),
                        name: "read".to_owned(),
                        input: serde_json::json!({"path": "src/lib.rs", "offset": 51, "limit": 50}),
                    },
                ],
            ),
            LlmMessage::new(
                Role::User,
                vec![
                    ContentPart::tool_result("c1", Some("read".to_owned()), body_a.clone(), false),
                    ContentPart::tool_result("c2", Some("read".to_owned()), body_b.clone(), false),
                ],
            ),
            LlmMessage::new(
                Role::Assistant,
                vec![ContentPart::ToolCall {
                    id: "c3".to_owned(),
                    name: "read".to_owned(),
                    input: serde_json::json!({"path": "src/lib.rs", "offset": 1, "limit": 50}),
                }],
            ),
            LlmMessage::new(
                Role::User,
                vec![ContentPart::tool_result(
                    "c3",
                    Some("read".to_owned()),
                    body_c.clone(),
                    false,
                )],
            ),
        ];

        let pruned = prune_superseded_file_reads(messages);
        match &pruned[1].content[0] {
            ContentPart::ToolResult { content, .. } => {
                assert!(content.starts_with("[superseded earlier read of `src/lib.rs`"));
            }
            other => panic!("expected tool result, got {other:?}"),
        }
        match &pruned[1].content[1] {
            ContentPart::ToolResult { content, .. } => assert_eq!(content, &body_b),
            other => panic!("expected tool result, got {other:?}"),
        }
        match &pruned[3].content[0] {
            ContentPart::ToolResult { content, .. } => assert_eq!(content, &body_c),
            other => panic!("expected tool result, got {other:?}"),
        }
    }

    #[test]
    fn forwarded_provider_targets_is_strictly_opt_in() {
        assert!(forwarded_provider_targets(None).is_empty());
        assert!(forwarded_provider_targets(Some(&serde_json::json!(false))).is_empty());
        assert_eq!(
            forwarded_provider_targets(Some(&serde_json::json!(true))),
            vec![
                ("anthropic", "x-anthropic-api-key"),
                ("openai", "x-openai-api-key")
            ]
        );
        assert_eq!(
            forwarded_provider_targets(Some(&serde_json::json!(["OpenAI", "unknown", "openai"]))),
            vec![("openai", "x-openai-api-key")]
        );
    }
}
