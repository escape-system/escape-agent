//! Tool providers, goals, talk events and snapshot-triggering writes.

use std::sync::Arc;

use oc_runtime::{GoalTools, ObserverBinding, RepairChannel, SubagentTools, ToolProvider};
use oc_store::NewGoal;
use oc_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::support::*;

struct ProbeTool;

#[async_trait::async_trait]
impl Tool for ProbeTool {
    fn name(&self) -> &'static str {
        "provider_probe"
    }

    fn description(&self) -> &'static str {
        "probe tool supplied by a host ToolProvider"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn execute(&self, _ctx: &ToolContext, _input: Value) -> Result<ToolResult, ToolError> {
        Ok(ToolResult::text("probe ok"))
    }
}

struct ProbeProvider;

impl ToolProvider for ProbeProvider {
    fn tools(&self, _session: &oc_types::SessionInfo, _agent: &str) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(ProbeTool)]
    }
}

#[tokio::test]
async fn tool_provider_tools_merge_into_the_registry() {
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.runtime.add_tool_provider(Arc::new(ProbeProvider));
    harness.prompt("hi").await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 1);
    let probe = requests[0]
        .tools
        .iter()
        .find(|tool| tool.name == "provider_probe")
        .expect("provider tool reaches the model request");
    let required = probe.input_schema["required"].as_array().expect("schema");
    assert!(required.iter().any(|value| value == "expectation"));
    assert!(
        requests[0].tools.iter().any(|tool| tool.name == "read"),
        "static tools survive the provider merge"
    );
}

#[tokio::test]
async fn goal_check_without_a_goal_still_calls_the_observer() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let notifier = Arc::new(RecordingNotifier::default());
    let (executor, repairs) = RepairChannel::new();
    let model = FixedObserverModel::text(&json!({"action": "none"}));
    let engine = observer_engine(Arc::clone(&model), notifier, executor);
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine,
        goals: goals(&harness),
        repairs,
    });
    runtime.start().await.expect("start");
    assert!(
        harness
            .store
            .get_goal(&harness.session)
            .await
            .expect("goal lookup")
            .is_none(),
        "the root has no goal"
    );

    runtime
        .request_goal_check(&harness.session)
        .await
        .expect("check runs without a goal");
    assert_eq!(
        model.calls(),
        1,
        "check_now is invoked even when the root has no goal"
    );
}

#[tokio::test]
async fn goal_check_without_an_observer_is_a_config_error() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    assert!(harness.runtime.observer().is_none());
    assert!(harness.runtime.lanes().is_none());
    let error = harness
        .runtime
        .request_goal_check(&harness.session)
        .await
        .expect_err("no observer is configured");
    assert!(matches!(error, oc_runtime::RuntimeError::Config(_)));
}

#[tokio::test]
async fn goal_block_is_injected_into_the_instruction_prefix() {
    let harness = Harness::new(vec![text_script("ok")], Arc::new(AllowAll), json!({}), None).await;
    harness
        .store
        .set_goal(NewGoal {
            id: "gol_prompt".to_owned(),
            root_id: harness.session.clone(),
            objective: "ship the goal prompt".to_owned(),
            criteria: vec!["render the block".to_owned()],
            model: None,
            time_created: oc_types::now_millis(),
        })
        .await
        .expect("goal row");
    harness.prompt("hi").await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 1);
    let instructions = requests[0].system.last().expect("instruction part");
    assert!(instructions.contains("<goal id=\"gol_prompt\""));
    assert!(instructions.contains("ship the goal prompt"));
    assert!(instructions.contains("render the block"));

    // Once a goal is marked done, redundant goal_complete / progress goal_update
    // calls from children succeed idempotently instead of failing the turn step.
    harness
        .store
        .update_goal(
            "gol_prompt",
            oc_store::GoalPatch {
                status: Some("done".to_owned()),
                ..oc_store::GoalPatch::default()
            },
        )
        .await
        .expect("mark goal done");
    let goal_registry = oc_runtime::GoalTools::new(harness.runtime.clone()).registry();
    let complete_res = goal_registry
        .get("goal_complete")
        .expect("goal_complete")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"evidence": ["msg_1"]}),
        )
        .await
        .expect("idempotent goal_complete on done goal");
    assert!(
        complete_res
            .output
            .unwrap_or_default()
            .contains("Goal is already done")
    );
    let update_res = goal_registry
        .get("goal_update")
        .expect("goal_update")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"progress": "final check complete"}),
        )
        .await
        .expect("idempotent goal_update progress on done goal");
    assert!(
        update_res
            .output
            .unwrap_or_default()
            .contains("Goal is already done")
    );
}

