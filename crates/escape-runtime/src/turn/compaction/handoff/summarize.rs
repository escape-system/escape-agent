
impl Runtime {
    async fn build_handoff_prompt(
        &self,
        session_id: &str,
        level: HandoffLevel,
        note: Option<&str>,
        context: &[LlmMessage],
    ) -> Result<(Vec<LlmMessage>, Value), RuntimeError> {
        let root_id = self
            .inner
            .config
            .store
            .session_node(session_id)
            .await?
            .map_or_else(|| session_id.to_owned(), |node| node.root_id);
        let box_index = match self.box_index_rows_for(&root_id, session_id).await {
            Ok(rows) => crate::context_box::render_box_index(
                &root_id,
                &rows,
                crate::context_box::BOX_INDEX_MAX,
            ),
            Err(error) => {
                tracing::warn!(
                    session = %session_id,
                    %error,
                    "could not render box index for handoff summary"
                );
                String::new()
            }
        };
        let mission_state = self.compaction_mission_state(session_id).await;
        let instruction =
            handoff_summary_instruction(level, &box_index, note, Some(&mission_state));
        let (micro_keep_recent, micro_min_chars) = level.microcompact_params();
        let mut messages =
            microcompact_stale_tool_results(context, micro_keep_recent, micro_min_chars);
        strip_media_for_compaction(&mut messages);
        messages.push(LlmMessage::user(instruction));
        Ok((messages, mission_state))
    }

