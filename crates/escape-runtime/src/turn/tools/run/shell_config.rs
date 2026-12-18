use serde_json::Value;

use crate::runtime::Runtime;
use crate::turn::types::ResolvedTurn;

pub(in crate::turn) fn build_shell_run_config(
    runtime: &Runtime,
    turn: &ResolvedTurn,
) -> escape_tools::shell::ShellRunConfig {
    let mut shell_env = std::collections::BTreeMap::new();
    if let Some(environment) = turn
        .info
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("environment"))
        .and_then(Value::as_object)
    {
        for (key, value) in environment {
            if let Some(text) = value.as_str() {
                shell_env.insert(key.clone(), text.to_owned());
            }
        }
    }
    let merged = runtime.inner.config.config.merged();
    let sandbox_mode = merged
        .pointer("/tools/sandbox")
        .and_then(Value::as_str)
        .and_then(escape_tools::sandbox::ShellSandboxMode::from_config_str)
        .unwrap_or(escape_tools::sandbox::ShellSandboxMode::Off);
    let writable_paths: Vec<std::path::PathBuf> = merged
        .pointer("/tools/writable_paths")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(std::path::PathBuf::from)
                .collect()
        })
        .unwrap_or_default();
    let scrub_secrets = merged
        .pointer("/tools/scrub_secrets")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    escape_tools::shell::ShellRunConfig {
        env: shell_env,
        max_lines: turn.tool_output.max_lines,
        max_bytes: turn.tool_output.max_bytes,
        sandbox: sandbox_mode,
        writable_paths,
        scrub_secrets,
    }
}
