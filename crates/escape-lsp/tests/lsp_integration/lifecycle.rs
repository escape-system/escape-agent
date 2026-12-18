use std::time::{Duration, Instant};

use escape_lsp::{LspConfig, LspError, LspSupervisor};
use serde_json::json;

#[cfg(unix)]
use super::helpers::FAKE_LSP;
use super::helpers::{Fixture, tool_input};

#[tokio::test]
async fn missing_server_and_unsupported_operations_have_exact_errors() {
    let fixture = Fixture::new("normal");
    let supervisor = fixture.supervisor();
    let unknown = fixture.root.join("notes.zzz");
    std::fs::write(&unknown, "hello").unwrap();

    let error = supervisor
        .execute_tool(&tool_input("hover", &unknown))
        .await
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        format!("no LSP server available for file: {}", unknown.display())
    );

    let error = supervisor
        .execute_tool(&tool_input("rename", &fixture.file))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "unsupported operation: rename");

    let config = LspConfig::from_config(&json!({"lsp": false}));
    let disabled = LspSupervisor::with_options(config, &fixture.root, Fixture::options());
    let error = disabled
        .execute_tool(&tool_input("hover", &fixture.file))
        .await
        .unwrap_err();
    assert_eq!(error.to_string(), "LSP is disabled");
}

#[tokio::test]
async fn crashed_server_is_in_backoff_before_retrying() {
    let fixture = Fixture::new("crash");
    let supervisor = fixture.supervisor();

    let first = supervisor.client_for_file(&fixture.file).await;
    assert!(first.is_err(), "crashing server must fail");
    assert!(
        !matches!(first, Err(LspError::Backoff { .. })),
        "first failure is the spawn failure, not backoff"
    );

    let second = supervisor.client_for_file(&fixture.file).await;
    match second {
        Err(LspError::Backoff { failures, .. }) => assert_eq!(failures, 1),
        other => panic!("expected backoff, got {other:?}"),
    }

    // After the short backoff the server is attempted again.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let third = supervisor.client_for_file(&fixture.file).await;
    assert!(third.is_err());
    assert!(
        !matches!(third, Err(LspError::Backoff { .. })),
        "backoff expired, a fresh attempt should run"
    );

    let statuses = supervisor.statuses().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].status, "error");

    supervisor.shutdown_all().await;
}

#[tokio::test]
async fn shutdown_reaps_a_server_that_ignores_exit() {
    let fixture = Fixture::new("stubborn-exit");
    let supervisor = fixture.supervisor();
    let client = supervisor
        .client_for_file(&fixture.file)
        .await
        .expect("client spawns");

    let started = Instant::now();
    supervisor.shutdown_all().await;
    assert!(client.is_exited(), "killed child must be reaped");
    assert!(
        !fixture.marker.exists(),
        "server ignoring exit must not write the clean-exit marker"
    );
    assert!(
        started.elapsed() < Duration::from_secs(8),
        "shutdown must not hang"
    );
}

#[tokio::test]
async fn initialize_timeout_is_reported_and_child_is_killed() {
    let fixture = Fixture::new("hang");
    let mut options = Fixture::options();
    options.init_timeout = Duration::from_millis(200);
    let supervisor = LspSupervisor::with_options(fixture.config(), &fixture.root, options);

    let error = supervisor.client_for_file(&fixture.file).await.unwrap_err();
    assert!(
        matches!(error, LspError::Timeout { .. }),
        "expected initialize timeout, got {error}"
    );

    let statuses = supervisor.statuses().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].status, "error");
    supervisor.shutdown_all().await;
}

#[tokio::test]
async fn concurrent_callers_share_one_spawn() {
    let fixture = Fixture::new("normal");
    let supervisor = fixture.supervisor();

    let (first, second) = tokio::join!(
        supervisor.client_for_file(&fixture.file),
        supervisor.client_for_file(&fixture.file)
    );
    let first = first.expect("first client");
    let second = second.expect("second client");
    assert_eq!(first.pid(), second.pid(), "one child per key");

    let trace = fixture
        .wait_trace("notification initialized", Duration::from_secs(5))
        .await;
    assert_eq!(
        trace.matches("request initialize ").count(),
        1,
        "initialize must be sent once; trace:\n{trace}"
    );

    supervisor.shutdown_all().await;
    assert!(first.is_exited());
}

#[tokio::test]
async fn large_files_are_not_synchronized() {
    let fixture = Fixture::new("normal");
    let supervisor = fixture.supervisor();
    let client = supervisor
        .client_for_file(&fixture.file)
        .await
        .expect("client spawns");

    let large = fixture.root.join("big.fake");
    std::fs::write(&large, vec![b'x'; 2 * 1024 * 1024 + 16]).expect("large file");
    let result = client.touch_file(&large, false).await.expect("touch");
    assert!(result.is_none(), "large files are skipped");

    let trace = fixture.trace();
    assert!(
        !trace.contains("big.fake"),
        "no didOpen for oversized files; trace:\n{trace}"
    );

    supervisor.shutdown_all().await;
    assert!(client.is_exited(), "child must be reaped after shutdown");
}

