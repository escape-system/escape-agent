
#[cfg(test)]
mod tests {
    use super::*;
    use escape_observer::ObserverAction;
    use serde_json::json;

    fn verdict(kind: RepairKind, args: Value) -> escape_observer::ObserverVerdict {
        escape_observer::ObserverVerdict {
            action: ObserverAction::Repair,
            target: Some("ses_target".to_owned()),
            reason: "the target is stuck".to_owned(),
            message: Some("verdict message".to_owned()),
            repair: Some(escape_observer::Repair {
                kind: Some(kind),
                args,
            }),
            goal_evidence: Vec::new(),
        }
    }

    #[test]
    fn switch_model_without_args_maps_to_an_empty_model() {
        let command = command_from_verdict(&verdict(RepairKind::SwitchModel, json!({})))
            .expect("missing model is resolved by the runtime");
        assert!(
            matches!(&command, RepairCommand::SwitchModel { session_id, model, .. }
                if session_id == "ses_target" && model.is_empty()),
            "unexpected command: {command:?}"
        );
    }

    #[test]
    fn switch_model_keeps_an_explicit_model() {
        let command = command_from_verdict(&verdict(
            RepairKind::SwitchModel,
            json!({"model": "test/beta"}),
        ))
        .expect("explicit model");
        assert!(
            matches!(&command, RepairCommand::SwitchModel { model, .. } if model == "test/beta"),
            "unexpected command: {command:?}"
        );
    }

    #[test]
    fn repost_without_text_maps_to_empty_text() {
        let command = command_from_verdict(&verdict(RepairKind::Repost, json!({})))
            .expect("missing text is resolved from the transcript");
        assert!(
            matches!(&command, RepairCommand::Repost { text, .. } if text.is_empty()),
            "unexpected command: {command:?}"
        );
    }

    #[test]
    fn repost_keeps_an_explicit_text() {
        let command =
            command_from_verdict(&verdict(RepairKind::Repost, json!({"text": "try again"})))
                .expect("explicit text");
        assert!(
            matches!(&command, RepairCommand::Repost { text, .. } if text == "try again"),
            "unexpected command: {command:?}"
        );
    }

    #[test]
    fn a_budget_extension_maps_to_its_own_command_with_the_requested_steps() {
        let command = command_from_verdict(&verdict(
            RepairKind::RequestBudgetExtension,
            json!({"steps": 5}),
        ))
        .expect("budget request");
        assert!(
            matches!(
                &command,
                RepairCommand::RequestBudgetExtension { steps: Some(5), .. }
            ),
            "unexpected command: {command:?}"
        );
    }

    #[test]
    fn ladder_kinds_map_to_runtime_commands() {
        let notify =
            command_from_verdict(&verdict(RepairKind::Notify, json!({"message": "hold on"})))
                .expect("notify command");
        assert!(
            matches!(&notify, RepairCommand::Notify { text, .. } if text == "hold on"),
            "unexpected command: {notify:?}"
        );
        let steer = command_from_verdict(&verdict(
            RepairKind::Steer,
            json!({"text": "try a narrower command"}),
        ))
        .expect("steer command");
        assert!(
            matches!(&steer, RepairCommand::Steer { text, .. } if text == "try a narrower command"),
            "unexpected command: {steer:?}"
        );
        for kind in [RepairKind::Requeue, RepairKind::RetryTool] {
            let command = command_from_verdict(&verdict(kind, json!({"note": "again"})))
                .expect("requeue command");
            assert!(
                matches!(&command, RepairCommand::Requeue { target, note, .. }
                    if target == "ses_target" && note == "again"),
                "unexpected command for {kind:?}: {command:?}"
            );
        }
        let checkpoint = command_from_verdict(&verdict(RepairKind::Checkpoint, json!({})))
            .expect("checkpoint command");
        assert!(
            matches!(&checkpoint, RepairCommand::Checkpoint { session_id, .. }
                if session_id == "ses_target"),
            "unexpected command: {checkpoint:?}"
        );
    }

    #[test]
    fn a_non_positive_step_count_is_left_to_the_policy_default() {
        for args in [json!({}), json!({"steps": 0}), json!({"steps": -3})] {
            let command =
                command_from_verdict(&verdict(RepairKind::RequestBudgetExtension, args.clone()))
                    .expect("budget request");
            assert!(
                matches!(
                    &command,
                    RepairCommand::RequestBudgetExtension { steps: None, .. }
                ),
                "args {args} must defer to step_budget.extension_steps: {command:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_receipt_can_be_taken_exactly_once() {
        let (reply, receipt) = oneshot::channel();
        let mut command = RepairCommand::CancelTool {
            tool_call_id: "call_1".to_owned(),
            reply: None,
        }
        .with_reply(reply);
        let sender = command.take_reply().expect("first take yields the sender");
        assert!(command.take_reply().is_none(), "a receipt answers once");
        sender
            .send(Ok(RepairOutcome {
                applied: true,
                detail: None,
            }))
            .expect("receiver still waiting");
        let outcome = receipt.await.expect("the reply arrives");
        assert_eq!(outcome.map(|outcome| outcome.applied), Ok(true));
    }

    #[test]
    fn switch_model_prefers_the_explicit_model_over_the_fallback() {
        let model = switch_model_target(
            "test/beta".to_owned(),
            Some("test/escalation".to_owned()),
            "ses_target",
        )
        .expect("explicit model wins");
        assert_eq!(model, "test/beta");
    }

    #[test]
    fn empty_switch_model_uses_the_escalation_model() {
        let model = switch_model_target(
            String::new(),
            Some("test/escalation".to_owned()),
            "ses_target",
        )
        .expect("configured escalation model");
        assert_eq!(model, "test/escalation");
    }

    #[test]
    fn empty_switch_model_without_an_escalation_model_is_a_config_error() {
        let error = switch_model_target(String::new(), None, "ses_target")
            .expect_err("no configured escalation model");
        assert!(matches!(error, RuntimeError::Config(_)));
        assert!(error.to_string().contains("observer.escalation_model"));
    }
}
