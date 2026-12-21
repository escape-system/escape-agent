//! Managed-service discovery file: write, read, heartbeat and cleanup.

use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

/// `<state>/escape-agent/service[-<channel>].json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServiceRegistration {
    pub id: String,
    pub version: String,
    pub url: String,
    pub pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
}

/// Resolve the state root from an injectable environment lookup.
///
/// Order (frozen contract, `docs/35-windows-compatibility.md`):
/// `ESCAPE_STATE_DIR` → `XDG_STATE_HOME/escape-agent` →
/// `HOME/.local/state/escape-agent` → (Windows)
/// `LOCALAPPDATA/escape-agent/state` → `USERPROFILE/.local/state/escape-agent`
/// → `<temp>/escape-state`.
#[must_use]
pub fn state_dir_with<F>(get: F, temp: &Path, windows: bool) -> PathBuf
where
    F: Fn(&str) -> Option<OsString>,
{
    let value = |key: &str| get(key).filter(|value| !value.is_empty());
    if let Some(dir) = value("ESCAPE_STATE_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = value("XDG_STATE_HOME") {
        return PathBuf::from(dir).join("escape-agent");
    }
    if let Some(home) = value("HOME") {
        return PathBuf::from(home)
            .join(".local")
            .join("state")
            .join("escape-agent");
    }
    if windows && let Some(dir) = value("LOCALAPPDATA") {
        return PathBuf::from(dir).join("escape-agent").join("state");
    }
    if windows && let Some(profile) = value("USERPROFILE") {
        return PathBuf::from(profile)
            .join(".local")
            .join("state")
            .join("escape-agent");
    }
    temp.join("escape-state")
}

/// State root: `$ESCAPE_STATE_DIR`, `$XDG_STATE_HOME/escape-agent`,
/// `$HOME/.local/state/escape-agent`, or the Windows fallbacks from
/// [`state_dir_with`].
#[must_use]
pub fn state_dir() -> PathBuf {
    state_dir_with(
        |key| std::env::var_os(key),
        &std::env::temp_dir(),
        cfg!(windows),
    )
}

/// `service.json` for the `latest` channel, otherwise `service-<channel>.json`.
#[must_use]
pub fn registration_path(channel: &str) -> PathBuf {
    let name = if channel == "latest" {
        "service.json".to_owned()
    } else {
        format!("service-{channel}.json")
    };
    state_dir().join(name)
}

/// Atomically write the registration with 0600 permissions where supported.
pub fn write(path: &Path, registration: &ServiceRegistration) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let temp = path.with_extension(format!("tmp.{}", std::process::id()));
    let bytes = serde_json::to_vec(registration).map_err(io::Error::other)?;

    {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temp)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            file.set_permissions(fs::Permissions::from_mode(0o600))?;
        }
        file.write_all(&bytes)?;
        file.sync_all()?;
    }

    if path.exists() {
        fs::remove_file(path)?;
    }
    fs::rename(&temp, path)
}