#[tokio::test]
async fn idle_clients_are_swept() {
    let fixture = Fixture::new("normal");
    let mut options = Fixture::options();
    options.idle_ttl = Duration::from_millis(100);
    options.sweep_interval = Duration::from_millis(25);
    options.start_sweeper = true;
    let supervisor = LspSupervisor::with_options(fixture.config(), &fixture.root, options);

    let client = supervisor
        .client_for_file(&fixture.file)
        .await
        .expect("client spawns");
    assert_eq!(supervisor.statuses().await.len(), 1);

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert!(
        supervisor.statuses().await.is_empty(),
        "idle client should be evicted"
    );
    assert!(client.is_exited(), "swept child must be reaped");
}

#[test]
fn rpc_closed_duplicates_as_rpc_closed_not_invalid_params() {
    let dup = LspError::Rpc(escape_lsp::RpcError::Closed).duplicate();
    assert!(
        matches!(dup, LspError::Rpc(escape_lsp::RpcError::Closed)),
        "expected RpcError::Closed, got {dup:?}"
    );
}

#[tokio::test]
async fn diagnostics_report_distinguishes_unbacked_files_from_clean_ready_files() {
    let fixture = Fixture::new("normal");
    let supervisor = fixture.supervisor();

    let unknown = fixture.root.join("notes.unknown");
    std::fs::write(&unknown, "hello").unwrap();
    let missing = supervisor.diagnostics_report(&unknown).await;
    assert_eq!(missing.server_state, "not_configured");
    assert_eq!(missing.diagnostics, json!([]));
    assert!(
        missing
            .note
            .as_deref()
            .is_some_and(|n| n.contains("Do NOT treat []"))
    );

    let ready = supervisor.diagnostics_report(&fixture.file).await;
    assert_eq!(ready.server_state, "ready");
    assert!(ready.note.is_none());
    supervisor.shutdown_all().await;
}

#[cfg(unix)]
#[tokio::test]
async fn deno_builtin_requires_deno_json_before_shadowing_typescript() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let bin_dir = root.join("node_modules/.bin");
    std::fs::create_dir_all(&bin_dir).unwrap();
    std::os::unix::fs::symlink(FAKE_LSP, bin_dir.join("deno")).unwrap();
    std::os::unix::fs::symlink(FAKE_LSP, bin_dir.join("typescript-language-server")).unwrap();

    let ts_file = root.join("app.ts");
    std::fs::write(&ts_file, "export const x = 1;\n").unwrap();
    std::fs::write(root.join("package.json"), "{}").unwrap();

    let mut config = LspConfig::from_config(&json!({"lsp": true, "lsp_install": false}));
    for srv in &mut config.servers {
        if srv.id == "deno" || srv.id == "typescript" {
            srv.env.insert("FAKE_LSP_MODE".into(), "normal".into());
        }
    }

    let sup_node = LspSupervisor::with_options(config.clone(), &root, Fixture::options());
    let _client = sup_node
        .client_for_file(&ts_file)
        .await
        .expect("typescript selected");
    let statuses = sup_node.statuses().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].id, "typescript");
    sup_node.shutdown_all().await;

    std::fs::write(root.join("deno.json"), "{}").unwrap();
    let sup_deno = LspSupervisor::with_options(config, &root, Fixture::options());
    let _client = sup_deno
        .client_for_file(&ts_file)
        .await
        .expect("deno selected with manifest");
    let statuses = sup_deno.statuses().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].id, "deno");
    sup_deno.shutdown_all().await;
}

#[cfg(unix)]
#[tokio::test]
async fn repeated_post_init_crashes_trigger_backoff() {
    let fixture = Fixture::new("normal");
    let supervisor = fixture.supervisor();

    let first = supervisor.client_for_file(&fixture.file).await.unwrap();
    let pid1 = first.pid().expect("live lsp child pid");
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid1.to_string()])
        .status();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !first.is_exited() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(first.is_exited());

    // First unexpected exit recovers once immediately.
    let second = supervisor.client_for_file(&fixture.file).await.unwrap();
    let pid2 = second.pid().expect("live lsp child pid");
    let _ = std::process::Command::new("kill")
        .args(["-9", &pid2.to_string()])
        .status();
    let deadline = Instant::now() + Duration::from_secs(2);
    while !second.is_exited() && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(second.is_exited());

    // Second rapid post-init crash enters backoff.
    let err = supervisor.client_for_file(&fixture.file).await.unwrap_err();
    assert!(
        matches!(err, LspError::Backoff { failures: 2, .. }),
        "{err:?}"
    );
    supervisor.shutdown_all().await;
}
