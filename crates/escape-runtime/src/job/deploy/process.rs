//! Bounded shell command execution for deploy hooks, recipes and health gates.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

/// Runs `command` via `sh -c` with a hard timeout and cancellation support.
pub(super) async fn run_shell(
    command: &str,
    cwd: &Path,
    env: Option<&BTreeMap<String, String>>,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> Result<(), String> {
    if command.trim().is_empty() {
        return Err("empty command".to_owned());
    }
    if cancel.is_cancelled() {
        return Err("deploy cancelled".to_owned());
    }
    let mut cmd = tokio::process::Command::new("sh");
    cmd.arg("-c")
        .arg(command)
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(env) = env {
        cmd.envs(env);
    }
    let timeout_ms = timeout_ms.max(1);
    let deadline = tokio::time::sleep(Duration::from_millis(timeout_ms));
    tokio::pin!(deadline);
    let output = tokio::select! {
        biased;
        () = cancel.cancelled() => return Err("deploy cancelled".to_owned()),
        () = &mut deadline => return Err(format!("command timed out after {timeout_ms} ms: `{}`", short(command))),
        result = cmd.output() => result.map_err(|error| format!("failed to run command `{}`: {error}", short(command)))?,
    };
    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    let code = output.status.code().unwrap_or(-1);
    if code != 0 {
        return Err(format!(
            "command `{}` exited with status {}{}",
            short(command),
            code,
            tail_suffix(&stderr)
                .or_else(|| tail_suffix(&stdout))
                .unwrap_or_default()
        ));
    }
    let _ = (stdout, stderr);
    Ok(())
}

fn short(command: &str) -> String {
    let trimmed = command.trim();
    if trimmed.chars().count() <= 80 {
        trimmed.to_owned()
    } else {
        let head: String = trimmed.chars().take(77).collect();
        format!("{head}...")
    }
}

fn tail_suffix(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    let tail: String = trimmed
        .chars()
        .rev()
        .take(300)
        .collect::<String>()
        .chars()
        .rev()
        .collect();
    Some(format!(": {tail}"))
}
