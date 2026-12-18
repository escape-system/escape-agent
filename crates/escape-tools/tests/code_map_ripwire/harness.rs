use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use escape_tools::ToolContext;

const CHILD_HARNESS: &str = "code_map_ripwire_child_harness";
pub(crate) const RESULT_MARKER: &str = "CM_RIPWIRE_RESULT:";

pub(crate) fn ctx(dir: &Path) -> ToolContext {
    ToolContext {
        session_id: "ses_test".to_string(),
        directory: dir.to_path_buf(),
        cwd: dir.to_path_buf(),
        cancel: None,
        whole_read: false,
    }
}

/// Write an executable shell script and return its path.
pub(crate) fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, body).unwrap();
    let mut perms = fs::metadata(&path).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&path, perms).unwrap();
    path
}

pub(crate) fn seed_source(dir: &Path) {
    fs::write(
        dir.join("server.rs"),
        r#"
pub struct HttpServer { port: u16 }

impl HttpServer {
    pub async fn start(&self) { println!("listening"); }
}

fn internal_worker() { println!("work"); }
"#,
    )
    .unwrap();
}

pub(crate) struct ChildOutcome {
    pub(crate) ok: bool,
    pub(crate) output: String,
    pub(crate) metadata: Value,
    pub(crate) error: Option<String>,
}

/// Run the child harness with a controlled environment and parse its result.
///
/// `query` travels as an env value (not argv) so a task containing spaces
/// stays a single argument, exactly like the tool accepts it.
pub(crate) fn run_child(
    env: &[(&str, Option<&Path>)],
    query: Option<&str>,
    timeout_ms: Option<&str>,
) -> ChildOutcome {
    let exe = std::env::current_exe().unwrap();
    let mut command = Command::new(exe);
    // libtest: one exact test, no capture so the marker reaches stdout.
    command
        .arg(CHILD_HARNESS)
        .arg("--exact")
        .arg("--nocapture")
        .arg("--test-threads=1");
    match query {
        Some(query) => {
            command.env("CM_QUERY", query);
        }
        None => {
            command.env_remove("CM_QUERY");
        }
    }
    for (key, value) in env {
        match value {
            Some(value) => {
                command.env(key, value);
            }
            None => {
                command.env_remove(key);
            }
        }
    }
    if let Some(timeout_ms) = timeout_ms {
        command.env("ESCAPE_RIPWIRE_TIMEOUT_MS", timeout_ms);
    } else {
        command.env_remove("ESCAPE_RIPWIRE_TIMEOUT_MS");
    }

    let output = command.output().expect("child test binary runs");
    assert!(
        output.status.success(),
        "child harness failed: status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = extract_marker(&stdout)
        .unwrap_or_else(|| panic!("child harness emitted no marker line; stdout was:\n{stdout}"));
    let value: Value = serde_json::from_str(line).expect("marker line is JSON");
    ChildOutcome {
        ok: value["ok"].as_bool().expect("ok is a bool"),
        output: value["output"].as_str().unwrap_or_default().to_string(),
        metadata: value["metadata"].clone(),
        error: value["error"].as_str().map(ToString::to_string),
    }
}

pub(crate) fn run_child_scenario(env: &[(&str, Option<&Path>)]) -> ChildOutcome {
    run_child(env, None, None)
}

/// libtest writes `test <name> ... ` before captured output on the same line,
/// so the marker is located by substring rather than line prefix.
fn extract_marker(stdout: &str) -> Option<&str> {
    for line in stdout.lines() {
        if let Some(index) = line.find(RESULT_MARKER) {
            let rest = &line[index + RESULT_MARKER.len()..];
            // The payload is the JSON object up to the last closing brace; a
            // trailing `ok` for the test result may follow on its own line.
            let end = rest.rfind('}')?;
            return Some(&rest[..=end]);
        }
    }
    None
}

pub(crate) fn format_payload(
    res: Result<escape_tools::ToolResult, escape_tools::ToolError>,
) -> Value {
    match res {
        Ok(result) => json!({
            "ok": true,
            "output": result.output.unwrap_or_default(),
            "metadata": result.metadata.unwrap_or(Value::Null),
            "error": Value::Null,
        }),
        Err(error) => json!({
            "ok": false,
            "output": "",
            "metadata": error.metadata.unwrap_or(Value::Null),
            "error": error.message,
        }),
    }
}
