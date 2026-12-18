use std::path::PathBuf;
use std::time::Duration;

use escape_lsp::{LspDiagnosticsEvent, LspEvent, LspToolInput};
use serde_json::json;

use super::helpers::{Fixture, tool_input};

#[tokio::test]
async fn initialize_handshake_answers_server_requests() {
    let fixture = Fixture::new("normal");
    let supervisor = fixture.supervisor();
    let client = supervisor
        .client_for_file(&fixture.file)
        .await
        .expect("client spawns");

    assert!(client.capabilities()["hoverProvider"].as_bool().unwrap());
    assert!(client.supports_pull_diagnostics());

    fixture
        .wait_trace("response folders", Duration::from_secs(5))
        .await;
    // `workspace/didChangeConfiguration` and `response folders` flush on
    // independent client tasks, so wait for both before asserting every line.
    let trace = fixture
        .wait_trace(
            "notification workspace/didChangeConfiguration",
            Duration::from_secs(5),
        )
        .await;
    for expected in [
        "notification initialized",
        "notification workspace/didChangeConfiguration",
        "send workspace/configuration",
        "response configuration result=[{\"enabled\":true}]",
        "response progress",
        "response register",
    ] {
        assert!(trace.contains(expected), "missing {expected:?} in\n{trace}");
    }

    let statuses = supervisor.statuses().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].id, "fake");
    assert_eq!(statuses[0].status, "connected");
    assert_eq!(statuses[0].root, fixture.root.to_string_lossy());

    supervisor.shutdown_all().await;
    assert!(client.is_exited(), "child must be reaped");
    let marker = std::fs::read_to_string(&fixture.marker).expect("exit marker");
    assert_eq!(
        marker.trim().parse::<u32>().expect("pid in marker"),
        client.pid().expect("child pid")
    );
}

#[tokio::test]
async fn diagnostics_push_and_pull_are_cached_and_emitted() {
    let fixture = Fixture::new("normal");
    let supervisor = fixture.supervisor();
    let mut events = supervisor.subscribe();

    let client = supervisor
        .client_for_file(&fixture.file)
        .await
        .expect("client spawns");
    assert!(client.supports_pull_diagnostics());

    let cached = client
        .touch_file(&fixture.file, true)
        .await
        .expect("touch")
        .expect("diagnostics");
    assert_eq!(cached.version, Some(0));
    assert!(!cached.errors().is_empty(), "severity-1 error expected");
    assert!(cached.merged().len() >= 2);

    let event = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if let Ok(LspEvent::Diagnostics(LspDiagnosticsEvent { server_id, path })) =
                events.recv().await
            {
                return (server_id, path);
            }
        }
    })
    .await
    .expect("diagnostics event");
    assert_eq!(event.0, "fake");
    assert_eq!(
        PathBuf::from(event.1),
        std::fs::canonicalize(&fixture.file).unwrap()
    );

    // A second touch sends didChange with an incremented version.
    let second = client
        .touch_file(&fixture.file, true)
        .await
        .expect("touch")
        .expect("diagnostics");
    assert_eq!(second.version, Some(1));
    let trace = fixture
        .wait_trace("\"version\":1", Duration::from_secs(3))
        .await;
    assert!(trace.contains("request textDocument/diagnostic"));

    let diagnostics = supervisor
        .execute_diagnostics_tool(&fixture.file)
        .await
        .expect("diagnostics tool");
    assert!(
        diagnostics
            .as_array()
            .is_some_and(|items| !items.is_empty())
    );

    supervisor.shutdown_all().await;
    assert!(client.is_exited(), "child must be reaped");
}

#[tokio::test]
async fn navigation_operations_return_json() {
    let fixture = Fixture::new("normal");
    let supervisor = fixture.supervisor();

    let hover = supervisor
        .execute_tool(&tool_input("hover", &fixture.file))
        .await
        .expect("hover");
    assert_eq!(hover["contents"]["value"], "hover 0:0");

    let definition = supervisor
        .execute_tool(&tool_input("goToDefinition", &fixture.file))
        .await
        .expect("definition");
    let locations = definition.as_array().expect("location array");
    assert_eq!(locations.len(), 1);
    assert!(
        locations[0]["uri"]
            .as_str()
            .unwrap()
            .starts_with("file:///")
    );

    let references = supervisor
        .execute_tool(&tool_input("findReferences", &fixture.file))
        .await
        .expect("references");
    assert_eq!(references.as_array().unwrap().len(), 2);

    let symbols = supervisor
        .execute_tool(&tool_input("documentSymbol", &fixture.file))
        .await
        .expect("document symbols");
    assert_eq!(symbols.as_array().unwrap().len(), 1);
    assert_eq!(symbols[0]["name"], "fake_symbol");

    let implementation = supervisor
        .execute_tool(&tool_input("goToImplementation", &fixture.file))
        .await
        .expect("implementation");
    assert_eq!(implementation.as_array().unwrap().len(), 1);

    let prepared = supervisor
        .execute_tool(&tool_input("prepareCallHierarchy", &fixture.file))
        .await
        .expect("prepare");
    assert_eq!(prepared.as_array().unwrap().len(), 1);

    let incoming = supervisor
        .execute_tool(&tool_input("incomingCalls", &fixture.file))
        .await
        .expect("incoming");
    assert_eq!(incoming.as_array().unwrap().len(), 1);

    let outgoing = supervisor
        .execute_tool(&tool_input("outgoingCalls", &fixture.file))
        .await
        .expect("outgoing");
    assert_eq!(outgoing.as_array().unwrap().len(), 1);

    let workspace = supervisor
        .execute_tool(
            &LspToolInput::from_value(json!({
                "operation": "workspaceSymbol",
                "filePath": fixture.file.to_string_lossy(),
                "query": "abc"
            }))
            .unwrap(),
        )
        .await
        .expect("workspace symbols");
    assert_eq!(workspace["truncated"], true);
    assert_eq!(
        workspace["symbols"].as_array().unwrap().len(),
        escape_lsp::WORKSPACE_SYMBOL_LIMIT
    );
    assert_eq!(workspace["symbols"][0]["name"], "abc_0");

    supervisor.shutdown_all().await;
    assert!(fixture.marker.exists(), "clean exit marker expected");
}
