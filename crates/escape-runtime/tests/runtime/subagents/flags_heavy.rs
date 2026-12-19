//! Execution flags (`complex` grading, `heavy` subagent toggle, and
//! `heavy.primary` whole-file mode on primary agents) regression tests.

use std::fmt::Write as _;
use std::sync::Arc;

use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn complex_levels_and_max_depth_override_govern_depth_and_root_tools() {
    // 1. Complex Level 1 -> max_depth = 2, root retains direct `read` tool.
    let harness = Harness::new(
        vec![
            tool_script("c1", json!({"path": "note.txt"})),
            text_script("level 1 done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    std::fs::write(harness.work.join("note.txt"), "hello level 1\n").unwrap();

    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": { "complex": { "enabled": true, "level": 1 } }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch level 1");

    harness.prompt("read note cleanly").await;

    let tools_used = recorded_tool_names(&harness).await;
    assert!(
        tools_used.contains(&"read".to_owned()),
        "Level 1 keeps root read: {tools_used:?}"
    );

    // 2. Explicit `metadata.maxDepth` is honored even when `subagentMode = basic`.
    let harness_depth = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    harness_depth
        .store
        .patch_session(
            &harness_depth.session,
            escape_store::SessionPatch {
                metadata: Some(json!({ "subagentMode": "basic", "maxDepth": 3 })),
                ..Default::default()
            },
        )
        .await
        .expect("patch maxDepth");
    let tool = subagent_tool(&harness_depth, "subagent");
    let d1 = tool
        .execute(
            &tool_context(&harness_depth, &harness_depth.session),
            json!({
                "agent": "general",
                "description": "d1",
                "prompt": "spawn deeper",
                "background": true,
            }),
        )
        .await
        .expect("depth 1 ok");
    let d1_id = d1.metadata.unwrap()["sessionID"]
        .as_str()
        .unwrap()
        .to_owned();
    let d2 = tool
        .execute(
            &tool_context(&harness_depth, &d1_id),
            json!({
                "agent": "explore",
                "description": "d2",
                "prompt": "read deeper",
                "background": true,
            }),
        )
        .await
        .expect("explicit maxDepth=3 allows depth 2 even in basic mode");
    assert_eq!(d2.metadata.unwrap()["status"], "running");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn heavy_subagent_toggle_and_primary_heavy_mode_read_whole_files() {
    // Prepare a 65 KB, 2500-line file (exceeds default 50 KB & 48 KB inline output cap).
    let mut big = String::new();
    for i in 1..=2_500 {
        let _ = writeln!(big, "line-{i:04}: {}", "y".repeat(30));
    }
    assert!(big.len() > 60_000);

    // 1. Primary Heavy mode (`flags.heavy.primary = true`) in Complex Level 1 (Assisted)
    // keeps `read` open on root AND delivers the full final line untruncated.
    let harness = Harness::new(
        vec![
            tool_script("r1", json!({"path": "big.rs"})),
            text_script("primary read whole file"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    std::fs::write(harness.work.join("big.rs"), &big).unwrap();
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 1 },
                        "heavy": { "enabled": true, "primary": true }
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch heavy flags");

    harness.prompt("inspect big.rs in heavy primary mode").await;

    let messages = super::session_messages(&harness.store, &harness.session).await;
    let tool_part = messages
        .iter()
        .flat_map(|m| m["content"].as_array().into_iter().flatten())
        .find(|p| p["type"] == "tool" && p["name"] == "read")
        .expect("read tool part present");
    let state = &tool_part["state"];
    let content_text = state["content"][0]["text"].as_str().unwrap_or_default();
    assert!(
        content_text.contains("2500: line-2500:"),
        "Primary heavy mode at L1 must preserve whole file inline without 48KB spill truncation: tail={:?}",
        &content_text[content_text.len().saturating_sub(200)..]
    );
    assert_eq!(state["metadata"]["whole"], true);
    assert_eq!(state["metadata"]["truncated"], false);

    // 2. Complex Level 4 with explicit `rootTools: "readonly"`, `heavy.primary = true`,
    // and `heavy.enabled = true` preserves primary core capabilities (`read`, `glob`,
    // `grep`, `code_intel`, `shell`, `job`, orchestration) while restricting ONLY
    // side-effecting direct mutation tools (`write`, `edit`, `patch`, `symbol_edit`)
    // with structured `complex_side_effect_denied` denials and a delegate alternative.
    let l4_harness = Harness::new(
        vec![
            named_tool_script("read", "call_core_read", json!({"path": "core.txt"})),
            named_tool_script(
                "shell",
                "call_core_shell",
                json!({"command": "echo l4-verify"}),
            ),
            named_tool_script(
                "write",
                "call_blocked_write",
                json!({"path": "blocked.txt", "content": "no"}),
            ),
            named_tool_script(
                "symbol_edit",
                "call_blocked_symbol",
                json!({"symbol": "Foo", "operation": "preview", "path": "big.rs"}),
            ),
            text_script("delegating to organizer"),
            named_tool_script("read", "call_heavy_read", json!({"path": "big.rs"})),
            text_script("heavy worker whole read ok"),
            text_script("organizer saw heavy pref"),
            text_script("coordinated heavy worker ok"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    std::fs::write(l4_harness.work.join("big.rs"), &big).unwrap();
    std::fs::write(l4_harness.work.join("core.txt"), "root core read ok\n").unwrap();
    l4_harness
        .store
        .patch_session(
            &l4_harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 4 },
                        "heavy": { "enabled": true, "primary": true },
                        "rootTools": "readonly"
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch L4 + heavy flags");

    l4_harness.prompt("analyze complex multi-module repo").await;

    let reqs = l4_harness.model.requests();
    let root_req = &reqs[0];
    let root_tool_names: Vec<&str> = root_req.tools.iter().map(|t| t.name.as_str()).collect();
    for forbidden in ["write", "edit", "patch", "symbol_edit"] {
        assert!(
            !root_tool_names.contains(&forbidden),
            "Complex L4 root strips side-effecting `{forbidden}`: {root_tool_names:?}"
        );
    }
    for retained in [
        "read",
        "glob",
        "grep",
        "code_intel",
        "shell",
        "job",
        "subagent",
    ] {
        assert!(
            root_tool_names.contains(&retained),
            "Complex L4 root retains core `{retained}` even when heavy.primary=true: {root_tool_names:?}"
        );
    }
    let root_sys = root_req.system.join("\n");
    assert!(
        root_sys.contains(
            "SEPARATE fresh `subagent(agent=\"organizer\", ...)` per distinct class/phase"
        ),
        "Complex L4 root prompt enforces per-class organizer workflow: {root_sys}"
    );
    assert!(
        root_sys.contains("[Primary Capability Preservation")
            && root_sys.contains("complex_side_effect_denied"),
        "Complex L4 readonly root prompt must explain retained core tools and structured side-effect denial: {root_sys}"
    );
    assert!(
        !root_sys.contains("root file/search/edit/shell tools remain disabled"),
        "Complex L4 readonly root prompt must not claim core read/search/shell tools are disabled: {root_sys}"
    );
    assert!(
        root_sys.contains("[Heavy Mode Active"),
        "Readonly root with heavy.primary=true retains whole-file direct reads: {root_sys}"
    );
    let read_result = request_tool_result(&reqs[1], 0);
    assert!(
        read_result.contains("root core read ok"),
        "Complex L4 root read must succeed with real content: {read_result}"
    );
    let shell_result = request_tool_result(&reqs[2], 1);
    assert!(
        shell_result.contains("l4-verify"),
        "Complex L4 root shell (verify/read/build capability) must succeed: {shell_result}"
    );
    let write_result = request_tool_result(&reqs[3], 2);
    assert!(
        write_result.contains("disabled for the root orchestrator")
            && write_result.contains("reason_code=complex_side_effect_denied")
            && write_result.contains("organizer"),
        "Complex L4 write must fail with structured complex denial + delegate alternative: {write_result}"
    );
    let blocked_result = request_tool_result(&reqs[4], 3);
    assert!(
        blocked_result.contains("disabled for the root orchestrator")
            && blocked_result.contains("reason_code=complex_side_effect_denied")
            && blocked_result.contains("Delegate the edit."),
        "Complex L4 symbol_edit must fail with structured complex denial + remediation: {blocked_result}"
    );
    assert!(
        !l4_harness.work.join("blocked.txt").exists(),
        "denied Complex L4 write must not create its target file"
    );
    let failed = l4_harness.sink.data("session.tool.failed");
    assert_eq!(
        failed.len(),
        2,
        "only the two side-effect mutation calls fail: {failed:?}"
    );
    for (call_id, tool) in [
        ("call_blocked_write", "write"),
        ("call_blocked_symbol", "symbol_edit"),
    ] {
        let evt = failed
            .iter()
            .find(|evt| evt["id"] == call_id)
            .unwrap_or_else(|| panic!("missing failed event for {call_id}: {failed:?}"));
        assert_eq!(evt["error"]["type"], "ComplexModePolicyError");
        assert_eq!(evt["executed"], false);
        assert_eq!(
            evt["metadata"]["policy"]["reasonCode"], "complex_side_effect_denied",
            "{evt:?}"
        );
        assert_eq!(evt["metadata"]["policy"]["tool"], tool);
        assert_eq!(evt["metadata"]["policy"]["source"], "complex");
        assert_eq!(evt["metadata"]["policy"]["alternative"]["kind"], "delegate");
        assert_eq!(
            evt["metadata"]["policy"]["alternative"]["agent"],
            "organizer"
        );
        let msg = evt["error"]["message"].as_str().unwrap_or_default();
        assert!(
            msg.contains("[reason_code=complex_side_effect_denied; Delegate the edit.]"),
            "model-visible error must carry reason_code + remediation: {msg}"
        );
    }
    let denied = l4_harness.sink.data("policy.denied");
    assert_eq!(
        denied.len(),
        2,
        "each side-effect denial emits exactly one policy.denied event: {denied:?}"
    );
    assert!(
        denied
            .iter()
            .any(|evt| evt["toolCallID"] == "call_blocked_write"
                && evt["tool"] == "write"
                && evt["reasonCode"] == "complex_side_effect_denied"
                && evt["source"] == "complex"
                && evt["alternative"]["agent"] == "organizer"
                && evt.get("missionID").is_none()
                && !evt.to_string().contains("null")),
        "policy.denied write shape: {denied:?}"
    );
    assert!(
        l4_harness
            .store
            .events_after(&l4_harness.session, 0, 500)
            .await
            .expect("events")
            .iter()
            .filter(|evt| evt.kind == "policy.denied")
            .all(|evt| evt.version == 1),
        "durable policy.denied events are v1"
    );
    let messages = super::session_messages(&l4_harness.store, &l4_harness.session).await;
    let write_part = messages
        .iter()
        .filter(|m| m["type"] == "assistant")
        .flat_map(|m| m["content"].as_array().cloned().unwrap_or_default())
        .find(|p| p["type"] == "tool" && p["id"] == "call_blocked_write")
        .expect("write tool part");
    assert_eq!(
        write_part["state"]["metadata"]["policy"]["reasonCode"], "complex_side_effect_denied",
        "persisted tool part Error.metadata.policy: {write_part:?}"
    );

    // 3. Spawning `agent: "heavy"` in Complex L4 still works with untruncated
    // `whole: true` reads and receives anti-shell-loop / organizer / foreman guidance.
    let spawn_l4 = subagent_tool(&l4_harness, "subagent");
    let heavy_out = spawn_l4
        .execute(
            &tool_context(&l4_harness, &l4_harness.session),
            json!({
                "agent": "heavy",
                "description": "deep read",
                "prompt": "inspect big.rs",
                "background": false,
            }),
        )
        .await
        .expect("heavy worker succeeds in L4");
    let heavy_sid = heavy_out.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("heavy sid")
        .to_owned();
    let heavy_msgs = super::session_messages(&l4_harness.store, &heavy_sid).await;
    let heavy_read = heavy_msgs
        .iter()
        .flat_map(|m| m["content"].as_array().into_iter().flatten())
        .find(|p| p["type"] == "tool" && p["name"] == "read")
        .expect("heavy worker read part");
    let heavy_read_text = heavy_read["state"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(heavy_read_text.contains("2500: line-2500:"));
    assert_eq!(heavy_read["state"]["metadata"]["whole"], true);
    assert_eq!(heavy_read["state"]["metadata"]["truncated"], false);

    let reqs_after_heavy = l4_harness.model.requests();
    let heavy_req = reqs_after_heavy
        .iter()
        .find(|r| r.system.join("\n").contains("Heavy Engineering"))
        .expect("heavy worker request");
    let heavy_sys = heavy_req.system.join("\n");
    assert!(
        heavy_sys.contains("open persistent coordinator `agent: \"organizer\"`")
            && heavy_sys.contains("`foreman`"),
        "uncoordinated heavy worker in Complex L4 should be guided toward organizer/foreman instead of shell loops: {heavy_sys}"
    );

    // Spawning `organizer` in L4 + `heavy.primary = true` carries the heavy preference hint
    // and keeps `read` + `code_intel` open on `organizer`.
    let org_out = spawn_l4
        .execute(
            &tool_context(&l4_harness, &l4_harness.session),
            json!({
                "agent": "organizer",
                "description": "orchestrate l4",
                "prompt": "coordinate work",
                "background": false,
            }),
        )
        .await
        .expect("organizer succeeds in L4");
    let org_id = org_out.metadata.expect("org meta")["sessionID"]
        .as_str()
        .expect("org id")
        .to_owned();
    let reqs_after_org = l4_harness.model.requests();
    let org_req = reqs_after_org
        .iter()
        .find(|r| r.system.join("\n").contains("[Coordinator Placement]"))
        .expect("organizer request");
    let org_sys = org_req.system.join("\n");
    assert!(
        org_sys.contains("Heavy preference is active"),
        "organizer should see heavy preference when heavy.primary is toggled at L4: {org_sys}"
    );
    assert!(
        org_req.tools.iter().any(|t| t.name == "read")
            && org_req.tools.iter().any(|t| t.name == "code_intel"),
        "organizer retains read & code_intel in Complex L4"
    );

    // When `organizer` dispatches `heavy`, the worker gets coordinated heavy discipline
    // rather than uncoordinated "running without a coordinator" advice.
    let _coord_heavy = spawn_l4
        .execute(
            &tool_context(&l4_harness, &org_id),
            json!({
                "agent": "heavy",
                "description": "coordinated heavy",
                "prompt": "deep audit",
                "background": false,
            }),
        )
        .await
        .expect("organizer spawns heavy worker");
    let reqs_after_coord_heavy = l4_harness.model.requests();
    let coord_heavy_req = reqs_after_coord_heavy
        .iter()
        .find(|r| {
            r.system
                .join("\n")
                .contains("Coordinated Heavy worker discipline")
        })
        .expect("coordinated heavy request");
    let coord_heavy_sys = coord_heavy_req.system.join("\n");
    assert!(
        !coord_heavy_sys.contains("running without a coordinator"),
        "coordinated heavy worker must not get uncoordinated notice: {coord_heavy_sys}"
    );

    // 4. When `flags.heavy.enabled = false`, spawning `agent: "heavy"` is rejected.
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 2 },
                        "heavy": { "enabled": false, "primary": false }
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("disable heavy");
    let spawn = subagent_tool(&harness, "subagent");
    let err = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "heavy",
                "description": "disabled",
                "prompt": "try heavy",
            }),
        )
        .await
        .expect_err("heavy spawn must fail when heavy flag is false");
    assert!(
        err.message.contains("HeavyAgentDisabledError"),
        "{}",
        err.message
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn complex_l4_defaults_to_pure_orchestrator_with_readonly_job_only() {
    let harness = Harness::new(
        vec![
            named_tool_script("read", "call_orch_read", json!({"path": "demo.txt"})),
            named_tool_script("shell", "call_orch_shell", json!({"command": "echo nope"})),
            named_tool_script(
                "write",
                "call_orch_write",
                json!({"path": "nope.txt", "content": "x"}),
            ),
            named_tool_script(
                "job",
                "call_orch_job_queue",
                json!({"action": "queue", "command": "echo no"}),
            ),
            named_tool_script("job", "call_orch_job_status", json!({"action": "status"})),
            text_script("pure orchestrator finished"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    std::fs::write(harness.work.join("demo.txt"), "secret\n").unwrap();
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 4 },
                        "heavy": { "enabled": true, "primary": true }
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch L4 default orchestrator flags");

    harness.prompt("coordinate classes cleanly").await;

    let reqs = harness.model.requests();
    let root_req = &reqs[0];
    let tools: Vec<&str> = root_req.tools.iter().map(|t| t.name.as_str()).collect();
    for blocked in [
        "write",
        "edit",
        "patch",
        "symbol_edit",
        "read",
        "glob",
        "grep",
        "code_intel",
        "shell",
    ] {
        assert!(
            !tools.contains(&blocked),
            "L4 pure orchestrator must strip `{blocked}`: {tools:?}"
        );
    }
    for kept in ["subagent", "roster", "talk", "box_write", "box_read", "job"] {
        assert!(
            tools.contains(&kept),
            "L4 pure orchestrator must keep `{kept}`: {tools:?}"
        );
    }
    let sys = root_req.system.join("\n");
    assert!(
        sys.contains("[Pure Orchestrator Root")
            && sys.contains(
                "SEPARATE fresh `subagent(agent=\"organizer\", ...)` per distinct class/phase"
            )
            && sys.contains("Multiple `foreman` conveyor supervisors are allowed")
            && !sys.contains("[Heavy Mode Active"),
        "L4 pure orchestrator prompt mismatch: {sys}"
    );
    let read_res = request_tool_result(&reqs[1], 0);
    assert!(
        read_res.contains("complex_orchestrator_tool_denied"),
        "{read_res}"
    );
    let shell_res = request_tool_result(&reqs[2], 1);
    assert!(
        shell_res.contains("complex_orchestrator_tool_denied"),
        "{shell_res}"
    );
    let write_res = request_tool_result(&reqs[3], 2);
    assert!(
        write_res.contains("complex_side_effect_denied"),
        "{write_res}"
    );
    let job_queue_res = request_tool_result(&reqs[4], 3);
    assert!(
        job_queue_res.contains("complex_orchestrator_tool_denied"),
        "{job_queue_res}"
    );
    let job_status_res = request_tool_result(&reqs[5], 4);
    assert!(
        !job_status_res.contains("complex_orchestrator_tool_denied")
            && !job_status_res.contains("ComplexModePolicyError"),
        "read-only job status must stay allowed in orchestrator mode: {job_status_res}"
    );
    assert!(!harness.work.join("nope.txt").exists());
}

#[tokio::test]
async fn orchestrator_denies_all_mutating_job_actions_and_allows_status_list_wait() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 4 },
                        "foreman": { "enabled": false }
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch L4 orchestrator with foreman off");

    for action in [
        "queue", "schedule", "hold", "release", "merge", "split", "order", "cancel", "restart",
        "notify", "deploy",
    ] {
        let err = harness
            .runtime
            .mcp_bridge_call_tool(&harness.session, true, "job", json!({"action": action}))
            .await
            .expect("bridge result")
            .expect_err("mutating job action must be denied in orchestrator mode");
        assert!(
            err.message.contains("complex_orchestrator_tool_denied"),
            "action {action}: {}",
            err.message
        );
    }

    for action in ["status", "list"] {
        let res = harness
            .runtime
            .mcp_bridge_call_tool(&harness.session, true, "job", json!({"action": action}))
            .await
            .expect("bridge result");
        if let Err(err) = res {
            assert!(
                !err.message.contains("complex_orchestrator_tool_denied"),
                "read-only job action `{action}` must not be blocked: {}",
                err.message
            );
        }
    }

    // Even when `include_direct_tools` is false (real ACP `--no-direct-tools` bridge),
    // pure Orchestrator root must still expose `job` for read-only status/list/wait.
    let defs = harness
        .runtime
        .mcp_bridge_tool_definitions(&harness.session, false)
        .await
        .expect("bridge defs");
    assert!(
        defs.iter().any(|d| d.name == "job"),
        "Orchestrator ACP bridge must expose read-only `job`: {:?}",
        defs.iter().map(|d| &d.name).collect::<Vec<_>>()
    );
    let list_res = harness
        .runtime
        .mcp_bridge_call_tool(&harness.session, false, "job", json!({"action": "LIST"}))
        .await
        .expect("bridge result");
    if let Err(err) = list_res {
        assert!(
            !err.message.contains("not enabled")
                && !err.message.contains("complex_orchestrator_tool_denied")
                && !err.message.contains("unknown job action"),
            "case-insensitive read-only job action must pass bridge & tool dispatch: {}",
            err.message
        );
    }
}

#[tokio::test]
async fn full_root_tools_override_and_disabled_foreman_prompt_behavior() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_full_write",
                json!({"path": "override-ok.txt", "content": "allowed"}),
            ),
            text_script("full override done"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 4 },
                        "rootTools": "full",
                        "foreman": { "enabled": false }
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch L4 with rootTools=full and foreman=false");

    harness.prompt("write directly under full override").await;
    let reqs = harness.model.requests();
    let names: Vec<&str> = reqs[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert!(
        names.contains(&"write"),
        "rootTools=full must keep write: {names:?}"
    );
    let sys = reqs[0].system.join("\n");
    assert!(
        sys.contains("`foreman` is disabled via flags")
            && sys.contains("open a fresh `organizer` per distinct class/phase"),
        "prompt must reflect foreman disabled and per-class organizer: {sys}"
    );
    assert_eq!(
        std::fs::read_to_string(harness.work.join("override-ok.txt")).unwrap(),
        "allowed"
    );
}

#[tokio::test]
async fn mcp_bridge_background_subagent_records_tool_call_id_and_settles() {
    let harness = Harness::new(
        vec![text_script("child finished")],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;

    let res = harness
        .runtime
        .mcp_bridge_call_tool(
            &harness.session,
            false,
            "subagent",
            json!({
                "agent": "general",
                "description": "bridge wait check",
                "prompt": "say done",
                "background": true
            }),
        )
        .await
        .expect("bridge call")
        .expect("subagent ok");
    let meta = res.metadata.expect("subagent metadata");
    let wait_id = meta["waitID"].as_str().expect("waitID");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if harness.runtime.waits_snapshot(&harness.session).is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "background subagent wait stayed active after child finished: {:?}",
            harness.runtime.waits_snapshot(&harness.session)
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let events = harness.sink.data("session.wait.updated");
    let matching: Vec<_> = events
        .iter()
        .filter(|data| data["wait"]["id"].as_str() == Some(wait_id))
        .collect();
    assert!(
        !matching.is_empty(),
        "expected session.wait.updated events for {wait_id}"
    );
    for data in &matching {
        let tool_call_id = data["wait"]["toolCallID"]
            .as_str()
            .expect("toolCallID string");
        assert!(
            tool_call_id.starts_with("mcp_"),
            "expected scoped mcp_ toolCallID on wait event, got {tool_call_id:?}"
        );
    }
    assert!(
        matching
            .iter()
            .any(|data| data["wait"]["status"].as_str() == Some("completed")),
        "expected wait {wait_id} to settle completed: {matching:?}"
    );
}

async fn recorded_tool_names(harness: &Harness) -> Vec<String> {
    let msgs = super::session_messages(&harness.store, &harness.session).await;
    msgs.iter()
        .flat_map(|m| m["content"].as_array().into_iter().flatten())
        .filter(|p| p["type"] == "tool")
        .filter_map(|p| p["name"].as_str().map(str::to_owned))
        .collect::<Vec<String>>()
}