    /// Summarize `session_id` into a core handover summary plus level-appropriate
    /// structured context boxes using strictly the session's current model and
    /// thinking variant (or `model_override` from the active composer).
    /// Never mutates the source session, emits events on it, or walks fallback chains.
    pub async fn summarize_for_handoff(
        &self,
        session_id: &str,
        level: HandoffLevel,
        note: Option<&str>,
        model_override: Option<ModelRef>,
    ) -> Result<HandoffSummary, RuntimeError> {
        let raw_session = self
            .inner
            .config
            .store
            .get_session(session_id)
            .await?
            .ok_or_else(|| RuntimeError::SessionNotFound(session_id.to_owned()))?;
        let mut info = Self::parse_session(&raw_session)?;
        if let Some(override_model) = model_override {
            info.model = Some(override_model);
        }
        let directory = raw_session
            .pointer("/location/directory")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let context = self.load_context(session_id).await?;
        if context.is_empty() {
            return Err(RuntimeError::Config(
                "session has no messages to summarize".to_owned(),
            ));
        }
        let mut turn = self.resolve_turn_with_tools(&info, &directory, false)?;
        turn.system = crate::prompt::system_parts(
            turn.agent_system.as_deref(),
            &turn.tool_names,
            &turn.directory,
        );
        let (messages, mission_state) = self
            .build_handoff_prompt(session_id, level, note, &context)
            .await?;

        let cancel = Arc::new(CancelToken::new());
        let input_id = MessageId::new();
        let attempt = CompactionAttempt {
            session: session_id,
            turn: &turn,
            model: &turn.model,
            context: &context,
            messages: &messages,
            system: &turn.system,
            cancel: &cancel,
            input_id: &input_id,
        };
        let outcome = if let Some(hook) = self.harness_turn_hook_for_ref(&turn.model_ref) {
            self.compaction_harness_attempt(&attempt, &turn.model_ref, hook)
                .await
        } else {
            match self.open_compaction_stream(&attempt).await {
                Ok((stream, credential)) => {
                    read_compaction_summary_with_deltas(
                        self,
                        stream,
                        session_id,
                        &turn.directory,
                        &input_id,
                        &cancel,
                        credential,
                        false,
                    )
                    .await
                }
                Err(outcome) => *outcome,
            }
        };

        match outcome {
            CompactionOutcome::Produced {
                summary: raw,
                usage,
            } => {
                let (summary, boxes) = parse_handoff_output(&raw, level);
                Ok(HandoffSummary {
                    summary,
                    boxes,
                    model: turn.model_ref,
                    usage,
                    level,
                    mission_state,
                })
            }
            CompactionOutcome::Truncated { .. } => Err(RuntimeError::Config(
                "handoff summary reached output token limit".to_owned(),
            )),
            CompactionOutcome::Empty => {
                Err(RuntimeError::Config("handoff summary was empty".to_owned()))
            }
            CompactionOutcome::Cancelled => Err(RuntimeError::Cancelled),
            CompactionOutcome::Failed(failure) => {
                self.mark_compaction_key(
                    &turn.model.provider.id,
                    failure.credential.as_ref(),
                    &failure.error,
                );
                Err(RuntimeError::Llm(failure.error))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn handoff_level_parses_aliases_and_maps_compaction_levels() {
        assert_eq!(HandoffLevel::parse("low"), Some(HandoffLevel::Low));
        assert_eq!(HandoffLevel::parse("minimal"), Some(HandoffLevel::Low));
        assert_eq!(HandoffLevel::parse("MID"), Some(HandoffLevel::Mid));
        assert_eq!(HandoffLevel::parse("medium"), Some(HandoffLevel::Mid));
        assert_eq!(HandoffLevel::parse("max"), Some(HandoffLevel::Max));
        assert_eq!(HandoffLevel::parse("full"), Some(HandoffLevel::Max));
        assert_eq!(HandoffLevel::parse("ultra"), None);

        assert!(!HandoffLevel::Low.uses_boxes());
        assert!(HandoffLevel::Mid.uses_boxes());
        assert!(HandoffLevel::Max.uses_boxes());
        assert_eq!(HandoffLevel::Low.compaction_level(), CompactionLevel::Deep);
        assert_eq!(
            HandoffLevel::Mid.compaction_level(),
            CompactionLevel::Standard
        );
        assert_eq!(HandoffLevel::Max.compaction_level(), CompactionLevel::Light);
    }

    #[test]
    fn sanitize_and_unique_box_keys_enforce_store_rules() {
        assert_eq!(
            sanitize_box_key("Handoff/Files Inventory!"),
            "handoff-files-inventory"
        );
        assert_eq!(sanitize_box_key("///"), "handoff-context");
        let long = "a".repeat(100);
        assert_eq!(sanitize_box_key(&long).len(), MAX_BOX_KEY_CHARS);

        let mut used = BTreeSet::new();
        assert_eq!(unique_box_key("handoff-files", &mut used), "handoff-files");
        assert_eq!(
            unique_box_key("handoff-files", &mut used),
            "handoff-files-2"
        );
    }

    #[test]
    fn parses_xml_summary_and_boxes_including_code_and_quotes() {
        let raw = r#"
<handoff-summary>
Goal: Finish phase 2. Keep strict offline tests.
</handoff-summary>
<box key="handoff/state" title="State & Constraints" description="Goal and phase matrix">
- Phase 1 done
- Constraint: `x = "quoted"`
</box>
<box key="handoff/state" title="Errors" description="Dead ends">
```rust
let msg = "boom";
```
</box>
"#;
        let (summary, boxes) = parse_handoff_output(raw, HandoffLevel::Max);
        assert_eq!(summary, "Goal: Finish phase 2. Keep strict offline tests.");
        assert_eq!(boxes.len(), 2);
        assert_eq!(boxes[0].key, "handoff-state");
        assert_eq!(boxes[0].title, "State & Constraints");
        assert!(boxes[0].content.contains("`x = \"quoted\"`"));
        assert_eq!(boxes[1].key, "handoff-state-2");
        assert!(boxes[1].content.contains("let msg = \"boom\";"));
    }

    #[test]
    fn falls_back_to_markdown_sections_for_mid_and_max_and_inline_for_low() {
        let md = "Executive line.\n\n## Goal\nFinish migration.\n\n## Files\n- a.rs\n\n## Tests\nAll green.";
        let (low_summary, low_boxes) = parse_handoff_output(md, HandoffLevel::Low);
        assert!(low_boxes.is_empty());
        assert!(low_summary.contains("Finish migration."));

        let (max_summary, max_boxes) = parse_handoff_output(md, HandoffLevel::Max);
        assert_eq!(max_summary, "Executive line.");
        assert_eq!(max_boxes.len(), 3);
        assert_eq!(max_boxes[0].key, "handoff-goal");
        assert_eq!(max_boxes[1].key, "handoff-files");
        assert_eq!(max_boxes[2].key, "handoff-tests");
    }

    #[test]
    fn handoff_instruction_scales_guidance_and_attaches_focus_note() {
        let low = handoff_summary_instruction(HandoffLevel::Low, "", None, None);
        let mid = handoff_summary_instruction(HandoffLevel::Mid, "", Some("Focus on tests"), None);
        let max = handoff_summary_instruction(HandoffLevel::Max, "- box/a: spec", None, None);

        assert!(low.contains("LOW (minimal inline checkpoint"));
        assert!(mid.contains("MID (hybrid"));
        assert!(mid.contains("Focus on tests"));
        assert!(max.contains("MAX (hybrid"));
        assert!(max.contains("handoff-errors"));
        assert!(max.contains("box/a: spec"));
    }
}
