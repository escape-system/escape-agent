//! Loop guards: output-limit continuation, repetition suppression, and stall
//! warnings.

use std::sync::Arc;

use escape_llm::{LlmEvent, Role};
use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn length_finish_reason_triggers_output_limit_continuation() {
    let harness = Harness::new(
        vec![
            Script::Events(vec![
                LlmEvent::StepStart,
                LlmEvent::TextStart,
                LlmEvent::TextDelta {
                    delta: "part 1 ".to_owned(),
                },
                LlmEvent::TextEnd {
                    text: "part 1 ".to_owned(),
                },
                LlmEvent::Finish {
                    reason: "length".to_owned(),
                    usage: usage(),
                },
            ]),
            text_script("part 2 complete"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("write a long file").await;

    assert_eq!(
        harness.model.calls(),
        2,
        "truncated length step automatically continues"
    );
    let requests = harness.model.requests();
    assert!(
        request_contains(
            &requests[1],
            "cut off because it hit the output token limit"
        ),
        "continuation prompt is injected"
    );
    assert_eq!(
        requests[0].options.cache_key.as_deref(),
        Some(harness.session.as_str())
    );
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
}

#[tokio::test]
async fn stall_guard_nudges_on_identical_consecutive_calls() {
    let harness = Harness::new(
        vec![
            // Step 1: LLM reads hello.txt
            tool_script(
                "call_1",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            // Step 2: LLM reads hello.txt again (identical call 2)
            tool_script(
                "call_2",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            // Step 3: LLM reads hello.txt again (identical call 3 -> StallGuard triggers warning)
            tool_script(
                "call_3",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            // Step 4: Next request receives Stall Guard Warning, agent answers with text
            text_script("I will break the loop and proceed with a different plan."),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness.prompt("investigate hello.txt").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 4);

    let requests = harness.model.requests();
    let fourth_req = &requests[3];
    let warning_msg = fourth_req.messages.iter().find(|m| {
        m.role == Role::User
            && m.content.iter().any(|c| match c {
                escape_llm::ContentPart::Text { text } => text.contains("Stall Guard Warning"),
                _ => false,
            })
    });
    assert!(
        warning_msg.is_some(),
        "fourth request must contain stall guard warning notice"
    );
}

#[tokio::test]
async fn stall_guard_records_remaining_calls_after_warning_in_same_batch() {
    let multi_read = |calls: &[(&str, u64)]| {
        let mut events = vec![
            LlmEvent::StepStart,
            LlmEvent::TextStart,
            LlmEvent::TextDelta {
                delta: "checking".to_owned(),
            },
            LlmEvent::TextEnd {
                text: "checking".to_owned(),
            },
        ];
        for (call_id, offset) in calls {
            let input =
                json!({"path": "hello.txt", "offset": offset, "expectation": expectation()});
            let text = input.to_string();
            events.push(LlmEvent::ToolInputStart {
                id: (*call_id).to_owned(),
                name: "read".to_owned(),
            });
            events.push(LlmEvent::ToolInputDelta {
                id: (*call_id).to_owned(),
                delta: text.clone(),
            });
            events.push(LlmEvent::ToolInputEnd {
                id: (*call_id).to_owned(),
                text,
            });
            events.push(LlmEvent::ToolCall {
                id: (*call_id).to_owned(),
                name: "read".to_owned(),
                input,
            });
        }
        events.push(LlmEvent::Finish {
            reason: "tool-calls".to_owned(),
            usage: usage(),
        });
        Script::Events(events)
    };

    let harness = Harness::new(
        vec![
            // Step 1: 3x identical offset=1 triggers warning AND trailing offset=2 must still be recorded (count=1)
            multi_read(&[("c1", 1), ("c2", 1), ("c3", 1), ("c4", 2)]),
            // Step 2: 2x offset=2 reaches count=3 only if c4 from Step 1 was recorded
            multi_read(&[("c5", 2), ("c6", 2)]),
            // Step 3: Settle
            text_script("Proceeding with a different approach."),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness.prompt("investigate hello.txt").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 3);

    let requests = harness.model.requests();
    for step_idx in [1usize, 2usize] {
        let has_warning = requests[step_idx].messages.iter().any(|m| {
            m.role == Role::User
                && m.content.iter().any(|c| match c {
                    escape_llm::ContentPart::Text { text } => text.contains("Stall Guard Warning"),
                    _ => false,
                })
        });
        assert!(
            has_warning,
            "request {} must contain stall guard warning notice",
            step_idx + 1
        );
    }
}

#[tokio::test]
async fn stall_guard_flags_non_consecutive_unmodified_full_reads() {
    let harness = Harness::new(
        vec![
            tool_script(
                "r1",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            named_tool_script(
                "grep",
                "g1",
                json!({"pattern": "hello", "expectation": expectation()}),
            ),
            tool_script(
                "r2",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            named_tool_script(
                "glob",
                "gl1",
                json!({"pattern": "*.txt", "expectation": expectation()}),
            ),
            tool_script(
                "r3",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            named_tool_script(
                "grep",
                "g2",
                json!({"pattern": "world", "expectation": expectation()}),
            ),
            tool_script(
                "r4",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness.prompt("check files").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 8);
    let requests = harness.model.requests();
    let final_req_has_warning = requests[7].messages.iter().any(|m| {
        m.role == Role::User
            && m.content.iter().any(|c| match c {
                escape_llm::ContentPart::Text { text } => text.contains("without being modified"),
                _ => false,
            })
    });
    assert!(
        final_req_has_warning,
        "fourth unmodified full read across other tools must trigger stall warning"
    );
}

#[tokio::test]
async fn repetition_guard_suppresses_length_continuation_on_loop() {
    let bad_text = "echo 'repetitive content inside the stream';\n".repeat(25);
    let harness = Harness::new(
        vec![
            // Step 1: Degenerate stream finishes with length reason
            Script::Events(vec![
                LlmEvent::StepStart,
                LlmEvent::TextStart,
                LlmEvent::TextDelta {
                    delta: bad_text.clone(),
                },
                LlmEvent::TextEnd { text: bad_text },
                LlmEvent::Finish {
                    reason: "length".to_owned(),
                    usage: usage(),
                },
            ]),
            // If continuation was NOT suppressed, step 2 would run.
            text_script("should not be reached"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness.prompt("generate repetition").await;

    // Must settle in 1 step because repetition guard suppressed continuation!
    assert_eq!(
        harness.model.calls(),
        1,
        "repetition guard must suppress length continuation on degenerate loop"
    );
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
}

fn thinking_only_stop_script(thought: &str) -> Script {
    Script::Events(vec![
        LlmEvent::StepStart,
        LlmEvent::ReasoningDelta {
            delta: thought.to_owned(),
        },
        LlmEvent::Finish {
            reason: "stop".to_owned(),
            usage: usage(),
        },
    ])
}

#[tokio::test]
async fn thinking_only_stop_retries_with_hidden_nudge_then_succeeds() {
    let harness = Harness::new(
        vec![
            thinking_only_stop_script("hmm let me think quietly"),
            text_script("final visible answer"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness.prompt("explain the design").await;

    assert_eq!(
        harness.model.calls(),
        2,
        "thinking-only Stop should trigger one bounded continuation nudge"
    );
    let requests = harness.model.requests();
    assert!(
        request_contains(
            &requests[1],
            "ended without any visible answer or tool call"
        ),
        "second request should carry hidden empty-response continuation nudge"
    );
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "events={:?}",
        harness.sink.kinds()
    );
}

#[tokio::test]
async fn three_consecutive_thinking_only_stops_terminate_boundedly() {
    let harness = Harness::new(
        vec![
            thinking_only_stop_script("thought 1"),
            thinking_only_stop_script("thought 2"),
            thinking_only_stop_script("thought 3"),
            text_script("must never be reached"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness.prompt("loop forever?").await;

    assert_eq!(
        harness.model.calls(),
        3,
        "initial attempt + max 2 hidden continuation retries = 3 calls"
    );
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "events={:?}",
        harness.sink.kinds()
    );
}

#[tokio::test]
async fn empty_stop_after_successful_tool_call_does_not_retry() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_ok",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            Script::Events(vec![
                LlmEvent::StepStart,
                LlmEvent::Finish {
                    reason: "stop".to_owned(),
                    usage: usage(),
                },
            ]),
            text_script("must never be reached"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness.prompt("read hello.txt and stop").await;

    assert_eq!(
        harness.model.calls(),
        2,
        "empty Stop immediately after a successful tool call must not retry"
    );
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "events={:?}",
        harness.sink.kinds()
    );
}
