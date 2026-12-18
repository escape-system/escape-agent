use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use escape_lsp::{LspConfig, LspSupervisor, LspToolInput, SupervisorOptions};
use serde_json::json;

pub(super) const FAKE_LSP: &str = env!("CARGO_BIN_EXE_fake-lsp");

pub(super) struct Fixture {
    _directory: tempfile::TempDir,
    pub(super) root: PathBuf,
    pub(super) trace: PathBuf,
    pub(super) marker: PathBuf,
    pub(super) file: PathBuf,
    mode: &'static str,
}

impl Fixture {
    pub(super) fn new(mode: &'static str) -> Self {
        let directory = tempfile::tempdir().expect("temp dir");
        let root = std::fs::canonicalize(directory.path()).expect("canonical root");
        let file = root.join("sample.fake");
        std::fs::write(&file, "fn fake_symbol() {}\nlet other = 1;\n").expect("write fixture");
        let trace = root.join("fake-trace.log");
        let marker = root.join("fake-exit.marker");
        Self {
            _directory: directory,
            root,
            trace,
            marker,
            file,
            mode,
        }
    }

    pub(super) fn options() -> SupervisorOptions {
        SupervisorOptions {
            max_servers: 4,
            slot_budget: 6,
            init_timeout: Duration::from_secs(5),
            idle_ttl: Duration::from_secs(600),
            sweep_interval: Duration::from_secs(60),
            backoff: [
                Duration::from_millis(120),
                Duration::from_millis(240),
                Duration::from_millis(480),
            ],
            request_timeout: Duration::from_secs(5),
            diagnostics_wait: Duration::from_secs(3),
            start_sweeper: false,
        }
    }

    pub(super) fn config(&self) -> LspConfig {
        LspConfig::from_config(&json!({
            "lsp": {
                "servers": {
                    "fake": {
                        "command": [FAKE_LSP],
                        "extensions": [".fake"],
                        "env": {
                            "FAKE_LSP_MODE": self.mode,
                            "FAKE_LSP_TRACE": self.trace.to_string_lossy(),
                            "FAKE_LSP_EXIT_MARKER": self.marker.to_string_lossy()
                        },
                        "initialization": { "fake": { "enabled": true } }
                    }
                }
            },
            "lsp_install": false
        }))
    }

    pub(super) fn supervisor(&self) -> LspSupervisor {
        LspSupervisor::with_options(self.config(), &self.root, Self::options())
    }

    pub(super) fn trace(&self) -> String {
        std::fs::read_to_string(&self.trace).unwrap_or_default()
    }

    pub(super) async fn wait_trace(&self, needle: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let text = self.trace();
            if text.contains(needle) {
                return text;
            }
            assert!(
                Instant::now() < deadline,
                "trace did not contain {needle:?}; trace:\n{text}"
            );
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }
}

pub(super) fn tool_input(operation: &str, file: &Path) -> LspToolInput {
    LspToolInput::from_value(json!({
        "operation": operation,
        "filePath": file.to_string_lossy(),
        "line": 1,
        "character": 1
    }))
    .expect("tool input")
}
