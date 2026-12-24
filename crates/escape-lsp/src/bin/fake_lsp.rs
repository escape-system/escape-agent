//! Deterministic fake LSP server used by the integration tests.
//!
//! Controlled through environment variables:
//! - `FAKE_LSP_MODE`: `normal` (default), `crash`, `hang`, `stubborn-exit`,
//!   `flood-init`.
//! - `FAKE_LSP_TRACE`: append every received message / notable event here.
//! - `FAKE_LSP_EXIT_MARKER`: written on a clean `exit` notification.
//!
//! It never touches the network and speaks only the subset the client needs.

#[path = "fake_lsp/handlers.rs"]
mod handlers;

use std::collections::HashMap;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use escape_lsp::rpc::{RequestId, RpcMessage, SyncFrameReader};
use serde_json::{Value, json};

use handlers::{compact, sample_diagnostics, send};

fn main() -> ExitCode {
    let mode = std::env::var("FAKE_LSP_MODE").unwrap_or_else(|_| "normal".into());
    let mut server = Server {
        mode,
        trace: std::env::var("FAKE_LSP_TRACE").ok().map(PathBuf::from),
        marker: std::env::var("FAKE_LSP_EXIT_MARKER")
            .ok()
            .map(PathBuf::from),
        pending: HashMap::new(),
        flood_received: 0,
    };
    server.trace_line("start");

    if server.mode == "crash" {
        server.trace_line("crash");
        return ExitCode::from(3);
    }

    let stdin = std::io::stdin();
    let mut reader = SyncFrameReader::new(stdin.lock());
    let stdout = std::io::stdout();
    let mut out = stdout.lock();

    loop {
        let message = match reader.read_message() {
            Ok(Some(message)) => message,
            Ok(None) => break,
            Err(error) => {
                server.trace_line(&format!("framing-error {error}"));
                break;
            }
        };
        match message {
            RpcMessage::Request { id, method, params } => {
                server.trace_line(&format!("request {} {}", method, compact(&params)));
                if server.mode == "hang" {
                    continue;
                }
                server.handle_request(&mut out, &id, &method, &params);
            }
            RpcMessage::Notification { method, params } => {
                server.trace_line(&format!("notification {} {}", method, compact(&params)));
                if server.mode == "hang" {
                    continue;
                }
                if server.handle_notification(&mut out, &method, &params) {
                    return ExitCode::SUCCESS;
                }
            }
            RpcMessage::Response { id, result, error } => {
                let label = id
                    .as_ref()
                    .and_then(|id| server.pending.remove(id))
                    .unwrap_or("unsolicited");
                let error_json = error.as_ref().map_or(Value::Null, |error| {
                    serde_json::to_value(error).unwrap_or(Value::Null)
                });
                if label == "flood" {
                    server.flood_received += 1;
                    if server.flood_received == FLOOD_REQUEST_COUNT {
                        server.trace_line("flood-complete");
                    }
                    continue;
                }
                server.trace_line(&format!(
                    "response {label} result={} error={}",
                    compact(&result.unwrap_or(Value::Null)),
                    compact(&error_json),
                ));
            }
        }
    }

    if server.mode == "stubborn-exit" {
        std::thread::sleep(Duration::from_secs(5));
    }
    server.trace_line("eof");
    ExitCode::SUCCESS
}

const FLOOD_REQUEST_COUNT: usize = 120;

struct Server {
    mode: String,
    trace: Option<PathBuf>,
    marker: Option<PathBuf>,
    pending: HashMap<RequestId, &'static str>,
    flood_received: usize,
}