#[tokio::test]
async fn talk_publishes_the_peer_message_event_after_the_inbox_row() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {"siblings": {"enabled": true}}}),
        None,
    )
    .await;
    let a = create_child(&harness, &harness.session, "ses_peer_a", "general").await;
    let b = create_child(&harness, &harness.session, "ses_peer_b", "general").await;
    let tool = subagent_tool(&harness, "talk");
    tool.execute(
        &tool_context(&harness, &a),
        json!({
            "to": b,
            "kind": "question",
            "text": "status?",
            "request_reply": true,
        }),
    )
    .await
    .expect("siblings may talk");

    let events = harness.sink.data("subagent.peer.message");
    assert_eq!(events.len(), 1, "talk publishes exactly one event");
    let data = &events[0];
    assert_eq!(data["sessionID"], b.as_str());
    assert_eq!(data["from"], a.as_str());
    assert_eq!(data["agent"], "general");
    assert_eq!(data["kind"], "question");
    assert_eq!(data["text"], "status?");
    assert_eq!(data["requestReply"], true);

    let inbox = harness.store.list_inbox(&b).await.expect("inbox");
    assert_eq!(inbox.len(), 1);
    assert_eq!(data["messageID"], inbox[0]["id"]);

    let envelope = harness
        .sink
        .events
        .lock()
        .expect("events")
        .iter()
        .find(|event| event.kind == "subagent.peer.message")
        .cloned()
        .expect("peer message envelope");
    assert!(envelope.durable.is_none(), "peer messages are ephemeral");
    let directory = path(&harness.work);
    assert_eq!(
        envelope
            .location
            .as_ref()
            .map(|location| location.directory.as_str()),
        Some(directory.as_str()),
        "location is the target session directory"
    );
}

