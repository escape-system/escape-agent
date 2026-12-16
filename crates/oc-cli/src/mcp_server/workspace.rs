//! Workspace confinement helpers shared by the MCP server: lexical path
//! normalization and canonical-ancestor resolution used to reject escapes.

use std::path::{Component, Path, PathBuf};

use serde_json::{Map, Value};

use super::server::OpencodeMcpServer;

impl OpencodeMcpServer {
    pub(super) fn validate_workspace_args(
        &self,
        tool: &str,
        args: &Map<String, Value>,
    ) -> Result<(), String> {
        for field in ["path", "workdir"] {
            if let Some(raw) = args.get(field).and_then(Value::as_str)
                && !raw.trim().is_empty()
            {
                self.ensure_inside_workspace(raw, tool, field)?;
            }
        }
        if tool == "patch"
            && let Some(patch_text) = args.get("patchText").and_then(Value::as_str)
        {
            for line in patch_text.lines() {
                for prefix in [
                    "*** Update File: ",
                    "*** Add File: ",
                    "*** Delete File: ",
                    "*** Move to: ",
                ] {
                    if let Some(target) = line.strip_prefix(prefix) {
                        self.ensure_inside_workspace(target.trim(), tool, "patchText")?;
                    }
                }
            }
        }
        Ok(())
    }

    fn ensure_inside_workspace(&self, raw: &str, tool: &str, field: &str) -> Result<(), String> {
        let joined = if Path::new(raw).is_absolute() {
            PathBuf::from(raw)
        } else {
            self.workspace_root.join(raw)
        };
        let resolved = resolve_with_existing_ancestor(&joined);
        if resolved.starts_with(&self.workspace_canonical) {
            Ok(())
        } else {
            Err(format!(
                "Blocked by MCP workspace confinement: `{tool}` `{field}` path resolves outside workspace root `{}`.",
                self.workspace_canonical.display()
            ))
        }
    }
}

pub(super) fn lexical_normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn resolve_with_existing_ancestor(path: &Path) -> PathBuf {
    let normalized = lexical_normalize(path);
    let mut prefix = normalized.as_path();
    let mut tail: Vec<std::ffi::OsString> = Vec::new();
    while !prefix.exists() {
        let Some(name) = prefix.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = prefix.parent() else {
            break;
        };
        prefix = parent;
    }
    let mut resolved = std::fs::canonicalize(prefix).unwrap_or_else(|_| prefix.to_path_buf());
    for component in tail.into_iter().rev() {
        resolved.push(component);
    }
    resolved
}
