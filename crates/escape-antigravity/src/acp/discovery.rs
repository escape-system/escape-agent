//! Runtime discovery, version gating and environment hygiene for the official
//! Antigravity ACP runtime.
//!
//! This module never downloads or executes anything by itself. It resolves a
//! user-configured binary first, then the `agy` CLI on `PATH`, and refuses to
//! start when the runtime is older than the supported minimum. Managed child
//! environments disable the runtime's self-updater and pin loopback addresses
//! in `NO_PROXY` so a local bridge is never sent through an external proxy.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::error::{AcpError, Result};
use super::protocol::{CLIENT_NAME, CLIENT_TITLE, CLIENT_VERSION};

/// Minimum runtime version for a full ACP session (T3 Code compatibility floor).
pub const MIN_RUNTIME: RuntimeVersion = RuntimeVersion::new(1, 5, 1);
/// Recommended runtime version: ACP quota reporting and stability fixes.
pub const RECOMMENDED_RUNTIME: RuntimeVersion = RuntimeVersion::new(1, 5, 22);
/// Timeout for a `--version` probe.
const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// Local addresses that must never be proxied.
const LOCAL_NO_PROXY: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// A semantic `major.minor.patch` runtime version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RuntimeVersion {
    /// Major version.
    pub major: u64,
    /// Minor version.
    pub minor: u64,
    /// Patch version.
    pub patch: u64,
}

impl RuntimeVersion {
    /// Builds a version.
    #[must_use]
    pub const fn new(major: u64, minor: u64, patch: u64) -> Self {
        Self {
            major,
            minor,
            patch,
        }
    }

    /// Parses the first `x.y.z` triple found in `text` (e.g. `agy 1.5.22`).
    #[must_use]
    pub fn parse(text: &str) -> Option<Self> {
        let mut numbers = Vec::new();
        let mut current = String::new();
        for character in text.chars() {
            if character.is_ascii_digit() {
                current.push(character);
            } else if !current.is_empty() {
                numbers.push(current.parse::<u64>().ok()?);
                current.clear();
                if numbers.len() == 3 {
                    break;
                }
            }
        }
        if numbers.len() < 3 && !current.is_empty() {
            numbers.push(current.parse::<u64>().ok()?);
        }
        match numbers.as_slice() {
            [major, minor, patch, ..] => Some(Self::new(*major, *minor, *patch)),
            _ => None,
        }
    }

    /// Whether this version is at least `minimum`.
    #[must_use]
    pub fn at_least(self, minimum: Self) -> bool {
        self >= minimum
    }
}

impl std::fmt::Display for RuntimeVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Where a runtime was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeSource {
    /// An explicit path from settings.
    Configured,
    /// The `agy` CLI on `PATH`.
    Path,
    /// A T3/Escape-Agent managed installation under the local state directory.
    Managed,
}

/// Environment variables stripped from spawned `agy` children so ambient
/// developer API keys, GCP credentials, browser launchers, or Crashpad pipes
/// never override the isolated ACP profile.
pub const REMOVED_ENVIRONMENT_KEYS: &[&str] = &[
    "GEMINI_API_KEY",
    "GOOGLE_API_KEY",
    "GOOGLE_APPLICATION_CREDENTIALS",
    "GOOGLE_CLOUD_PROJECT",
    "GOOGLE_CLOUD_LOCATION",
    "GOOGLE_CLOUD_QUOTA_PROJECT",
    "GOOGLE_GENAI_USE_VERTEXAI",
    "GCLOUD_PROJECT",
    "CLOUDSDK_CORE_PROJECT",
    "AGY_ACP_CCPA_PROJECT",
    "AGY_ACP_ENABLE_OAUTH",
    "GEMINI_HOME",
    "AGY_ACP_FORCE_FILE_STORAGE",
    "AGY_CLI_DISABLE_AUTO_UPDATE",
    "BROWSER",
    "PYTHONUNBUFFERED",
    "ELECTRON_RUN_AS_NODE",
    "CHROME_CRASHPAD_PIPE_NAME",
];

/// A resolved, version-checked runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityRuntime {
    /// Executable path.
    pub program: PathBuf,
    /// How it was found.
    pub source: RuntimeSource,
    /// Reported version.
    pub version: RuntimeVersion,
}

impl AntigravityRuntime {
    /// Arguments that start ACP mode over stdio.
    #[must_use]
    pub fn acp_args(&self) -> Vec<String> {
        vec!["acp".to_owned()]
    }
}