#[tokio::test]
async fn peer_reply_to_round_trips_and_is_omitted_when_absent() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {"siblings": {"enabled": true}}}),
        None,
    )
    .await;
    let a = create_child(&harness, &harness.session, "ses_reply_a", "general").await;
    let b = create_child(&harness, &harness.session, "ses_reply_b", "general").await;

    subagent_tool(&harness, "talk")
        .execute(
            &tool_context(&harness, &a),
            json!({
                "to": b,
                "kind": "question",
                "text": "status?",
                "reply_to": "msg_question_1",
            }),
        )
        .await
        .expect("question with a reply target");

    let inbox = harness.store.list_inbox(&b).await.expect("inbox");
    let asked = inbox[0]["id"].as_str().expect("inbox id").to_owned();
    let materialized = harness
        .store
        .get_message(&b, &asked)
        .await
        .expect("read materialized")
        .expect("materialized row");
    // Caller-supplied correlation, echoed into the transcript row the timeline
    // reads; never invented server-side.
    assert_eq!(materialized["metadata"]["replyTo"], "msg_question_1");
    assert!(
        !serde_json::to_string(&materialized)
            .expect("json")
            .contains("\"replyTo\":null"),
        "optional fields are omitted, never null"
    );

    // `session_write` has the same parity, and omits the key when no target is
    // named.
    subagent_tool(&harness, "session_write")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"session_id": b, "text": "keep going", "delivery": "queue"}),
        )
        .await
        .expect("write without a reply target");
    let inbox = harness.store.list_inbox(&b).await.expect("inbox");
    let wrote = inbox
        .iter()
        .find(|item| item["payload"]["text"] == "keep going")
        .expect("write row")
        .clone();
    assert_eq!(wrote["payload"]["metadata"]["kind"], "note");
    assert!(
        wrote["payload"]["metadata"].get("replyTo").is_none(),
        "absent reply target omits the key: {wrote:?}"
    );
    let wrote_id = wrote["id"].as_str().expect("write id").to_owned();
    let wrote_row = harness
        .store
        .get_message(&b, &wrote_id)
        .await
        .expect("read write")
        .expect("materialized write");
    assert!(wrote_row["metadata"].get("replyTo").is_none());

    // A non-default `kind` and a reply target round-trip through
    // `session_write` exactly as they do through `talk`.
    subagent_tool(&harness, "session_write")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "session_id": b,
                "text": "done",
                "kind": "answer",
                "reply_to": asked,
            }),
        )
        .await
        .expect("answer with a reply target");
    let inbox = harness.store.list_inbox(&b).await.expect("inbox");
    let answer = inbox
        .iter()
        .find(|item| item["payload"]["text"] == "done")
        .expect("answer row")
        .clone();
    assert_eq!(answer["payload"]["metadata"]["kind"], "answer");
    assert_eq!(answer["payload"]["metadata"]["replyTo"], asked.as_str());
    assert_eq!(answer["payload"]["kind"], "answer");

    // An unknown kind is rejected before anything is written.
    let error = subagent_tool(&harness, "session_write")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({"session_id": b, "text": "nope", "kind": "broadcast"}),
        )
        .await
        .expect_err("unknown kinds are rejected");
    assert!(error.message.contains("kind must be"), "{}", error.message);
    assert_eq!(
        harness.store.list_inbox(&b).await.expect("inbox").len(),
        2,
        "the rejected write created no row"
    );
}

#[tokio::test]
async fn patch_authorizes_every_target_and_a_denied_one_fails_the_call() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "patch",
                "call_patch",
                json!({
                    "patchText": "*** Begin Patch\n*** Add File: allowed.txt\n+allowed\n*** Add File: blocked.txt\n+blocked\n*** End Patch",
                    "expectation": expectation(),
                }),
            ),
            text_script("patch was denied"),
        ],
        Arc::new(AllowAll),
        json!({"permission": {"edit": {"*blocked.txt": "deny"}}}),
        None,
    )
    .await;
    harness.prompt("apply the patch").await;

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["error"]["type"], "PermissionDeniedError");
    assert_eq!(failures[0]["executed"], false);
    assert!(
        failures[0]["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .contains("blocked.txt")
    );
    assert!(
        !harness.work.join("allowed.txt").exists(),
        "authorization runs before any hunk is applied"
    );
    assert!(!harness.work.join("blocked.txt").exists());
}

#[tokio::test]
async fn write_snapshots_the_existing_file_before_overwriting_it() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_snap_write",
                json!({
                    "path": "hello.txt",
                    "content": "replaced\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("wrote it"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("replace the greeting").await;

    assert_eq!(
        std::fs::read_to_string(harness.work.join("hello.txt")).expect("written"),
        "replaced\n"
    );
    let rows = harness
        .store
        .snapshots_after(&harness.session, -1)
        .await
        .expect("snapshots");
    assert_eq!(rows.len(), 1, "{rows:?}");
    let row = &rows[0];
    assert_eq!(row.path, path(&harness.work.join("hello.txt")));
    assert!(row.existed);
    assert!(!row.skipped);
    assert_eq!(row.content.as_deref(), Some(b"hello world\n".as_slice()));
    assert_eq!(row.tool_call_id, "call_snap_write");

    let messages = harness.messages().await;
    let assistant = assistants(&messages)[0];
    let id = assistant["id"].as_str().expect("assistant id");
    assert_eq!(row.message_id, id);
    let seq = harness
        .store
        .message_seq(&harness.session, id)
        .await
        .expect("seq")
        .expect("message exists");
    assert_eq!(row.seq, i64::try_from(seq).expect("fits"));
}

#[tokio::test]
async fn write_snapshots_a_missing_file_without_content() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_snap_new",
                json!({
                    "path": "fresh.txt",
                    "content": "brand new\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("created it"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("create a file").await;

    assert!(harness.work.join("fresh.txt").exists());
    let rows = harness
        .store
        .snapshots_after(&harness.session, -1)
        .await
        .expect("snapshots");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].path, path(&harness.work.join("fresh.txt")));
    assert!(!rows[0].existed);
    assert!(!rows[0].skipped);
    assert!(rows[0].content.is_none());
}