/// Read the registration; `None` if the file does not exist.
pub fn read(path: &Path) -> io::Result<Option<ServiceRegistration>> {
    match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map(Some)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Remove the file only if it still belongs to this process.
pub fn remove_if_owned(path: &Path, id: &str) {
    if read(path)
        .ok()
        .flatten()
        .is_some_and(|registration| registration.id == id)
    {
        let _ = fs::remove_file(path);
    }
}

/// Cancel `shutdown` if the registration disappears or is replaced.
/// Retries transient read errors briefly so an atomic rewrite cannot abort a
/// healthy managed server.
pub async fn watch(path: PathBuf, id: String, shutdown: CancellationToken) {
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            () = shutdown.cancelled() => return,
            _ = interval.tick() => {
                let mut owned = false;
                for attempt in 0..3 {
                    match read(&path) {
                        Ok(Some(registration)) if registration.id == id => {
                            owned = true;
                            break;
                        }
                        Ok(Some(_)) => {
                            // Explicitly replaced by another service instance.
                            break;
                        }
                        Ok(None) | Err(_) if attempt < 2 => {
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                        Ok(None) | Err(_) => break,
                    }
                }
                if !owned {
                    tracing::warn!(path = %path.display(), "service registration lost; shutting down");
                    shutdown.cancel();
                    return;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registration(id: &str) -> ServiceRegistration {
        ServiceRegistration {
            id: id.to_owned(),
            version: "0.1.0".to_owned(),
            url: "http://127.0.0.1:4096".to_owned(),
            pid: 42,
            password: Some("secret".to_owned()),
        }
    }

    #[test]
    fn write_read_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        write(&path, &registration("svc_1")).unwrap();
        assert_eq!(read(&path).unwrap(), Some(registration("svc_1")));
    }

    #[test]
    fn remove_only_when_owned() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        write(&path, &registration("svc_1")).unwrap();
        remove_if_owned(&path, "other");
        assert!(path.exists());
        remove_if_owned(&path, "svc_1");
        assert!(!path.exists());
    }

    #[test]
    fn invalid_json_is_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("service.json");
        std::fs::write(&path, b"{").unwrap();
        assert!(read(&path).is_err());
    }

    #[test]
    fn channel_naming() {
        assert!(registration_path("latest").ends_with("service.json"));
        assert!(registration_path("dev").ends_with("service-dev.json"));
    }

    fn resolve_state(pairs: &[(&str, &str)], windows: bool) -> PathBuf {
        let map: std::collections::HashMap<String, std::ffi::OsString> = pairs
            .iter()
            .map(|(key, value)| ((*key).to_owned(), std::ffi::OsString::from(value)))
            .collect();
        state_dir_with(
            |key| map.get(key).cloned(),
            std::path::Path::new("fallback-temp"),
            windows,
        )
    }

    #[test]
    fn state_dir_unix_order_keeps_linux_behavior() {
        assert_eq!(
            resolve_state(
                &[
                    ("ESCAPE_STATE_DIR", "/explicit"),
                    ("XDG_STATE_HOME", "/xdg-state"),
                    ("HOME", "/home/u"),
                ],
                false
            ),
            PathBuf::from("/explicit")
        );
        assert_eq!(
            resolve_state(
                &[("XDG_STATE_HOME", "/xdg-state"), ("HOME", "/home/u")],
                false
            ),
            PathBuf::from("/xdg-state").join("escape-agent")
        );
        assert_eq!(
            resolve_state(&[("HOME", "/home/u")], false),
            PathBuf::from("/home/u")
                .join(".local")
                .join("state")
                .join("escape-agent")
        );
        assert_eq!(
            resolve_state(
                &[
                    ("LOCALAPPDATA", "/local"),
                    ("USERPROFILE", "/profile"),
                    ("ESCAPE_STATE_DIR", ""),
                ],
                false
            ),
            std::path::Path::new("fallback-temp").join("escape-state")
        );
    }

    #[test]
    fn state_dir_windows_order_matches_frozen_contract() {
        // ESCAPE_STATE_DIR → XDG_STATE_HOME → HOME → LOCALAPPDATA/escape-agent/state
        // → USERPROFILE/.local/state/escape-agent → temp
        assert_eq!(
            resolve_state(
                &[
                    ("ESCAPE_STATE_DIR", "/explicit"),
                    ("XDG_STATE_HOME", "/xdg-state"),
                    ("HOME", "/home"),
                    ("LOCALAPPDATA", "/local"),
                    ("USERPROFILE", "/profile"),
                ],
                true
            ),
            PathBuf::from("/explicit")
        );
        assert_eq!(
            resolve_state(&[("XDG_STATE_HOME", "/xdg-state"), ("HOME", "/home")], true),
            PathBuf::from("/xdg-state").join("escape-agent")
        );
        assert_eq!(
            resolve_state(
                &[
                    ("HOME", "/home"),
                    ("LOCALAPPDATA", "/local"),
                    ("USERPROFILE", "/profile"),
                ],
                true
            ),
            PathBuf::from("/home")
                .join(".local")
                .join("state")
                .join("escape-agent")
        );
        assert_eq!(
            resolve_state(
                &[("LOCALAPPDATA", "/local"), ("USERPROFILE", "/profile")],
                true
            ),
            PathBuf::from("/local").join("escape-agent").join("state")
        );
        assert_eq!(
            resolve_state(&[("USERPROFILE", "/profile")], true),
            PathBuf::from("/profile")
                .join(".local")
                .join("state")
                .join("escape-agent")
        );
        assert_eq!(
            resolve_state(&[], true),
            std::path::Path::new("fallback-temp").join("escape-state")
        );
    }
}
