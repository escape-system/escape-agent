//! ACP MCP bridge descriptor persistence for the running server.

use std::path::{Path, PathBuf};

use escape_server::AppState;

use crate::paths::default_db_path;

/// Persists a private (`0600`) ACP MCP bridge descriptor pointing back at the
/// running `escape-agent serve` listener so `agy acp`'s spawned `escape-agent mcp`
/// helpers can invoke runtime orchestration tools (`subagent`, `roster`, etc.).
pub(crate) fn attach_acp_mcp_bridge(
    state: &AppState,
    antigravity_acp: &escape_antigravity::acp::AntigravityAcpManager,
) -> Option<PathBuf> {
    let port = state.port();
    if port == 0 {
        return None;
    }
    let state_dir = default_db_path().parent().map_or_else(
        || state.directory().to_path_buf(),
        std::path::Path::to_path_buf,
    );
    if let Err(error) = std::fs::create_dir_all(&state_dir) {
        tracing::warn!(%error, dir = %state_dir.display(), "create MCP bridge dir");
        return None;
    }
    let bridge_path = state_dir.join(format!("acp-mcp-bridge-{}.json", std::process::id()));
    let url = format!("http://127.0.0.1:{port}");
    let token = state.mcp_bridge_token().to_owned();
    let payload = serde_json::json!({
        "url": url,
        "token": token,
    });
    let Ok(bytes) = serde_json::to_vec(&payload) else {
        return None;
    };
    if let Err(error) = write_private_file(&bridge_path, &bytes) {
        tracing::warn!(%error, path = %bridge_path.display(), "write ACP MCP bridge file");
        return None;
    }
    let target = escape_antigravity::acp::AcpMcpBridgeTarget {
        bridge_file: Some(bridge_path.clone()),
        server_url: Some(url),
        bearer_token: Some(token),
    };
    state.external_agents().set_mcp_bridge_all(Some(&target));
    antigravity_acp.set_mcp_bridge(target);
    Some(bridge_path)
}

fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| std::path::Path::new("."));
    let tmp_name = format!(
        ".{}.{}.tmp",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("mcp-bridge"),
        std::process::id()
    );
    let tmp_path = parent.join(tmp_name);
    let _ = std::fs::remove_file(&tmp_path);

    let write_res: std::io::Result<()> = {
        #[cfg(unix)]
        {
            use std::io::Write as _;
            use std::os::unix::fs::OpenOptionsExt;
            let mut file = std::fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&tmp_path)?;
            file.write_all(bytes)?;
            file.sync_all()?;
            Ok(())
        }
        #[cfg(not(unix))]
        {
            std::fs::write(&tmp_path, bytes)
        }
    };
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = replace_file(&tmp_path, path) {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(err);
    }
    Ok(())
}

/// Move `tmp` over `dst`; Windows `rename` fails when `dst` already exists.
fn replace_file(tmp: &Path, dst: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    if dst.exists() {
        let _ = std::fs::remove_file(dst);
    }
    std::fs::rename(tmp, dst)
}

#[cfg(test)]
mod tests {
    use super::write_private_file;

    #[test]
    fn write_private_file_replaces_existing_bridge_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("acp-mcp-bridge.json");
        write_private_file(&path, b"{\"token\":\"old\"}").expect("first write");
        write_private_file(&path, b"{\"token\":\"new\"}").expect("overwrite");
        assert_eq!(
            std::fs::read_to_string(&path).expect("read"),
            "{\"token\":\"new\"}"
        );
    }
}
