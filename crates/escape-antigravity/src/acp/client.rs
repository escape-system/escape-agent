//! Client-side handler: how the client answers requests the agent makes.
//!
//! [`AutoApproveClient`] is the permissive policy used with a sandboxed or
//! trusted workspace: it allows tool calls and reads files inside the session
//! root set. [`DenyAllClient`] is the fail-closed default: it rejects every
//! permission request and refuses file access. A UI plugs in its own
//! implementation for interactive approval.

use std::path::{Component, Path, PathBuf};

use async_trait::async_trait;

use super::error::{AcpError, Result};
use super::protocol::{RequestPermissionOutcome, RequestPermissionParams, RequestPermissionResult};

/// Maximum file size served via `fs/read_text_file` (8 MiB, matching T3 Code).
pub const CLIENT_FILE_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// Handles agent-initiated requests during a session.
#[async_trait]
pub trait AcpClientHandler: Send + Sync + std::fmt::Debug {
    /// Decides `session/request_permission`.
    async fn request_permission(
        &self,
        params: RequestPermissionParams,
    ) -> Result<RequestPermissionResult>;

    /// Decides `elicitation/create` forms (such as `agy`'s `ask_question`).
    async fn elicit(&self, _params: serde_json::Value) -> Result<serde_json::Value> {
        Ok(serde_json::json!({ "action": "cancel" }))
    }

    /// Session-scoped variant of [`Self::elicit`] called when the incoming
    /// JSON-RPC payload includes `sessionId`.
    async fn elicit_for_session(
        &self,
        _session_id: Option<&str>,
        params: serde_json::Value,
    ) -> Result<serde_json::Value> {
        self.elicit(params).await
    }

