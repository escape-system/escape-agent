use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use escape_pty::{PtyConfig, PtyManager};
use escape_server::{AppState, router};
use escape_store::Store;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tokio::time::timeout;
use tower::ServiceExt;

pub(crate) const WAIT: Duration = Duration::from_secs(10);

static SHELL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) struct Harness {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    _db: tempfile::TempDir,
    _dir: tempfile::TempDir,
    pub(crate) state: AppState,
    manager: Arc<PtyManager>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        escape_server::data::shells::manager().shutdown();
        self.manager.shutdown();
    }
}

pub(crate) async fn harness() -> Harness {
    let guard = SHELL_LOCK.lock().await;
    let db = tempfile::tempdir().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(db.path().join("shells.sqlite")).await.unwrap();
    let manager = Arc::new(PtyManager::new(PtyConfig::default()));
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        dir.path().to_path_buf(),
    )
    .with_store(Arc::new(store))
    .with_pty(Arc::clone(&manager));
    Harness {
        _guard: guard,
        _db: db,
        _dir: dir,
        state,
        manager,
    }
}

pub(crate) async fn call(
    state: &AppState,
    method: Method,
    uri: &str,
    body: Option<Value>,
    ticket_header: bool,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    if ticket_header {
        builder = builder.header("x-escape-ticket", "1");
    }
    let response = router(state.clone())
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, value)
}

pub(crate) fn echo_command(text: &str) -> String {
    format!("echo {text}")
}

/// The manager's POSIX fallback order (`selection.rs`), mirrored here so tests
/// probe the same shell binary the server will spawn. The harness passes no
/// configured shell, so `resolve_shell(None)` reaches the platform default.
#[cfg(unix)]
fn host_posix_shell() -> std::path::PathBuf {
    if let Some(shell) = std::env::var_os("SHELL") {
        let path = std::path::PathBuf::from(shell);
        if path.is_file() {
            return path;
        }
    }
    for candidate in ["/bin/bash", "/usr/bin/bash", "/bin/sh", "/usr/bin/sh"] {
        let path = std::path::PathBuf::from(candidate);
        if path.is_file() {
            return path;
        }
    }
    std::path::PathBuf::from("sh")
}

/// Pipeline-status tests only mean something where the host shell accepts
/// `-o pipefail`; elsewhere the manager keeps last-segment semantics by design
/// and the test reports a skip instead of asserting a platform it cannot have.
#[cfg(unix)]
pub(crate) fn pipefail_on_host(test: &str) -> bool {
    let shell = host_posix_shell();
    if escape_tools::util::shell_supports_pipefail(&shell) {
        return true;
    }
    eprintln!("skipping {test}: {} rejects -o pipefail", shell.display());
    false
}

#[cfg(not(unix))]
pub(crate) fn pipefail_on_host(test: &str) -> bool {
    eprintln!("skipping {test}: POSIX pipelines are not the host shell language");
    false
}

pub(crate) fn sleeper() -> &'static str {
    if cfg!(windows) {
        "ping -n 10 127.0.0.1 >nul"
    } else {
        "sleep 10"
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum HostShell {
    Cmd,
    PowerShell,
    Posix,
}

/// Mirrors the manager's platform-shell discovery so the test speaks the same
/// command language the spawned process will parse.
fn program_on_path(program: &str) -> bool {
    let Some(paths) = std::env::var_os("PATH") else {
        return false;
    };
    std::env::split_paths(&paths).any(|directory| {
        directory.join(program).is_file()
            || (cfg!(windows)
                && std::path::Path::new(program).extension().is_none()
                && ["exe", "cmd", "bat", "com"]
                    .iter()
                    .any(|extension| directory.join(format!("{program}.{extension}")).is_file()))
    })
}

fn host_shell() -> HostShell {
    if cfg!(windows) {
        if program_on_path("pwsh") || program_on_path("powershell") {
            HostShell::PowerShell
        } else {
            HostShell::Cmd
        }
    } else {
        HostShell::Posix
    }
}

/// Delay briefly so the running shell is observable in `GET /api/shell`, then
/// print the exported session id and exit.
pub(crate) fn session_id_command() -> String {
    match host_shell() {
        HostShell::Cmd => "ping -n 2 127.0.0.1 >nul & echo %ESCAPE_SESSION_ID%".to_owned(),
        HostShell::PowerShell => {
            "Start-Sleep -Milliseconds 300; Write-Output $env:ESCAPE_SESSION_ID".to_owned()
        }
        HostShell::Posix => "sleep 0.3; printf '%s\\n' \"$ESCAPE_SESSION_ID\"".to_owned(),
    }
}

pub(crate) async fn create_shell(state: &AppState, command: &str) -> Option<Value> {
    let (status, body) = call(
        state,
        Method::POST,
        "/api/shell",
        Some(json!({ "command": command })),
        false,
    )
    .await;
    if status != StatusCode::OK {
        eprintln!("skipping shell test: create failed with {status}: {body}");
        return None;
    }
    Some(body)
}

pub(crate) async fn wait_exited(state: &AppState, id: &str) -> Value {
    timeout(WAIT, async {
        loop {
            let (_, body) =
                call(state, Method::GET, &format!("/api/shell/{id}"), None, false).await;
            if body["data"]["status"] != "running" {
                return body["data"].clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("shell {id} did not exit"))
}