/// Resolution policy for the runtime.
#[derive(Debug, Clone, Default)]
pub struct RuntimeDiscovery {
    /// Explicit `agy` path from settings; wins over `PATH`.
    pub configured: Option<PathBuf>,
    /// Managed executable path from local installation state; used when neither
    /// `configured` nor `PATH` yields a compatible runtime.
    pub managed: Option<PathBuf>,
    /// Minimum accepted version.
    pub minimum: Option<RuntimeVersion>,
}

impl RuntimeDiscovery {
    /// Resolves the runtime, probes its version and enforces the minimum.
    ///
    /// Order: configured path → `agy` on `PATH` → managed installation.
    /// When none is found the error names the official CLI / ACP Registry installer.
    pub async fn resolve(&self) -> Result<AntigravityRuntime> {
        let minimum = self.minimum.unwrap_or(MIN_RUNTIME);
        let mut candidates = Vec::new();
        if let Some(configured) = &self.configured {
            candidates.push((configured.clone(), RuntimeSource::Configured));
        }
        if let Some(found) = which("agy") {
            candidates.push((found, RuntimeSource::Path));
        }
        if let Some(managed) = &self.managed {
            candidates.push((managed.clone(), RuntimeSource::Managed));
        }
        if candidates.is_empty() {
            return Err(AcpError::RuntimeNotFound(
                "no configured path and no `agy` on PATH; install the official Antigravity CLI \
                 or the agentclientprotocol/registry package"
                    .to_owned(),
            ));
        }
        let mut last_error = None;
        for (program, source) in candidates {
            match probe_version(&program).await {
                Ok(version) if version.at_least(minimum) => {
                    return Ok(AntigravityRuntime {
                        program,
                        source,
                        version,
                    });
                }
                Ok(version) => {
                    last_error = Some(AcpError::RuntimeTooOld {
                        found: version,
                        minimum,
                    });
                }
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            AcpError::RuntimeNotFound("no usable Antigravity runtime".to_owned())
        }))
    }
}

