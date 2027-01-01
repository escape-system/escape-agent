
fn is_plugin_loaded(plugin_dir: &Path, enabled_pref: Option<bool>) -> bool {
    if enabled_pref == Some(false) {
        return false;
    }
    for segments in ANTIGRAVITY_PLUGIN_MANIFEST_PATHS {
        let mut path = plugin_dir.to_path_buf();
        for seg in *segments {
            path.push(seg);
        }
        let Ok(raw) = std::fs::read_to_string(&path) else {
            continue;
        };
        let stripped = raw.strip_prefix('\u{feff}').unwrap_or(&raw);
        let Ok(manifest) = serde_json::from_str::<Value>(stripped) else {
            return false;
        };
        let disabled = manifest.get("disabled").and_then(Value::as_bool) == Some(true);
        return !disabled || enabled_pref == Some(true);
    }
    false
}

/// Polls Antigravity's local language-server Connect endpoint until every profile MCP
/// server reaches a terminal status (`READY`, `ERROR`, `DISABLED_BY_ADMIN`) or `timeout` elapses.
pub async fn wait_for_profile_mcp_servers(profile_dir: &Path, log_file: &Path, timeout: Duration) {
    let names = read_profile_mcp_names(profile_dir);
    if names.is_empty() {
        return;
    }
    let Ok(client) = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(2))
        .build()
    else {
        return;
    };
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let log_path = log_file.to_path_buf();
        let port = tokio::task::spawn_blocking(move || parse_language_server_port(&log_path))
            .await
            .ok()
            .flatten();
        if let Some(port) = port {
            let url = format!(
                "http://127.0.0.1:{port}/exa.language_server_pb.LanguageServerService/GetMcpServerStates"
            );
            if let Ok(resp) = client
                .post(&url)
                .header("Connect-Protocol-Version", "1")
                .header("Content-Type", "application/json")
                .body("{}")
                .send()
                .await
                && resp.status().is_success()
                && let Ok(body) = resp.json::<Value>().await
            {
                let ready_set: BTreeSet<String> = body
                    .get("states")
                    .and_then(Value::as_array)
                    .map(|states| {
                        states
                            .iter()
                            .filter_map(|entry| {
                                let status = entry.get("status").and_then(Value::as_str)?;
                                if !MCP_SERVER_READY_STATUSES.contains(&status) {
                                    return None;
                                }
                                entry
                                    .pointer("/spec/serverName")
                                    .and_then(Value::as_str)
                                    .map(ToOwned::to_owned)
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if names.iter().all(|name| ready_set.contains(name)) {
                    return;
                }
            }
        }
        if tokio::time::Instant::now() >= deadline {
            return;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

const LOG_TAIL_MAX_BYTES: u64 = 64 * 1024;

/// Parses `Language server listening on random port at <N> for HTTP` from the
/// trailing 64 KiB of the runtime log file.
#[must_use]
pub fn parse_language_server_port(log_file: &Path) -> Option<u16> {
    use std::io::{Read, Seek, SeekFrom};

    let mut file = std::fs::File::open(log_file).ok()?;
    let len = file.metadata().ok()?.len();
    let start = len.saturating_sub(LOG_TAIL_MAX_BYTES);
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = Vec::with_capacity(usize::try_from(len - start).unwrap_or(0));
    file.read_to_end(&mut buf).ok()?;
    let content = String::from_utf8_lossy(&buf);
    for line in content.lines().rev() {
        if let Some(rest) = line
            .split("Language server listening on random port at ")
            .nth(1)
            && let Some(port_str) = rest.split_whitespace().next()
            && let Ok(port) = port_str.parse::<u16>()
            && port >= 1
        {
            return Some(port);
        }
    }
    None
}

/// Filters out explicit `mcpServers` entries whose names already live in the profile config
/// (otherwise `agy` creates duplicates suffixed with `_<hash>`).
#[must_use]
pub fn filter_duplicate_mcp_servers(
    servers: Vec<Value>,
    profile_names: &BTreeSet<String>,
) -> Vec<Value> {
    if profile_names.is_empty() {
        return servers;
    }
    servers
        .into_iter()
        .filter(|server| {
            server
                .get("name")
                .and_then(Value::as_str)
                .is_none_or(|name| !profile_names.contains(name))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// Copy-based strategy mirroring the Windows fallback (`manages_copies == true`)
    /// so copy creation/refresh/removal can be tested on every host.
    struct CopyOps;

    impl LinkOps for CopyOps {
        fn create_file(&self, target: &Path, link: &Path) -> io::Result<()> {
            std::fs::copy(target, link).map(|_| ())
        }

        fn create_dir(&self, target: &Path, link: &Path) -> io::Result<()> {
            copy_tree_force(target, link)
        }

        fn manages_copies(&self) -> bool {
            true
        }
    }

    #[test]
    fn copied_entries_are_created_refreshed_and_removed() {
        let dir = tempdir().expect("tempdir");
        let target_dir = dir.path().join("user-skills");
        let target_file = dir.path().join("mcp_config.json");
        std::fs::create_dir_all(target_dir.join("nested")).expect("mkdir");
        std::fs::write(target_dir.join("a.txt"), b"one").expect("write");
        std::fs::write(target_dir.join("nested/b.txt"), b"two").expect("write");
        std::fs::write(&target_file, b"{\"mcpServers\":{}}").expect("write");

        let link_dir = dir.path().join("profile/config/skills");
        let link_file = dir.path().join("profile/config/mcp_config.json");
        sync_link_with(&link_dir, &target_dir, true, &CopyOps);
        sync_link_with(&link_file, &target_file, false, &CopyOps);
        assert_eq!(std::fs::read(link_dir.join("a.txt")).expect("read"), b"one");
        assert_eq!(
            std::fs::read(link_dir.join("nested/b.txt")).expect("read"),
            b"two"
        );
        assert_eq!(
            std::fs::read(&link_file).expect("read"),
            b"{\"mcpServers\":{}}"
        );

        // Up-to-date copies are kept unchanged.
        sync_link_with(&link_dir, &target_dir, true, &CopyOps);
        sync_link_with(&link_file, &target_file, false, &CopyOps);
        assert!(link_dir.join("a.txt").exists());

        // Mutating the targets refreshes stale copies in place.
        std::fs::write(target_dir.join("a.txt"), b"updated").expect("write");
        std::fs::remove_file(target_dir.join("nested/b.txt")).expect("remove");
        std::fs::write(target_dir.join("c.txt"), b"new").expect("write");
        std::fs::write(&target_file, b"{\"mcpServers\":{\"docs\":{}}}").expect("write");
        sync_link_with(&link_dir, &target_dir, true, &CopyOps);
        sync_link_with(&link_file, &target_file, false, &CopyOps);
        assert_eq!(
            std::fs::read(link_dir.join("a.txt")).expect("read"),
            b"updated"
        );
        assert!(!link_dir.join("nested/b.txt").exists());
        assert_eq!(std::fs::read(link_dir.join("c.txt")).expect("read"), b"new");
        assert_eq!(
            std::fs::read(&link_file).expect("read"),
            b"{\"mcpServers\":{\"docs\":{}}}"
        );

        // Removing the targets removes the managed copies.
        std::fs::remove_file(&target_file).expect("remove target file");
        std::fs::remove_dir_all(&target_dir).expect("remove target dir");
        sync_link_with(&link_dir, &target_dir, true, &CopyOps);
        sync_link_with(&link_file, &target_file, false, &CopyOps);
        assert!(!link_dir.exists());
        assert!(!link_file.exists());
    }

    #[cfg(unix)]
    #[test]
    fn unix_symlinks_are_created_and_replaced_when_target_changes() {
        let dir = tempdir().expect("tempdir");
        let target_a = dir.path().join("a.txt");
        let target_b = dir.path().join("b.txt");
        std::fs::write(&target_a, b"a").expect("write");
        std::fs::write(&target_b, b"b").expect("write");
        let link = dir.path().join("profile/AGENTS.md");
        sync_link_with(&link, &target_a, false, &PlatformLinkOps);
        assert_eq!(std::fs::read_link(&link).expect("link"), target_a);
        sync_link(&link, &target_b, false);
        assert_eq!(
            std::fs::read_link(&link)
                .expect("link")
                .canonicalize()
                .expect("canonical link"),
            target_b.canonicalize().expect("canonical target")
        );
        // Target removed -> dangling symlink removed.
        std::fs::remove_file(&target_b).expect("remove");
        sync_link(&link, &target_b, false);
        assert!(std::fs::symlink_metadata(&link).is_err());

        // Directory symlinks are created too.
        let dir_target = dir.path().join("skills");
        std::fs::create_dir_all(&dir_target).expect("mkdir");
        std::fs::write(dir_target.join("s.md"), b"skill").expect("write");
        let dir_link = dir.path().join("profile/config/skills");
        sync_link(&dir_link, &dir_target, true);
        assert_eq!(
            std::fs::read(dir_link.join("s.md")).expect("read"),
            b"skill"
        );
        assert_eq!(std::fs::read_link(&dir_link).expect("link"), dir_target);
    }

    #[cfg(unix)]
    #[test]
    fn existing_real_file_with_content_is_preserved_on_unix() {
        let dir = tempdir().expect("tempdir");
        let target = dir.path().join("target.md");
        std::fs::write(&target, b"target content").expect("write target");
        let link = dir.path().join("profile/AGENTS.md");
        std::fs::create_dir_all(link.parent().expect("parent")).expect("mkdir");
        std::fs::write(&link, b"preexisting local content").expect("write link");
        sync_link(&link, &target, false);
        assert_eq!(
            std::fs::read(&link).expect("read link"),
            b"preexisting local content"
        );
        assert!(
            !std::fs::symlink_metadata(&link)
                .expect("meta")
                .file_type()
                .is_symlink()
        );
    }
}
