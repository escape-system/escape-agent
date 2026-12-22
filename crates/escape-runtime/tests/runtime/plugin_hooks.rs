//! Integration tests for `PluginHookSink` (`PreToolUse`, `PostToolUse`, `Stop`
//! cap) and honest `VerifyStatus::Degraded` handling across the runtime.

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use escape_runtime::{
    MAX_STOP_HOOK_BLOCKS, PluginHookSink, StopHookDecision, ToolHookDecision, ToolHookEvent,
    ToolHookOutcome,
};
use escape_types::VerifyStatus;
use futures_util::future::BoxFuture;
use serde_json::json;

use crate::support::*;

#[derive(Default)]
struct RecordingHooks {
    block_tool: Option<String>,
    before: Mutex<Vec<ToolHookEvent>>,
    after: Mutex<Vec<(ToolHookEvent, ToolHookOutcome)>>,
    idle_blocks: AtomicU32,
    idle_calls: Mutex<Vec<(String, String, u32)>>,
    idle_reason: Option<String>,
}

impl PluginHookSink for RecordingHooks {
    fn before_tool_execute(&self, event: ToolHookEvent) -> BoxFuture<'static, ToolHookDecision> {
        let block = self
            .block_tool
            .as_deref()
            .is_some_and(|name| name == event.tool_name);
        self.before.lock().expect("before").push(event);
        Box::pin(async move {
            if block {
                ToolHookDecision::Block {
                    reason: "blocked by policy hook".to_owned(),
                }
            } else {
                ToolHookDecision::Allow
            }
        })
    }

    fn after_tool_execute(
        &self,
        event: ToolHookEvent,
        outcome: ToolHookOutcome,
    ) -> BoxFuture<'static, ()> {
        self.after.lock().expect("after").push((event, outcome));
        Box::pin(async {})
    }

    fn on_idle(
        &self,
        session_id: String,
        working_dir: String,
        stop_hook_blocks: u32,
    ) -> BoxFuture<'static, StopHookDecision> {
        self.idle_calls.lock().expect("idle_calls").push((
            session_id,
            working_dir,
            stop_hook_blocks,
        ));
        if let Some(reason) = self.idle_reason.clone() {
            self.idle_blocks.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move { StopHookDecision::Continue { reason } })
        } else {
            Box::pin(async { StopHookDecision::Allow })
        }
    }
}

#[tokio::test]
async fn before_tool_execute_blocks_tool_without_running_it() {
    let hooks = Arc::new(RecordingHooks {
        block_tool: Some("write".to_owned()),
        ..Default::default()
    });
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_blocked_1",
                json!({
                    "path": "should_not_exist.txt",
                    "content": "nope",
                    "expectation": expectation(),
                }),
            ),
            text_script("tool was blocked"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.runtime.set_plugin_hooks(hooks.clone());

    harness.prompt("try writing").await;

    assert!(
        !harness.work.join("should_not_exist.txt").exists(),
        "blocked tool must not execute"
    );
    assert!(harness.sink.has("session.tool.failed"));
    assert!(!harness.sink.has("session.tool.success"));
    let failed = harness.sink.data("session.tool.failed");
    assert_eq!(failed[0]["error"]["type"], "PluginHookBlockedError");
    assert_eq!(failed[0]["error"]["message"], "blocked by policy hook");

    let before = hooks.before.lock().expect("before");
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].tool_call_id, "call_blocked_1");
    assert_eq!(before[0].tool_name, "write");
    assert_eq!(before[0].working_dir, path(&harness.work));
    assert!(hooks.after.lock().expect("after").is_empty());
}