#[tokio::test]
async fn patch_snapshots_every_target_before_applying() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "patch",
                "call_snap_patch",
                json!({
                    "patchText": "*** Begin Patch\n*** Add File: added.txt\n+new\n*** Update File: hello.txt\n@@\n-hello world\n+goodbye world\n*** End Patch",
                    "expectation": expectation(),
                }),
            ),
            text_script("patched"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("apply the patch").await;

    assert!(
        !harness.sink.has("session.tool.failed"),
        "{:?}",
        harness.sink.data("session.tool.failed")
    );
    let rows = harness
        .store
        .snapshots_after(&harness.session, -1)
        .await
        .expect("snapshots");
    assert_eq!(rows.len(), 2, "{rows:?}");
    let added = rows
        .iter()
        .find(|row| row.path == path(&harness.work.join("added.txt")))
        .expect("added row");
    let updated = rows
        .iter()
        .find(|row| row.path == path(&harness.work.join("hello.txt")))
        .expect("updated row");
    assert!(!added.existed);
    assert!(added.content.is_none());
    assert!(updated.existed);
    assert_eq!(
        updated.content.as_deref(),
        Some(b"hello world\n".as_slice())
    );
    assert!(rows.iter().all(|row| row.tool_call_id == "call_snap_patch"));
}

