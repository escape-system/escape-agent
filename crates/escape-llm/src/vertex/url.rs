use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use crate::error::LlmError;

/// Resolve `${GOOGLE_VERTEX_*}` placeholders in a model's `base_url` template.
pub fn resolve_vertex_base_url(
    base_url: &str,
    settings: &Map<String, Value>,
) -> Result<String, LlmError> {
    resolve_vertex_base_url_with(base_url, settings, |name| std::env::var(name).ok())
}

/// Pure helper resolving Vertex AI URL templates using explicit settings and an
/// injected env lookup (facilitates parallel-safe deterministic tests).
pub fn resolve_vertex_base_url_with<F>(
    base_url: &str,
    settings: &Map<String, Value>,
    env_get: F,
) -> Result<String, LlmError>
where
    F: Fn(&str) -> Option<String>,
{
    if !base_url.contains("${GOOGLE_VERTEX_") {
        return Ok(base_url.to_owned());
    }

    let location = setting_or_env(settings, &env_get, "location", "GOOGLE_VERTEX_LOCATION")
        .unwrap_or_else(|| "global".to_owned());
    let default_endpoint = if location.eq_ignore_ascii_case("global") {
        "aiplatform.googleapis.com".to_owned()
    } else {
        format!("{location}-aiplatform.googleapis.com")
    };
    let endpoint = setting_or_env(settings, &env_get, "endpoint", "GOOGLE_VERTEX_ENDPOINT")
        .unwrap_or(default_endpoint);
    let claude_endpoint = setting_or_env(
        settings,
        &env_get,
        "claudeEndpoint",
        "GOOGLE_VERTEX_CLAUDE_ENDPOINT",
    )
    .unwrap_or_else(|| endpoint.clone());

    let project = setting_or_env(settings, &env_get, "project", "GOOGLE_VERTEX_PROJECT")
        .or_else(|| env_get("GOOGLE_CLOUD_PROJECT").filter(|s| !s.trim().is_empty()))
        .or_else(|| env_get("GCLOUD_PROJECT").filter(|s| !s.trim().is_empty()))
        .or_else(|| {
            settings
                .get("credentialsPath")
                .and_then(Value::as_str)
                .map(Path::new)
                .and_then(project_id_from_adc_file)
        })
        .or_else(|| discover_adc_path().as_deref().and_then(project_id_from_adc_file))
        .ok_or_else(|| LlmError::Config {
            message: "Vertex AI URL requires `GOOGLE_VERTEX_PROJECT` (or `GOOGLE_CLOUD_PROJECT` / ADC `project_id`)"
                .to_owned(),
        })?;

    Ok(base_url
        .replace("${GOOGLE_VERTEX_ENDPOINT}", endpoint.trim())
        .replace("${GOOGLE_VERTEX_CLAUDE_ENDPOINT}", claude_endpoint.trim())
        .replace("${GOOGLE_VERTEX_LOCATION}", location.trim())
        .replace("${GOOGLE_VERTEX_PROJECT}", project.trim()))
}

fn setting_or_env<F>(
    settings: &Map<String, Value>,
    env_get: &F,
    setting_key: &str,
    env_key: &str,
) -> Option<String>
where
    F: Fn(&str) -> Option<String>,
{
    settings
        .get(setting_key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            env_get(env_key)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        })
}

pub(super) fn discover_adc_path() -> Option<PathBuf> {
    discover_adc_path_with(|key| std::env::var(key).ok(), cfg!(windows))
}

/// Resolve the gcloud ADC file from an injectable environment lookup.
///
/// `GOOGLE_APPLICATION_CREDENTIALS` always wins; otherwise `HOME/.config/gcloud/...`
/// is checked, and on Windows `USERPROFILE/.config/gcloud/...` plus gcloud's
/// native `%APPDATA%\\gcloud\\application_default_credentials.json` location.
pub(super) fn discover_adc_path_with<F>(env_get: F, windows: bool) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<String>,
{
    let non_empty = |key: &str| {
        env_get(key)
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
    };
    if let Some(path) = non_empty("GOOGLE_APPLICATION_CREDENTIALS") {
        return Some(PathBuf::from(path));
    }
    let mut candidates = Vec::new();
    let home_vars: &[&str] = if windows {
        &["HOME", "USERPROFILE"]
    } else {
        &["HOME"]
    };
    for home_var in home_vars {
        if let Some(home) = non_empty(home_var) {
            candidates.push(
                PathBuf::from(home)
                    .join(".config")
                    .join("gcloud")
                    .join("application_default_credentials.json"),
            );
        }
    }
    if windows && let Some(appdata) = non_empty("APPDATA") {
        candidates.push(
            PathBuf::from(appdata)
                .join("gcloud")
                .join("application_default_credentials.json"),
        );
    }
    candidates.into_iter().find(|candidate| candidate.is_file())
}

pub(super) fn project_id_from_adc_file(path: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(path).ok()?;
    let val: Value = serde_json::from_str(&raw).ok()?;
    val.get("project_id")
        .or_else(|| val.get("quota_project_id"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
}

/// Return true when a resolved model targets Google Cloud Vertex AI endpoints.
#[must_use]
pub fn is_vertex_target(provider_id: &str, base_url: &str) -> bool {
    provider_id.eq_ignore_ascii_case("google-vertex")
        || provider_id.eq_ignore_ascii_case("google-vertex-anthropic")
        || base_url.contains("aiplatform.googleapis.com")
        || base_url.contains("claude.googleapis.com")
        || base_url.contains("/publishers/anthropic/models")
        || base_url.contains("/publishers/google/models")
}