#[tokio::test]
async fn after_tool_execute_fires_on_both_ok_and_error_with_working_dir() {
    let hooks = Arc::new(RecordingHooks::default());
    let harness = Harness::new(
        vec![
            tool_script(
                "call_ok",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            tool_script(
                "call_err",
                json!({"path": "missing.txt", "expectation": expectation()}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.runtime.set_plugin_hooks(hooks.clone());

    harness.prompt("read both files").await;

    assert!(harness.sink.has("session.execution.succeeded"));
    let after = hooks.after.lock().expect("after");
    assert_eq!(after.len(), 2);

    let (ok_event, ok_outcome) = &after[0];
    assert_eq!(ok_event.tool_call_id, "call_ok");
    assert_eq!(ok_event.tool_name, "read");
    assert_eq!(ok_event.working_dir, path(&harness.work));
    assert!(ok_outcome.ok);
    assert!(
        ok_outcome
            .output
            .as_deref()
            .is_some_and(|out| out.contains("hello world"))
    );
    assert!(ok_outcome.error.is_none());

    let (err_event, err_outcome) = &after[1];
    assert_eq!(err_event.tool_call_id, "call_err");
    assert_eq!(err_event.tool_name, "read");
    assert_eq!(err_event.working_dir, path(&harness.work));
    assert!(!err_outcome.ok);
    assert!(err_outcome.output.is_none());
    assert!(
        err_outcome
            .error
            .as_deref()
            .is_some_and(|msg| !msg.is_empty())
    );
}

#[tokio::test]
async fn on_idle_stop_hook_caps_at_max_stop_hook_blocks() {
    let hooks = Arc::new(RecordingHooks {
        idle_reason: Some("still not done".to_owned()),
        ..Default::default()
    });
    let mut scripts = Vec::new();
    for i in 0..12 {
        scripts.push(text_script(&format!("attempt {i}")));
    }
    let harness = Harness::new(
        scripts,
        Arc::new(AllowAll),
        json!({"agent": {"engineer": {"steps": 20}}}),
        None,
    )
    .await;
    harness.runtime.set_plugin_hooks(hooks.clone());

    harness.prompt("finish task").await;

    assert!(harness.sink.has("session.execution.succeeded"));
    assert_eq!(
        hooks.idle_blocks.load(Ordering::SeqCst),
        MAX_STOP_HOOK_BLOCKS
    );
    let idle_calls = hooks.idle_calls.lock().expect("idle_calls");
    assert_eq!(idle_calls.len(), MAX_STOP_HOOK_BLOCKS as usize);
    for (idx, (sid, wd, blocks)) in idle_calls.iter().enumerate() {
        assert_eq!(sid, &harness.session);
        assert_eq!(wd, &path(&harness.work));
        assert_eq!(*blocks, u32::try_from(idx).expect("idx"));
    }
    assert_eq!(harness.model.calls(), (MAX_STOP_HOOK_BLOCKS + 1) as usize);

    let requests = harness.model.requests();
    assert!(
        requests[1]
            .messages
            .iter()
            .any(|msg| msg.content.iter().any(|part| match part {
                escape_llm::ContentPart::Text { text } => text.contains("still not done"),
                _ => false,
            })),
        "continuation prompt must inject stop-hook reason"
    );
}

#[tokio::test]
async fn on_idle_stop_hook_respects_step_cap() {
    let hooks = Arc::new(RecordingHooks {
        idle_reason: Some("keep going".to_owned()),
        ..Default::default()
    });
    let scripts = (0..10).map(|i| text_script(&format!("try {i}"))).collect();
    let harness = Harness::new(
        scripts,
        Arc::new(AllowAll),
        json!({"agent": {"engineer": {"steps": 3}}}),
        None,
    )
    .await;
    harness.runtime.set_plugin_hooks(hooks.clone());

    harness.prompt("small cap").await;

    assert!(harness.sink.has("session.execution.succeeded"));
    // With steps=3, steps 0, 1, 2 can run: only 2 continuations fit before hitting cap=3.
    assert_eq!(harness.model.calls(), 3);
}

#[tokio::test]
async fn degraded_verification_stays_unverified_and_distinct_from_failed() {
    let harness = Harness::new_with_setup(vec![], Arc::new(AllowAll), json!({}), None, |work| {
        std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"deg\"\n").expect("toml");
        std::fs::create_dir_all(work.join("src")).expect("src");
        std::fs::write(work.join("src/lib.rs"), "pub fn f() {}\n").expect("lib.rs");
    })
    .await;

    harness
        .runtime
        .record_tree_mutation(&harness.session, &["src/lib.rs".to_owned()]);
    harness.runtime.record_tree_verification_status(
        &harness.session,
        "cargo check",
        VerifyStatus::Degraded,
        Some(0),
    );

    let (_, unverified) = harness
        .runtime
        .collect_tree_goal_linkage(&harness.session)
        .await;
    assert!(
        unverified.iter().any(|entry| entry == "src/lib.rs"),
        "degraded verification must not clear unverified files: {unverified:?}"
    );
    assert!(
        unverified
            .iter()
            .any(|entry| entry.starts_with("degraded verification")),
        "expected distinct degraded entry: {unverified:?}"
    );
    assert!(
        !unverified
            .iter()
            .any(|entry| entry.starts_with("failed verification")),
        "degraded verification must not masquerade as hard failure: {unverified:?}"
    );

    // Durable ledger check: emit a mutation + degraded verification record.
    let repo_root = path(&harness.work);
    let snap = harness
        .runtime
        .verification_snapshot_hash(&harness.work)
        .await;
    let mutation = escape_types::payload::MutationRecorded {
        session_id: harness.session.clone(),
        actor_session_id: None,
        tool_call_id: Some("call_mut".to_owned()),
        tool: "write".to_owned(),
        action: "fs.write".to_owned(),
        repo_root: repo_root.clone(),
        snapshot_hash: snap.clone(),
        files: vec!["src/lib.rs".to_owned()],
        mission_id: None,
    };
    let degraded = escape_types::payload::VerificationRecorded {
        session_id: harness.session.clone(),
        id: escape_types::VerificationId::new(),
        repo_root: repo_root.clone(),
        snapshot_hash: snap.clone(),
        scope: escape_types::VerifyScope::Root,
        paths: None,
        command: "cargo check".to_owned(),
        recipe_id: None,
        job_id: None,
        tool_call_id: None,
        source: "shell".to_owned(),
        status: VerifyStatus::Degraded,
        exit_code: Some(0),
        duration_ms: Some(12),
        failure_signature: Some("degraded:exit=0:cmd=cargo check".to_owned()),
    };
    let now = escape_types::now_millis();
    harness
        .store
        .append_event(escape_store::NewEvent {
            id: escape_types::EventId::new().as_str().to_owned(),
            aggregate_id: harness.session.clone(),
            kind: <escape_types::payload::MutationRecorded as escape_types::EventPayload>::TYPE
                .to_owned(),
            data: serde_json::to_value(&mutation).expect("mutation json"),
            durable: true,
            version:
                <escape_types::payload::MutationRecorded as escape_types::EventPayload>::VERSION,
            created: now,
        })
        .await
        .expect("append mutation");
    harness
        .store
        .append_event(escape_store::NewEvent {
            id: escape_types::EventId::new().as_str().to_owned(),
            aggregate_id: harness.session.clone(),
            kind:
                <escape_types::payload::VerificationRecorded as escape_types::EventPayload>::TYPE
                    .to_owned(),
            data: serde_json::to_value(&degraded).expect("degraded json"),
            durable: true,
            version:
                <escape_types::payload::VerificationRecorded as escape_types::EventPayload>::VERSION,
            created: now + 1,
        })
        .await
        .expect("append degraded verification");

    let repo_states = harness
        .runtime
        .mission_unverified_states(&harness.session)
        .await;
    assert_eq!(repo_states.len(), 1);
    assert!(
        repo_states[0]
            .unverified_files
            .iter()
            .any(|file| file == "src/lib.rs")
    );
    assert!(
        repo_states[0].failed_verifications.is_empty(),
        "degraded ledger row must stay distinct from hard failures: {:?}",
        repo_states[0]
    );

    harness.runtime.record_tree_verification_status(
        &harness.session,
        "cargo check",
        VerifyStatus::Passed,
        Some(0),
    );
    let (_, after_pass) = harness
        .runtime
        .collect_tree_goal_linkage(&harness.session)
        .await;
    assert!(
        after_pass.is_empty(),
        "passed run clears degraded state: {after_pass:?}"
    );
}