#[tokio::test]
async fn writes_outside_the_session_directory_are_not_snapshotted() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_snap_outside",
                json!({
                    "path": "../outside.txt",
                    "content": "external\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("wrote outside"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("write outside").await;

    let root = harness.work.parent().expect("temp root");
    assert!(root.join("outside.txt").exists());
    let rows = harness
        .store
        .snapshots_after(&harness.session, -1)
        .await
        .expect("snapshots");
    assert!(rows.is_empty(), "{rows:?}");
}

struct MockEditDiagnosticsHook;

#[async_trait::async_trait]
impl oc_runtime::EditDiagnosticsHook for MockEditDiagnosticsHook {
    async fn after_edit(
        &self,
        _root: &std::path::Path,
        files: &[String],
    ) -> oc_runtime::PostEditDiagnostics {
        oc_runtime::PostEditDiagnostics {
            formatted: Some(format!(
                "<lsp_diagnostics>\nLSP errors detected in {}:\nERROR [2:1] expected `;`\n</lsp_diagnostics>",
                files.join(", ")
            )),
            error_count: 1,
            metadata: Some(json!({ "errors": 1, "files": files })),
        }
    }
}

struct MockRuntimeOracle;

#[async_trait::async_trait]
impl oc_tools::code_map::SemanticPrecisionOracle for MockRuntimeOracle {
    async fn query(&self, req: oc_tools::code_map::SemanticRequest) -> Result<Value, String> {
        match req {
            oc_tools::code_map::SemanticRequest::IncomingCalls { .. } => Ok(json!([
                {
                    "from": {
                        "name": "lsp_target",
                        "uri": "file:///src/lib.rs",
                        "range": { "start": { "line": 3, "character": 0 } }
                    }
                }
            ])),
            _ => Ok(json!([])),
        }
    }
}

#[tokio::test]
async fn symbol_edit_snapshots_attaches_diagnostics_radar_and_triggers_verify_nudge() {
    let harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "symbol_edit",
                "call_sym_edit",
                json!({
                    "operation": "replace",
                    "path": "src/auth.rs",
                    "symbol": "validate_token",
                    "content": "pub fn validate_token(tok: &str) -> bool {\n    !tok.is_empty()\n}",
                    "expectation": expectation(),
                }),
            ),
            text_script("I updated validate_token."),
            text_script("Cannot run tests in offline harness."),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
        |work| {
            std::fs::create_dir_all(work.join("src")).unwrap();
            std::fs::create_dir_all(work.join("tests")).unwrap();
            std::fs::write(
                work.join("src/auth.rs"),
                "pub fn validate_token(tok: &str) -> bool {\n    tok.len() > 2\n}\n",
            )
            .unwrap();
            std::fs::write(
                work.join("tests/auth_test.rs"),
                "use crate::auth::validate_token;\nfn test_auth() { assert!(validate_token(\"abc\")); }\n",
            )
            .unwrap();
        },
    )
    .await;
    harness
        .runtime
        .set_edit_diagnostics_hook(Arc::new(MockEditDiagnosticsHook));

    harness.prompt("fix validate_token").await;

    assert!(!harness.sink.has("session.tool.failed"));
    let updated = std::fs::read_to_string(harness.work.join("src/auth.rs")).unwrap();
    assert!(updated.contains("!tok.is_empty()"));

    let snapshots = harness
        .store
        .snapshots_after(&harness.session, -1)
        .await
        .expect("snapshots");
    assert_eq!(snapshots.len(), 1);
    assert!(snapshots[0].existed);

    let requests = harness.model.requests();
    assert!(
        requests.len() >= 3,
        "verify-on-stop must fire after symbol_edit: {}",
        requests.len()
    );
    let tool_res = request_tool_result(&requests[1], 0);
    assert!(
        tool_res.contains("<lsp_diagnostics>") && tool_res.contains("expected `;`"),
        "post-edit LSP diagnostics missing from tool result: {tool_res}"
    );
    assert!(
        tool_res.contains("<post_edit_radar>") && tool_res.contains("tests/auth_test.rs"),
        "post-edit radar missing suggested test: {tool_res}"
    );
}

#[tokio::test]
async fn runtime_forwards_semantic_oracle_to_code_map() {
    let harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "code_intel",
                "call_cm_lsp",
                json!({
                    "operation": "impact",
                    "query": "helper_fn",
                    "precision": "lsp",
                    "expectation": expectation(),
                }),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
        |work| {
            std::fs::create_dir_all(work.join("src")).unwrap();
            std::fs::write(work.join("src/lib.rs"), "pub fn helper_fn() {}\n").unwrap();
        },
    )
    .await;
    harness
        .runtime
        .set_semantic_oracle(Arc::new(MockRuntimeOracle));

    harness.prompt("analyze impact").await;

    let requests = harness.model.requests();
    assert!(
        requests.len() >= 2,
        "expected >=2 requests, got {} (events={:?})",
        requests.len(),
        harness.sink.kinds()
    );
    let tool_res = request_tool_result(&requests[1], 0);
    assert!(
        tool_res.contains("<lsp_precision") && tool_res.contains("lsp_target"),
        "expected forwarded semantic oracle in code_intel result: {tool_res}"
    );
}

struct GoalThenCheckObserver {
    prompts: std::sync::Mutex<Vec<String>>,
    root_id: String,
}

impl oc_observer::ObserverModel for GoalThenCheckObserver {
    fn judge<'a>(
        &'a self,
        input: &'a str,
        _cfg: &'a oc_observer::ObserverConfig,
    ) -> oc_observer::BoxFuture<'a, Result<String, oc_observer::ObserverError>> {
        self.prompts.lock().expect("prompts").push(input.to_owned());
        let reply = if input.contains("\"verdict\"") {
            json!({
                "verdict": "done",
                "reason": "verified done",
                "evidence": [self.root_id],
            })
            .to_string()
        } else {
            json!({"action": "none", "reason": "settled"}).to_string()
        };
        Box::pin(async move { Ok(reply) })
    }
}