impl Server {
    fn trace_line(&self, line: &str) {
        let Some(path) = &self.trace else {
            return;
        };
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(file, "{line}");
        }
    }

    fn handle_request(
        &mut self,
        out: &mut impl Write,
        id: &RequestId,
        method: &str,
        params: &Value,
    ) {
        match method {
            "initialize" => self.initialize(out, id),
            "shutdown" => {
                send(
                    out,
                    &json!({ "jsonrpc": "2.0", "id": id, "result": Value::Null }),
                );
            }
            _ => {
                if handlers::handle_navigation(out, id, method, params) {
                    return;
                }
                if handlers::handle_hierarchy(out, id, method, params) {
                    return;
                }
                if handlers::handle_diagnostic(out, id, method, params) {
                    return;
                }
                send(
                    out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": id,
                        "error": { "code": -32601, "message": format!("method not found: {method}") }
                    }),
                );
            }
        }
    }

    fn initialize(&mut self, out: &mut impl Write, id: &RequestId) {
        send(
            out,
            &json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "capabilities": {
                        "textDocumentSync": { "openClose": true, "change": 1 },
                        "hoverProvider": true,
                        "definitionProvider": true,
                        "referencesProvider": true,
                        "implementationProvider": true,
                        "documentSymbolProvider": true,
                        "workspaceSymbolProvider": true,
                        "callHierarchyProvider": true,
                        "diagnosticProvider": {
                            "interFileDependencies": false,
                            "workspaceDiagnostics": false
                        }
                    },
                    "serverInfo": { "name": "fake-lsp", "version": "0.1.0" }
                }
            }),
        );
        if self.mode == "flood-init" {
            let pad = "x".repeat(1024);
            for offset in 0..FLOOD_REQUEST_COUNT {
                let request_id = 1000 + i64::try_from(offset).unwrap_or(0);
                self.pending.insert(RequestId::Number(request_id), "flood");
                send(
                    out,
                    &json!({
                        "jsonrpc": "2.0",
                        "id": request_id,
                        "method": "workspace/configuration",
                        "params": {
                            "items": [{ "section": "fake" }],
                            "pad": pad,
                        },
                    }),
                );
            }
            self.trace_line("flood-sent");
            return;
        }
        self.request_from_client(out, 900, "configuration");
        self.request_from_client(out, 901, "progress");
        self.request_from_client(out, 902, "register");
        self.request_from_client(out, 903, "folders");
    }

    fn request_from_client(&mut self, out: &mut impl Write, id: i64, kind: &'static str) {
        self.pending.insert(RequestId::Number(id), kind);
        let (method, params) = match kind {
            "configuration" => (
                "workspace/configuration",
                json!({ "items": [{ "section": "fake" }] }),
            ),
            "progress" => (
                "window/workDoneProgress/create",
                json!({ "token": "fake-token" }),
            ),
            "register" => (
                "client/registerCapability",
                json!({ "registrations": [{ "id": "watcher", "method": "workspace/didChangeWatchedFiles", "registerOptions": { "watchers": [{ "globPattern": "**/*.fake" }] } }] }),
            ),
            _ => ("workspace/workspaceFolders", json!({})),
        };
        self.trace_line(&format!("send {method}"));
        send(
            out,
            &json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }),
        );
    }

    fn handle_notification(&self, out: &mut impl Write, method: &str, params: &Value) -> bool {
        match method {
            "textDocument/didOpen" | "textDocument/didChange" => {
                let document = &params["textDocument"];
                let uri = document.get("uri").cloned().unwrap_or(Value::Null);
                let version = document.get("version").and_then(Value::as_i64).unwrap_or(0);
                send(
                    out,
                    &json!({
                        "jsonrpc": "2.0",
                        "method": "textDocument/publishDiagnostics",
                        "params": {
                            "uri": uri,
                            "version": version,
                            "diagnostics": sample_diagnostics(&format!("fake error v{version}"))
                        }
                    }),
                );
            }
            "exit" => {
                self.trace_line("exit");
                if self.mode == "stubborn-exit" {
                    return false;
                }
                if let Some(marker) = &self.marker {
                    let _ = std::fs::write(marker, std::process::id().to_string());
                }
                return true;
            }
            _ => {}
        }
        false
    }
}