    /// Serves `fs/read_text_file` when the client advertised it.
    async fn read_text_file(
        &self,
        path: &str,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String>;

    /// Session-scoped variant of [`Self::read_text_file`] called when the
    /// incoming JSON-RPC payload includes `sessionId`.
    async fn read_text_file_for_session(
        &self,
        _session_id: Option<&str>,
        path: &str,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String> {
        self.read_text_file(path, line, limit).await
    }

    /// Serves `fs/write_text_file` when the client advertised it.
    async fn write_text_file(&self, path: &str, content: &str) -> Result<()>;

    /// Handles a notification without a typed handler (`/usage`, `/`-commands).
    async fn notification(&self, method: &str, params: serde_json::Value) {
        tracing::debug!(method, params = %params, "unhandled ACP notification");
    }

    /// Reports a protocol or transport-level problem that is not fatal.
    fn on_error(&self, message: &str) {
        tracing::warn!(detail = %message, "ACP client error");
    }
}

/// Resolves `path` against the allowed roots and fails closed on escape or symlinks
/// pointing outside those roots.
///
/// Canonicalizes the deepest existing ancestor (refusing dangling or unreadable
/// symlinks), then checks containment against canonicalized allowed roots.
pub fn confine_path(roots: &[PathBuf], path: &str) -> Result<PathBuf> {
    confine_path_with_cwd(roots, None, path)
}

/// Same as [`confine_path`], resolving relative paths against `cwd` when supplied.
pub fn confine_path_with_cwd(roots: &[PathBuf], cwd: Option<&Path>, path: &str) -> Result<PathBuf> {
    let raw = PathBuf::from(path);
    let requested = if raw.is_absolute() {
        raw
    } else if let Some(base) = cwd {
        base.join(raw)
    } else {
        return Err(AcpError::InvalidParams(format!(
            "ACP file path must be absolute: {path}"
        )));
    };
    let lexically_clean = normalize(&requested);
    let real = canonicalize_deepest_existing(&lexically_clean, path)?;
    for root in roots {
        let normalized_root = normalize(root);
        let root_str = normalized_root.display().to_string();
        let Ok(canonical_root) = canonicalize_deepest_existing(&normalized_root, &root_str) else {
            tracing::debug!(root = %root_str, "skipping unverifiable ACP confinement root");
            continue;
        };
        if real == canonical_root || real.starts_with(&canonical_root) {
            return Ok(real);
        }
    }
    Err(AcpError::InvalidParams(format!(
        "ACP file path escapes the session root set: {path}"
    )))
}

fn canonicalize_deepest_existing(clean: &Path, original: &str) -> Result<PathBuf> {
    let mut candidate = clean.to_path_buf();
    let mut missing_suffix: Vec<std::ffi::OsString> = Vec::new();
    loop {
        if let Ok(mut canonical) = std::fs::canonicalize(&candidate) {
            for segment in missing_suffix.into_iter().rev() {
                canonical.push(segment);
            }
            return Ok(canonical);
        }
        // Only walk upward for truly missing paths (`NotFound` on symlink_metadata);
        // dangling symlinks or permission errors must fail closed immediately.
        match std::fs::symlink_metadata(&candidate) {
            Ok(_) => {
                return Err(AcpError::InvalidParams(format!(
                    "ACP file path contains an unreadable or dangling link: {original}"
                )));
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => {
                return Err(AcpError::InvalidParams(format!(
                    "ACP file path cannot be verified: {original}"
                )));
            }
        }
        let Some(file_name) = candidate.file_name().map(ToOwned::to_owned) else {
            return Err(AcpError::InvalidParams(format!(
                "ACP file path escapes the session root set: {original}"
            )));
        };
        let Some(parent) = candidate.parent().map(ToOwned::to_owned) else {
            return Err(AcpError::InvalidParams(format!(
                "ACP file path escapes the session root set: {original}"
            )));
        };
        missing_suffix.push(file_name);
        candidate = parent;
    }
}

/// Reads a confined regular UTF-8 text file up to [`CLIENT_FILE_MAX_BYTES`].
pub async fn read_confined_text_file(
    roots: &[PathBuf],
    cwd: Option<&Path>,
    path: &str,
    line: Option<u32>,
    limit: Option<u32>,
) -> Result<String> {
    let roots_owned = roots.to_vec();
    let cwd_owned = cwd.map(Path::to_path_buf);
    let path_owned = path.to_owned();
    let resolved = tokio::task::spawn_blocking(move || {
        confine_path_with_cwd(&roots_owned, cwd_owned.as_deref(), &path_owned)
    })
    .await
    .map_err(|error| AcpError::Transport(format!("path confinement task failed: {error}")))??;
    let meta = tokio::fs::metadata(&resolved).await?;
    if !meta.is_file() || meta.len() > CLIENT_FILE_MAX_BYTES {
        return Err(AcpError::InvalidParams(format!(
            "ACP file is not a regular text file under {CLIENT_FILE_MAX_BYTES} bytes: {path}"
        )));
    }
    let bytes = tokio::fs::read(&resolved).await?;
    let text = String::from_utf8(bytes).map_err(|_| {
        AcpError::InvalidParams(format!("ACP file is not valid UTF-8 text: {path}"))
    })?;
    Ok(slice_lines(&text, line, limit))
}

fn normalize(path: &Path) -> PathBuf {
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

/// Fail-closed policy: rejects permissions and refuses file access.
#[derive(Debug, Default, Clone, Copy)]
pub struct DenyAllClient;

#[async_trait]
impl AcpClientHandler for DenyAllClient {
    async fn request_permission(
        &self,
        params: RequestPermissionParams,
    ) -> Result<RequestPermissionResult> {
        Ok(RequestPermissionResult {
            outcome: params.reject_outcome(),
        })
    }

    async fn read_text_file(
        &self,
        _path: &str,
        _line: Option<u32>,
        _limit: Option<u32>,
    ) -> Result<String> {
        Err(AcpError::Unsupported("fs/read_text_file"))
    }

    async fn write_text_file(&self, _path: &str, _content: &str) -> Result<()> {
        Err(AcpError::Unsupported("fs/write_text_file"))
    }
}

/// Allows every permission request and confines file access to the roots.
#[derive(Debug, Clone)]
pub struct AutoApproveClient {
    roots: Vec<PathBuf>,
}

impl AutoApproveClient {
    /// Creates a handler confined to `roots`.
    #[must_use]
    pub fn new(roots: Vec<PathBuf>) -> Self {
        Self { roots }
    }
}

#[async_trait]
impl AcpClientHandler for AutoApproveClient {
    async fn request_permission(
        &self,
        params: RequestPermissionParams,
    ) -> Result<RequestPermissionResult> {
        let outcome = match params.allow_option() {
            Some(option) => RequestPermissionOutcome::Selected {
                option_id: option.option_id.clone(),
            },
            None => params.reject_outcome(),
        };
        Ok(RequestPermissionResult { outcome })
    }

    async fn read_text_file(
        &self,
        path: &str,
        line: Option<u32>,
        limit: Option<u32>,
    ) -> Result<String> {
        read_confined_text_file(&self.roots, None, path, line, limit).await
    }

    async fn write_text_file(&self, path: &str, content: &str) -> Result<()> {
        let path = confine_path(&self.roots, path)?;
        tokio::fs::write(path, content).await?;
        Ok(())
    }
}

/// Applies 1-based `line`/`limit` windowing like the ACP file-system methods.
#[must_use]
pub fn slice_lines(text: &str, line: Option<u32>, limit: Option<u32>) -> String {
    let start = line.unwrap_or(1).max(1) as usize - 1;
    let take = limit.map_or(usize::MAX, |limit| limit as usize);
    text.lines()
        .skip(start)
        .take(take)
        .collect::<Vec<_>>()
        .join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confines_paths_to_roots() {
        let dir = tempfile::tempdir().expect("tempdir");
        let root = dir.path();
        let canonical_root = std::fs::canonicalize(root).expect("canonical root");
        std::fs::create_dir_all(root.join("src")).expect("mkdir src");
        let inside = root.join("src").join("main.rs");
        let roots = vec![root.to_path_buf()];
        assert_eq!(
            confine_path(&roots, inside.to_str().expect("utf8")).expect("inside"),
            canonical_root.join("src").join("main.rs")
        );
        assert!(
            confine_path(
                &roots,
                root.join("..").join("secret").to_str().expect("utf8")
            )
            .is_err()
        );
        let outside_dir = tempfile::tempdir().expect("outside");
        let outside = outside_dir.path().join("passwd");
        assert!(confine_path(&roots, outside.to_str().expect("utf8")).is_err());
        assert!(confine_path(&roots, "relative/path").is_err());
    }

    #[test]
    fn slices_line_windows() {
        let text = "a\nb\nc\nd";
        assert_eq!(slice_lines(text, Some(2), Some(2)), "b\nc");
        assert_eq!(slice_lines(text, None, None), text);
        assert_eq!(slice_lines(text, Some(10), None), "");
    }

    #[tokio::test]
    async fn deny_all_rejects_permissions() {
        let handler = DenyAllClient;
        let params = RequestPermissionParams {
            session_id: "s".to_owned(),
            tool_call: super::super::protocol::ToolCallUpdate {
                tool_call_id: "call".to_owned(),
                title: None,
                name: None,
                kind: None,
                status: None,
                content: None,
                locations: None,
                raw_input: None,
                raw_output: None,
                meta: None,
            },
            meta: None,
            options: vec![super::super::protocol::PermissionOption {
                option_id: "allow".to_owned(),
                name: "Allow".to_owned(),
                kind: "allow_once".to_owned(),
                meta: None,
            }],
        };
        let result = handler.request_permission(params).await.expect("result");
        assert_eq!(result.outcome, RequestPermissionOutcome::Cancelled);
    }

    #[tokio::test]
    async fn auto_approve_round_trips_an_in_root_file() {
        let dir = tempfile::tempdir().expect("tempdir");
        let roots = vec![dir.path().to_path_buf()];
        let handler = AutoApproveClient::new(roots);
        let path = dir.path().join("note.txt");
        handler
            .write_text_file(path.to_str().expect("utf8"), "one\ntwo")
            .await
            .expect("write");
        let text = handler
            .read_text_file(path.to_str().expect("utf8"), Some(2), Some(1))
            .await
            .expect("read");
        assert_eq!(text, "two");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn symlink_escaping_root_and_dangling_links_are_rejected() {
        let root_dir = tempfile::tempdir().expect("root");
        let outside_dir = tempfile::tempdir().expect("outside");
        let secret = outside_dir.path().join("secret.txt");
        tokio::fs::write(&secret, "top-secret")
            .await
            .expect("write");

        let link = root_dir.path().join("escape");
        std::os::unix::fs::symlink(outside_dir.path(), &link).expect("symlink");
        let dangling = root_dir.path().join("dangling");
        std::os::unix::fs::symlink(outside_dir.path().join("missing"), &dangling)
            .expect("dangling");

        let roots = vec![root_dir.path().to_path_buf()];
        assert!(confine_path(&roots, link.join("secret.txt").to_str().unwrap()).is_err());
        assert!(confine_path(&roots, dangling.to_str().unwrap()).is_err());

        // Dangling root itself must fail closed instead of falling back to lexical comparison.
        let dangling_roots = vec![dangling];
        assert!(
            confine_path(
                &dangling_roots,
                root_dir
                    .path()
                    .join("dangling")
                    .join("child.txt")
                    .to_str()
                    .unwrap()
            )
            .is_err()
        );
    }

    #[test]
    fn confines_paths_under_not_yet_created_root() {
        let parent = tempfile::tempdir().expect("tempdir");
        let missing_root = parent.path().join("future-ws");
        let canonical_parent = std::fs::canonicalize(parent.path()).expect("canonical parent");
        let inside = missing_root.join("src/lib.rs");
        let roots = vec![missing_root];
        assert_eq!(
            confine_path(&roots, inside.to_str().expect("utf8")).expect("inside future root"),
            canonical_parent.join("future-ws/src/lib.rs")
        );
    }
}
