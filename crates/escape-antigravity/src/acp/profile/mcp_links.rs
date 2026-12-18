use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::Duration;

use serde_json::Value;

const MCP_SERVER_READY_STATUSES: &[&str] = &[
    "MCP_SERVER_STATUS_READY",
    "MCP_SERVER_STATUS_ERROR",
    "MCP_SERVER_STATUS_DISABLED_BY_ADMIN",
];
const ANTIGRAVITY_PLUGIN_MANIFEST_PATHS: &[&[&str]] = &[
    &[".antigravity-plugin", "plugin.json"],
    &["plugin.json"],
    &[".claude-plugin", "plugin.json"],
    &[".gemini-plugin", "plugin.json"],
];

pub(super) fn link_user_gemini_config(profile_dir: &Path, user_home: &Path) {
    let user_gemini = user_home.join(".gemini");
    let dir_links = [
        (
            profile_dir.join("config").join("skills"),
            user_gemini.join("config").join("skills"),
        ),
        (
            profile_dir.join("antigravity-cli").join("skills"),
            user_gemini.join("antigravity-cli").join("skills"),
        ),
    ];
    let file_links = [
        (profile_dir.join("AGENTS.md"), user_gemini.join("AGENTS.md")),
        (profile_dir.join("GEMINI.md"), user_gemini.join("GEMINI.md")),
        (
            profile_dir.join("config").join("skills.json"),
            user_gemini.join("config").join("skills.json"),
        ),
        (
            profile_dir.join("config").join("mcp_config.json"),
            user_gemini.join("config").join("mcp_config.json"),
        ),
    ];

    for (link, target) in dir_links {
        sync_link(&link, &target, true);
    }
    for (link, target) in file_links {
        sync_link(&link, &target, false);
    }
}

fn sync_link(link: &Path, target: &Path, is_dir: bool) {
    if !target.exists() {
        if let Ok(meta) = std::fs::symlink_metadata(link)
            && meta.file_type().is_symlink()
        {
            let _ = std::fs::remove_file(link);
        }
        return;
    }
    if let Ok(existing_target) = std::fs::read_link(link) {
        let resolved = link
            .parent()
            .map_or(existing_target.clone(), |p| p.join(&existing_target));
        if resolved == target {
            return;
        }
        let _ = std::fs::remove_file(link);
    } else if let Ok(meta) = std::fs::symlink_metadata(link) {
        if meta.is_file() && meta.len() == 0 {
            let _ = std::fs::remove_file(link);
        } else if meta.is_dir() {
            if std::fs::remove_dir(link).is_err() {
                return;
            }
        } else if cfg!(windows) && !is_dir && meta.is_file() {
            let unchanged = std::fs::read(target)
                .ok()
                .zip(std::fs::read(link).ok())
                .is_some_and(|(a, b)| a == b);
            if unchanged {
                return;
            }
            let _ = std::fs::remove_file(link);
        } else {
            return;
        }
    }

    if let Some(parent) = link.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    #[cfg(unix)]
    {
        let _ = is_dir;
        if let Err(error) = std::os::unix::fs::symlink(target, link) {
            tracing::warn!(
                link = %link.display(),
                target = %target.display(),
                %error,
                "could not link Antigravity user config"
            );
        }
    }
    #[cfg(windows)]
    {
        let res = if is_dir {
            std::os::windows::fs::symlink_dir(target, link)
        } else {
            std::fs::copy(target, link).map(|_| ())
        };
        if let Err(error) = res {
            tracing::warn!(
                link = %link.display(),
                target = %target.display(),
                %error,
                "could not sync Antigravity user config"
            );
        }
    }
}

/// Reads MCP server names already enabled in the isolated profile (`mcp_config.json` and plugins),
/// matching `GetMcpServerStates` naming (`<name>` or `<plugin>_<name>`) so duplicate injections
/// can be filtered out (`<name>_<hash>`).
#[must_use]
pub fn read_profile_mcp_names(profile_dir: &Path) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    let config_dir = profile_dir.join("config");
    names.extend(read_enabled_mcp_file(&config_dir.join("mcp_config.json")));

    let plugins_dir = config_dir.join("plugins");
    let Ok(entries) = std::fs::read_dir(&plugins_dir) else {
        return names;
    };
    let plugin_prefs = read_plugin_preferences(&config_dir.join("config.json"));
    let mut plugin_names: Vec<String> = entries
        .filter_map(std::result::Result::ok)
        .filter_map(|e| e.file_name().to_str().map(ToOwned::to_owned))
        .collect();
    plugin_names.sort();
    for plugin in plugin_names {
        let pref = plugin_prefs.get(&plugin).copied();
        let entry_dir = plugins_dir.join(&plugin);
        if !is_plugin_loaded(&entry_dir, pref) {
            continue;
        }
        for srv in read_enabled_mcp_file(&entry_dir.join("mcp_config.json")) {
            names.insert(format!("{plugin}_{srv}"));
        }
    }
    names
}

fn read_enabled_mcp_file(path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(path) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return Vec::new();
    };
    let Some(servers) = val.get("mcpServers").and_then(Value::as_object) else {
        return Vec::new();
    };
    servers
        .iter()
        .filter(|(_, cfg)| cfg.get("disabled").and_then(Value::as_bool) != Some(true))
        .map(|(name, _)| name.clone())
        .collect()
}

fn read_plugin_preferences(config_json: &Path) -> BTreeMap<String, bool> {
    let Ok(text) = std::fs::read_to_string(config_json) else {
        return BTreeMap::new();
    };
    let Ok(val) = serde_json::from_str::<Value>(&text) else {
        return BTreeMap::new();
    };
    let Some(plugins) = val.get("plugins").and_then(Value::as_object) else {
        return BTreeMap::new();
    };
    plugins
        .iter()
        .filter_map(|(name, entry)| {
            entry
                .get("enabled")
                .and_then(Value::as_bool)
                .map(|b| (name.clone(), b))
        })
        .collect()
}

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
        if let Some(port) = parse_language_server_port(log_file) {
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

/// Parses `Language server listening on random port at <N> for HTTP` from the runtime log file.
#[must_use]
pub fn parse_language_server_port(log_file: &Path) -> Option<u16> {
    let content = std::fs::read_to_string(log_file).ok()?;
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
