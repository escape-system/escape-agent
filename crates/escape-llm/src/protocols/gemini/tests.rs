
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn multi_turn_tool_names_preserve_earlier_turn_on_id_collision() {
        let messages = vec![
            LlmMessage::new(
                Role::Assistant,
                vec![ContentPart::tool_call(
                    "tool_1",
                    "read",
                    json!({"path": "a"}),
                )],
            ),
            LlmMessage::tool_result("tool_1", None, "contents", false),
            LlmMessage::new(
                Role::Assistant,
                vec![ContentPart::tool_call(
                    "tool_1",
                    "shell",
                    json!({"command": "ls"}),
                )],
            ),
            LlmMessage::tool_result("tool_1", None, "files", false),
        ];
        let mut tool_names = Map::new();
        let mut contents = Vec::new();
        for message in &messages {
            lower_message(message, &mut tool_names, &mut contents).expect("lower");
        }
        assert_eq!(contents.len(), 4);
        assert_eq!(
            contents[1]["parts"][0]["functionResponse"]["name"],
            json!("read")
        );
        assert_eq!(
            contents[1]["parts"][0]["functionResponse"]["id"],
            json!("tool_1")
        );
        assert_eq!(
            contents[3]["parts"][0]["functionResponse"]["name"],
            json!("shell")
        );
        assert_eq!(
            contents[3]["parts"][0]["functionResponse"]["id"],
            json!("tool_1")
        );
    }

    #[test]
    fn merges_consecutive_user_turns_omits_model_inline_data_and_validates_media() {
        use base64::Engine as _;
        use base64::engine::general_purpose::STANDARD;

        let png_b64 = STANDARD.encode(b"\x89PNG\r\n\x1a\npix");
        let messages = vec![
            LlmMessage::new(
                Role::Assistant,
                vec![
                    ContentPart::text("calling"),
                    ContentPart::image("image/png", png_b64.clone()),
                    ContentPart::tool_call("call_42", "read", json!({"path": "a"})),
                ],
            ),
            LlmMessage::tool_result("call_42", None, "file body", false),
            LlmMessage::new(
                Role::User,
                vec![
                    ContentPart::text("see image"),
                    ContentPart::image("image/jpeg", format!("data:image/jpeg;base64, {png_b64}")),
                ],
            ),
            LlmMessage::tool_result("", Some("ping".to_owned()), "pong", false),
        ];
        let mut tool_names = Map::new();
        let mut contents = Vec::new();
        for message in &messages {
            lower_message(message, &mut tool_names, &mut contents).expect("lower");
        }
        assert_eq!(contents.len(), 2, "{contents:?}");
        assert_eq!(contents[0]["role"], "model");
        assert!(
            contents[0]["parts"]
                .as_array()
                .unwrap()
                .iter()
                .all(|part| part.get("inlineData").is_none()),
            "model turn must not emit inlineData"
        );
        assert_eq!(contents[1]["role"], "user");
        let user_parts = contents[1]["parts"].as_array().unwrap();
        assert_eq!(user_parts.len(), 4);
        assert_eq!(user_parts[0]["functionResponse"]["id"], "call_42");
        assert_eq!(user_parts[0]["functionResponse"]["name"], "read");
        assert_eq!(user_parts[1]["text"], "see image");
        assert_eq!(user_parts[2]["inlineData"]["mimeType"], "image/png");
        assert_eq!(user_parts[2]["inlineData"]["data"], png_b64);
        assert!(user_parts[3]["functionResponse"].get("id").is_none());
        assert_eq!(user_parts[3]["functionResponse"]["name"], "ping");

        let err = lower_message(
            &LlmMessage::new(Role::User, vec![ContentPart::image("image/png", "")]),
            &mut tool_names,
            &mut contents,
        )
        .unwrap_err();
        assert!(matches!(err, LlmError::InvalidRequest { .. }));
    }
}