#[tokio::test]
async fn request_goal_check_passes_transitioned_done_goal_to_check_now() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    harness
        .store
        .set_goal(NewGoal {
            id: "gol_sync_check".to_owned(),
            root_id: harness.session.clone(),
            objective: "finish cleanly".to_owned(),
            criteria: vec!["criterion one".to_owned()],
            model: None,
            time_created: oc_types::now_millis(),
        })
        .await
        .expect("goal row");

    let model = Arc::new(GoalThenCheckObserver {
        prompts: std::sync::Mutex::new(Vec::new()),
        root_id: harness.session.clone(),
    });
    let notifier = Arc::new(RecordingNotifier::default());
    let (executor, repairs) = RepairChannel::new();
    let engine = Arc::new(oc_observer::ObserverEngine::new(
        observer_config(),
        Arc::new(oc_observer::SystemClock),
        model.clone(),
        executor,
        notifier,
    ));
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine,
        goals: goals(&harness),
        repairs,
    });
    runtime.start().await.expect("start");

    runtime
        .request_goal_check(&harness.session)
        .await
        .expect("request_goal_check succeeds");

    let prompts = model.prompts.lock().expect("prompts");
    assert_eq!(prompts.len(), 2, "check_goal + check_now both ran");
    assert!(
        prompts[1].contains("\"status\":\"done\"") && prompts[1].contains("\"done\":1"),
        "check_now must see transitioned done goal rather than stale 0/1 active snapshot: {}",
        prompts[1]
    );
}

#[tokio::test]
async fn fresh_turn_omits_already_terminal_goal_from_prompt() {
    let harness = Harness::new(
        vec![text_script("fresh prompt ok")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness
        .store
        .set_goal(NewGoal {
            id: "gol_old_done".to_owned(),
            root_id: harness.session.clone(),
            objective: "old completed campaign".to_owned(),
            criteria: vec!["old item".to_owned()],
            model: None,
            time_created: oc_types::now_millis(),
        })
        .await
        .expect("goal row");
    harness
        .store
        .update_goal(
            "gol_old_done",
            oc_store::GoalPatch {
                status: Some("done".to_owned()),
                ..oc_store::GoalPatch::default()
            },
        )
        .await
        .expect("mark done");

    harness.prompt("git push now").await;

    let reqs = harness.model.requests();
    assert_eq!(reqs.len(), 1);
    let sys = reqs[0].system.join("\n");
    assert!(
        !sys.contains("gol_old_done"),
        "already-terminal goals must not pollute fresh unrelated turns: {sys}"
    );
}

struct QueuedGoalObserver {
    prompts: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    verdicts: std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<Value>>>,
}

impl oc_observer::ObserverModel for QueuedGoalObserver {
    fn judge<'a>(
        &'a self,
        input: &'a str,
        _cfg: &'a oc_observer::ObserverConfig,
    ) -> oc_observer::BoxFuture<'a, Result<String, oc_observer::ObserverError>> {
        self.prompts.lock().expect("prompts").push(input.to_owned());
        let reply = if input.contains("\"verdict\"") {
            self.verdicts
                .lock()
                .expect("verdicts")
                .pop_front()
                .unwrap_or_else(|| json!({"verdict": "continue", "reason": "none", "evidence": []}))
                .to_string()
        } else {
            json!({"action": "none", "reason": "settled"}).to_string()
        };
        Box::pin(async move { Ok(reply) })
    }
}