async fn probe_version(program: &Path) -> Result<RuntimeVersion> {
    let mut command = tokio::process::Command::new(program);
    command
        .arg("--version")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    {
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = tokio::time::timeout(PROBE_TIMEOUT, command.output())
        .await
        .map_err(|_| AcpError::VersionProbe {
            program: program.display().to_string(),
            message: "version probe timed out".to_owned(),
        })?
        .map_err(|error| AcpError::VersionProbe {
            program: program.display().to_string(),
            message: error.to_string(),
        })?;
    if !output.status.success() {
        return Err(AcpError::VersionProbe {
            program: program.display().to_string(),
            message: format!("`--version` exited with {}", output.status),
        });
    }
    let text = String::from_utf8_lossy(&output.stdout);
    RuntimeVersion::parse(&text).ok_or_else(|| AcpError::VersionProbe {
        program: program.display().to_string(),
        message: format!("could not parse a version from {text:?}"),
    })
}

/// Finds an executable on `PATH` (plus `PATHEXT` on Windows).
#[must_use]
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let extensions = executable_extensions(std::env::var("PATHEXT").ok().as_deref(), cfg!(windows));
    for directory in std::env::split_paths(&path) {
        for extension in &extensions {
            let candidate = directory.join(format!("{name}{extension}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

/// Candidate filename extensions tried by [`which`].
///
/// On Windows the exact name is tried first, then every normalized `PATHEXT`
/// entry (defaulting to `.EXE;.CMD;.BAT;.COM`). Non-Windows only probes the bare name.
fn executable_extensions(pathext: Option<&str>, windows: bool) -> Vec<String> {
    if !windows {
        return vec![String::new()];
    }
    let mut extensions = vec![String::new()];
    let raw = pathext.unwrap_or(".EXE;.CMD;.BAT;.COM");
    for ext in raw.split(';') {
        let ext = ext.trim();
        if ext.is_empty() {
            continue;
        }
        let normalized = if ext.starts_with('.') {
            ext.to_owned()
        } else {
            format!(".{ext}")
        };
        if !extensions
            .iter()
            .any(|existing| existing.eq_ignore_ascii_case(&normalized))
        {
            extensions.push(normalized);
        }
    }
    extensions
}

/// Environment applied to every managed ACP child.
///
/// - `AGY_CLI_DISABLE_AUTO_UPDATE=true` so the runtime never replaces itself
///   mid-session.
/// - `NO_PROXY`/`no_proxy` keep loopback (a local MCP bridge) off any external
///   proxy while preserving addresses the user already configured.
#[must_use]
pub fn managed_child_env(existing_no_proxy: Option<&str>) -> Vec<(String, String)> {
    let mut entries: Vec<String> = existing_no_proxy
        .map(|value| {
            value
                .split(',')
                .map(str::trim)
                .filter(|entry| !entry.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    for local in LOCAL_NO_PROXY {
        if !entries.iter().any(|entry| entry == local) {
            entries.push(local.to_owned());
        }
    }
    let joined = entries.join(",");
    let mut vars = vec![
        ("AGY_CLI_DISABLE_AUTO_UPDATE".to_owned(), "true".to_owned()),
        ("NO_PROXY".to_owned(), joined.clone()),
        ("no_proxy".to_owned(), joined),
    ];
    if std::env::var_os("SSL_CERT_FILE").is_none()
        && std::env::var_os("SSL_CERT_DIR").is_none()
        && let Some(bundle) = resolve_ca_bundle(std::env::var("NIX_SSL_CERT_FILE").ok().as_deref())
    {
        vars.push(("SSL_CERT_FILE".to_owned(), bundle.display().to_string()));
    }
    vars
}

/// Resolves the Linux TLS CA bundle path for `agy`'s bundled Python runtime.
#[must_use]
pub fn resolve_ca_bundle(nix_ssl_cert_file: Option<&str>) -> Option<PathBuf> {
    if !cfg!(target_os = "linux") {
        return None;
    }
    let candidates = [
        nix_ssl_cert_file,
        Some("/etc/ssl/certs/ca-bundle.crt"),
        Some("/etc/ssl/certs/ca-certificates.crt"),
        Some("/etc/pki/tls/certs/ca-bundle.crt"),
        Some("/etc/ssl/cert.pem"),
    ];
    for candidate in candidates.into_iter().flatten() {
        let path = Path::new(candidate);
        if path.is_absolute() && path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    None
}

/// The honest client identity sent in `initialize.clientInfo`.
#[must_use]
pub fn client_info() -> serde_json::Value {
    serde_json::json!({
        "name": CLIENT_NAME,
        "title": CLIENT_TITLE,
        "version": CLIENT_VERSION,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_versions_from_cli_banners() {
        assert_eq!(
            RuntimeVersion::parse("agy 1.5.22"),
            Some(RuntimeVersion::new(1, 5, 22))
        );
        assert_eq!(
            RuntimeVersion::parse("1.5.0"),
            Some(RuntimeVersion::new(1, 5, 0))
        );
        assert_eq!(RuntimeVersion::parse("v2"), None);
        assert_eq!(RuntimeVersion::parse("no version here"), None);
    }

    #[test]
    fn minimum_gate_is_inclusive() {
        assert!(RuntimeVersion::new(1, 5, 1).at_least(MIN_RUNTIME));
        assert!(!RuntimeVersion::new(1, 5, 0).at_least(MIN_RUNTIME));
        assert!(RuntimeVersion::new(2, 0, 0).at_least(MIN_RUNTIME));
    }

    #[test]
    fn managed_env_keeps_existing_no_proxy_entries() {
        let env = managed_child_env(Some("internal.example.com,127.0.0.1"));
        let no_proxy = env
            .iter()
            .find(|(name, _)| name == "NO_PROXY")
            .map(|(_, value)| value.clone())
            .expect("NO_PROXY");
        assert_eq!(no_proxy, "internal.example.com,127.0.0.1,localhost,::1");
        assert!(
            env.iter()
                .any(|(name, value)| name == "AGY_CLI_DISABLE_AUTO_UPDATE" && value == "true")
        );
    }

    #[test]
    fn client_info_is_honest() {
        let info = client_info();
        assert_eq!(info["name"], CLIENT_NAME);
        assert_eq!(info["title"], CLIENT_TITLE);
        assert_eq!(info["version"], CLIENT_VERSION);
    }

    #[test]
    fn which_finds_a_known_executable() {
        // `sh` is guaranteed on the Unix hosts the test suite targets.
        if cfg!(unix) {
            assert!(which("sh").is_some());
        }
    }

    #[test]
    fn which_extensions_normalize_pathext() {
        assert_eq!(
            executable_extensions(Some(".EXE"), false),
            vec![String::new()]
        );
        assert_eq!(
            executable_extensions(None, true),
            vec![
                String::new(),
                ".EXE".to_owned(),
                ".CMD".to_owned(),
                ".BAT".to_owned(),
                ".COM".to_owned()
            ]
        );
        assert_eq!(
            executable_extensions(Some("EXE;.cmd;;.exe;.BAT"), true),
            vec![
                String::new(),
                ".EXE".to_owned(),
                ".cmd".to_owned(),
                ".BAT".to_owned()
            ]
        );
        assert_eq!(executable_extensions(Some(";;"), true), vec![String::new()]);
    }
}