async fn spawn_organizer_and_get_assistant_msg(
    harness: &Harness,
    runtime: &oc_runtime::Runtime,
) -> (String, String) {
    let spawn = SubagentTools::new(runtime.clone())
        .registry()
        .get("subagent")
        .expect("subagent")
        .clone();
    let org_out = spawn
        .execute(
            &tool_context(harness, &harness.session),
            json!({
                "agent": "organizer",
                "description": "verify file",
                "prompt": "read hello.txt and report",
                "background": true,
            }),
        )
        .await
        .expect("spawn organizer");
    let org_id = org_out.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();
    runtime
        .wait_idle(&org_id, IDLE_WAIT)
        .await
        .expect("org idle");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("root idle");

    let org_msgs = harness
        .store
        .list_messages(oc_store::MessageQuery {
            session_id: org_id.clone(),
            limit: 50,
            order: oc_store::Order::Asc,
            cursor: None,
            kind: None,
        })
        .await
        .expect("org messages")
        .items;
    let org_assistant_msg_id = org_msgs
        .iter()
        .find(|m| m["type"] == "assistant")
        .and_then(|m| m["id"].as_str())
        .expect("organizer assistant message")
        .to_owned();
    (org_id, org_assistant_msg_id)
}

#[tokio::test]
async fn goal_complete_by_organizer_collects_tree_ids_and_reports_observer_outcome() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "read",
                "call_org_verify",
                json!({
                    "path": "hello.txt",
                    "expectation": expectation()
                }),
            ),
            text_script("organizer checked file"),
            text_script("root acknowledged"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    let prompts = Arc::new(std::sync::Mutex::new(Vec::new()));
    let verdicts = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::new()));
    let model = Arc::new(QueuedGoalObserver {
        prompts: Arc::clone(&prompts),
        verdicts: Arc::clone(&verdicts),
    });
    let (executor, repairs) = RepairChannel::new();
    let engine = Arc::new(oc_observer::ObserverEngine::new(
        observer_config(),
        Arc::new(oc_observer::SystemClock),
        model,
        executor,
        Arc::new(RecordingNotifier::default()),
    ));
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine,
        goals: goals(&harness),
        repairs,
    });
    runtime.start().await.expect("start");

    let (org_id, org_assistant_msg_id) =
        spawn_organizer_and_get_assistant_msg(&harness, &runtime).await;

    {
        let mut q = verdicts.lock().expect("verdicts");
        q.push_back(json!({
            "verdict": "continue",
            "reason": "needs final summary",
            "evidence": ["call_org_verify"]
        }));
        q.push_back(json!({
            "verdict": "done",
            "reason": "organizer verified",
            "evidence": [org_assistant_msg_id]
        }));
    }

    let goal_tools = GoalTools::new(runtime.clone()).registry();
    let goal_set = goal_tools.get("goal_set").expect("goal_set");
    let goal_complete = goal_tools.get("goal_complete").expect("goal_complete");
    let org_ctx = tool_context(&harness, &org_id);

    goal_set
        .execute(
            &org_ctx,
            json!({
                "objective": "verify hello.txt via organizer",
                "criteria": ["hello.txt inspected"]
            }),
        )
        .await
        .expect("goal_set");

    let first = goal_complete
        .execute(&org_ctx, json!({ "evidence": ["call_org_verify"] }))
        .await
        .expect("first goal_complete");
    let first_out = first.output.as_deref().expect("first output");
    assert!(
        first_out.contains("goal remains active")
            && first_out.contains("needs final summary")
            && !first_out.contains("will decide"),
        "expected accurate post-check rejection output, got: {first_out}"
    );

    let judge_input = prompts
        .lock()
        .expect("prompts")
        .iter()
        .find(|p| p.contains("\"verdict\""))
        .expect("judge prompt recorded")
        .clone();
    assert!(
        judge_input.contains("Evidence so far:\n- call_org_verify")
            && judge_input.contains("call_org_verify [read]"),
        "expected formatted evidence and organizer outcome in judge prompt: {judge_input}"
    );

    let second = goal_complete
        .execute(&org_ctx, json!({ "evidence": ["call_org_verify"] }))
        .await
        .expect("second goal_complete");
    let second_out = second.output.as_deref().expect("second output");
    assert!(
        second_out.contains("Goal marked done.") && second_out.contains("\"status\": \"done\""),
        "expected Goal marked done, got: {second_out}"
    );
}
