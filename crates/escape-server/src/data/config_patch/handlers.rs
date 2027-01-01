use std::path::PathBuf;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use axum::Json;
use axum::extract::State;
use axum::http::header::CACHE_CONTROL;
use axum::http::{HeaderName, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use escape_config::{history, schema};
use escape_types::ApiError;
use jsonc_parser::ParseOptions;
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::AppState;
use crate::data::require_config;
use crate::error::Respond;

static CONFIG_LOCK: Mutex<()> = Mutex::new(());
static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

/// `GET /api/config/state` — full live configuration state, source attribution,
/// diagnostics, revision, and legacy import availability.
pub async fn state(State(state): State<AppState>) -> Response {
    let config = match require_config(&state) {
        Ok(c) => std::sync::Arc::clone(c),
        Err(err) => return err.respond(),
    };
    let payload = match tokio::task::spawn_blocking(move || config.state_json()).await {
        Ok(value) => value,
        Err(err) => {
            return ApiError::internal(format!("config state task failed: {err}")).respond();
        }
    };
    let mut response = Json(payload).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `GET /api/config/schema` — authoritative schema metadata for clients and UI.
pub async fn schema_endpoint() -> Response {
    let mut response = Json(schema::schema()).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

/// `PATCH /api/config` (and compat alias `PATCH /api/experimental/config`).
///
/// Performs a **deep-merge** patch (nested objects merge recursively, `null`
/// removes a key, arrays replace), validates against the schema, backs up the
/// prior file, writes atomically, and hot-reloads immediately with zero restart.
pub async fn patch(State(state): State<AppState>, Json(body): Json<Value>) -> Response {
    let Some(object) = body.as_object() else {
        return ApiError::bad_request("config patch must be a JSON object").respond();
    };
    if object.is_empty() {
        return ApiError::bad_request("config patch must not be empty").respond();
    }
    let issues = schema::validate_patch(&body);
    if !issues.is_empty() {
        return ApiError::bad_request("invalid configuration patch")
            .with("issues", json!(issues))
            .respond();
    }

    let dir = write_dir(&state);
    let rev_before = state.config().map_or(0, |c| c.revision());
    let patch_value = body.clone();
    let write_res = tokio::task::spawn_blocking(move || {
        update_document_with_backup(&dir, rev_before, "patch", |document| {
            let mut root = Value::Object(std::mem::take(document));
            schema::deep_merge(&mut root, &patch_value);
            if let Value::Object(map) = root {
                *document = map;
            }
            Ok(())
        })
    })
    .await;

    match write_res {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => return error.respond(),
        Err(error) => {
            return ApiError::internal(format!("config patch task failed: {error}")).respond();
        }
    }

    finish_hot_reload(&state, "patch").await
}

/// `GET /api/config/raw` — read raw global `escape.jsonc` / `escape.json` text.
pub async fn get_raw(State(state): State<AppState>) -> Response {
    let dir = write_dir(&state);
    let path = target_file(&dir);
    let path_display = path.to_string_lossy().into_owned();
    let revision = state.config().map_or(0, |c| c.revision());
    let content = match tokio::task::spawn_blocking(move || std::fs::read_to_string(&path)).await {
        Ok(Ok(text)) => text,
        Ok(Err(err)) if err.kind() == std::io::ErrorKind::NotFound => "{\n}\n".to_owned(),
        Ok(Err(err)) => {
            return ApiError::service_unavailable(format!("cannot read config: {err}")).respond();
        }
        Err(err) => return ApiError::internal(format!("config read failed: {err}")).respond(),
    };
    let mut response = Json(json!({
        "path": path_display,
        "revision": revision,
        "content": content,
    }))
    .into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[derive(Debug, Deserialize)]
pub struct RawConfigBody {
    content: String,
}

/// `PUT /api/config/raw` — validate JSONC + schema, back up, atomically write,
/// and hot-reload immediately.
pub async fn put_raw(State(state): State<AppState>, Json(body): Json<RawConfigBody>) -> Response {
    let parsed: Value = match jsonc_parser::parse_to_serde_value::<Value>(
        &body.content,
        &ParseOptions::default(),
    ) {
        Ok(value) => value,
        Err(error) => {
            return ApiError::bad_request(format!("invalid JSONC syntax: {error}")).respond();
        }
    };
    if !parsed.is_object() {
        return ApiError::bad_request("config document root must be a JSON object").respond();
    }
    let issues = schema::validate_patch(&parsed);
    if !issues.is_empty() {
        return ApiError::bad_request("invalid configuration document")
            .with("issues", json!(issues))
            .respond();
    }
    let dir = write_dir(&state);
    let rev_before = state.config().map_or(0, |c| c.revision());
    let content = body.content;
    let res =
        tokio::task::spawn_blocking(move || write_raw_text(&dir, rev_before, "raw", &content))
            .await;
    match res {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => return error.respond(),
        Err(error) => {
            return ApiError::internal(format!("config raw write failed: {error}")).respond();
        }
    }
    finish_hot_reload(&state, "raw").await
}

/// `POST /api/config/reload` — force re-read from disk and hot-reload now.
pub async fn reload(State(state): State<AppState>) -> Response {
    finish_hot_reload(&state, "manual").await
}

#[derive(Debug, Deserialize)]
pub struct ResetBody {
    #[serde(default)]
    paths: Vec<String>,
    #[serde(default)]
    section: Option<String>,
}

/// `POST /api/config/reset` — remove specific dotted keys or an entire section
/// from the global config file so schema defaults take effect immediately.
pub async fn reset(State(state): State<AppState>, Json(body): Json<ResetBody>) -> Response {
    let mut paths = body.paths;
    if let Some(section) = body.section {
        for field in schema::schema().fields {
            if field.section == section {
                paths.push(field.path);
            }
        }
    }
    if paths.is_empty() {
        return ApiError::bad_request("provide `paths` or `section` to reset").respond();
    }
    let dir = write_dir(&state);
    let rev_before = state.config().map_or(0, |c| c.revision());
    let res = tokio::task::spawn_blocking(move || {
        update_document_with_backup(&dir, rev_before, "reset", |document| {
            for path in &paths {
                schema::remove_path(document, path);
            }
            Ok(())
        })
    })
    .await;
    match res {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => return error.respond(),
        Err(error) => return ApiError::internal(format!("config reset failed: {error}")).respond(),
    }
    finish_hot_reload(&state, "reset").await
}

/// `GET /api/config/history` — list rolling config backup snapshots.
pub async fn get_history(State(state): State<AppState>) -> Response {
    let dir = write_dir(&state);
    let items = tokio::task::spawn_blocking(move || history::list_backups(&dir))
        .await
        .unwrap_or_default();
    let mut response = Json(json!({ "items": items })).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

#[derive(Debug, Deserialize)]
pub struct RollbackBody {
    id: String,
}

/// `POST /api/config/rollback` — restore a saved config backup live.
pub async fn rollback(State(state): State<AppState>, Json(body): Json<RollbackBody>) -> Response {
    let dir = write_dir(&state);
    let rev_before = state.config().map_or(0, |c| c.revision());
    let id = body.id;
    let res = tokio::task::spawn_blocking(move || {
        let content = history::read_backup(&dir, &id)
            .map_err(|err| ApiError::not_found("ConfigSnapshotNotFound", err.to_string()))?;
        let parsed: Value =
            jsonc_parser::parse_to_serde_value::<Value>(&content, &ParseOptions::default())
                .map_err(|err| ApiError::bad_request(format!("backup JSONC invalid: {err}")))?;
        if !parsed.is_object() {
            return Err(ApiError::bad_request("backup root is not an object"));
        }
        write_raw_text(&dir, rev_before, "rollback", &content)
    })
    .await;
    match res {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => return error.respond(),
        Err(error) => return ApiError::internal(format!("rollback failed: {error}")).respond(),
    }
    finish_hot_reload(&state, "rollback").await
}

#[derive(Debug, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct MigrateBody {
    #[serde(default)]
    overwrite_config: bool,
}

/// `POST /api/config/migrate-legacy` — non-destructively import legacy
/// `~/.config/opencode/` files into `~/.config/escape-agent/` and reload.
pub async fn migrate_legacy(
    State(state): State<AppState>,
    body: Option<Json<MigrateBody>>,
) -> Response {
    let config = match require_config(&state) {
        Ok(c) => c,
        Err(err) => return err.respond(),
    };
    let overwrite = body.is_some_and(|Json(b)| b.overwrite_config);
    let report = match tokio::task::spawn_blocking({
        let config = config.clone();
        move || config.migrate_legacy(overwrite)
    })
    .await
    {
        Ok(Ok(report)) => report,
        Ok(Err(msg)) => return ApiError::bad_request(msg).respond(),
        Err(err) => return ApiError::internal(format!("migration task failed: {err}")).respond(),
    };
    crate::config_sync::sync_once(&state, &["all".to_owned()]).await;
    let mut response = Json(report).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response.headers_mut().insert(
        HeaderName::from_static("x-escape-config-reloaded"),
        HeaderValue::from_static("migrate"),
    );
    response
}

#[derive(Debug, Deserialize)]
pub struct EvaluateRuleBody {
    #[serde(default)]
    agent: Option<String>,
    action: String,
    resource: String,
}

/// `POST /api/config/evaluate` — live permission rule tester for the Settings UI.
pub async fn evaluate_rule(
    State(state): State<AppState>,
    Json(body): Json<EvaluateRuleBody>,
) -> Response {
    let config = match require_config(&state) {
        Ok(c) => c,
        Err(err) => return err.respond(),
    };
    let effect = config.evaluate(body.agent.as_deref(), &body.action, &body.resource);
    Json(json!({
        "agent": body.agent,
        "action": body.action,
        "resource": body.resource,
        "effect": effect.as_str(),
        "defaultEffect": config.default_permission_effect().as_str(),
        "shellSearchPolicy": config.shell_search_policy().as_str(),
    }))
    .into_response()
}

async fn finish_hot_reload(state: &AppState, source: &str) -> Response {
    let Some(config) = state.config().cloned() else {
        let mut response = StatusCode::NO_CONTENT.into_response();
        response
            .headers_mut()
            .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    };
    let source = source.to_owned();
    let result = tokio::task::spawn_blocking(move || {
        let event = config
            .reload_from_disk(&source)
            .map_err(|err| err.to_string())?;
        let payload = config.state_json();
        Ok::<_, String>((event, payload))
    })
    .await;
    let (event, mut payload) = match result {
        Ok(Ok(pair)) => pair,
        Ok(Err(err)) => {
            return ApiError::internal(format!("config reload failed: {err}")).respond();
        }
        Err(err) => {
            return ApiError::internal(format!("config reload task failed: {err}")).respond();
        }
    };
    let header_val = if event.changed_keys.is_empty() {
        "none".to_owned()
    } else {
        event.changed_keys.join(",")
    };
    if let Some(map) = payload.as_object_mut() {
        map.insert("changedKeys".to_owned(), json!(event.changed_keys));
    }
    let mut response = Json(payload).into_response();
    response
        .headers_mut()
        .insert(CACHE_CONTROL, HeaderValue::from_static("no-store"));
    if let Ok(hv) = HeaderValue::from_str(&header_val) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("x-escape-config-reloaded"), hv);
    }
    response
}

/// Read, edit and atomically rewrite the highest-precedence global document.
pub(crate) fn update_document<F>(dir: &std::path::Path, edit: F) -> Result<PathBuf, ApiError>
where
    F: FnOnce(&mut Map<String, Value>) -> Result<(), ApiError>,
{
    update_document_with_backup(dir, 0, "edit", edit)
}

fn update_document_with_backup<F>(
    dir: &std::path::Path,
    revision: u64,
    reason: &str,
    edit: F,
) -> Result<PathBuf, ApiError>
where
    F: FnOnce(&mut Map<String, Value>) -> Result<(), ApiError>,
{
    let _guard = CONFIG_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = target_file(dir);
    let existing_text = std::fs::read_to_string(&path).ok();
    let mut document = match existing_text.as_deref() {
        Some(text) => parse_document(text)?,
        None => Map::new(),
    };
    edit(&mut document)?;
    if let Some(prev) = existing_text.as_deref() {
        let _ = history::save_backup(dir, revision, reason, prev);
    }
    write_document(&path, &document)?;
    Ok(path)
}

fn write_raw_text(
    dir: &std::path::Path,
    revision: u64,
    reason: &str,
    content: &str,
) -> Result<PathBuf, ApiError> {
    let _guard = CONFIG_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let path = target_file(dir);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|error| {
            ApiError::internal(format!(
                "create config directory {}: {error}",
                parent.display()
            ))
        })?;
    }
    if let Ok(prev) = std::fs::read_to_string(&path) {
        let _ = history::save_backup(dir, revision, reason, &prev);
    }
    atomic_write(&path, content.as_bytes())?;
    Ok(path)
}

pub(crate) fn target_file(dir: &std::path::Path) -> PathBuf {
    if dir.join("escape.jsonc").is_file() {
        return dir.join("escape.jsonc");
    }
    if dir.join("escape.json").is_file() {
        return dir.join("escape.json");
    }
    dir.join("escape.jsonc")
}

pub(crate) fn global_dir() -> PathBuf {
    global_dir_from(cfg!(windows), |key| std::env::var_os(key))
}

/// Resolves the global config directory.
///
/// Order: `ESCAPE_CONFIG_DIR` → `XDG_CONFIG_HOME/escape-agent` → (Windows)
/// `APPDATA/escape-agent` → `HOME/.config/escape-agent` →
/// `USERPROFILE/.config/escape-agent` → `.escape-agent`.
pub(crate) fn global_dir_from<F>(windows: bool, var: F) -> PathBuf
where
    F: Fn(&str) -> Option<std::ffi::OsString>,
{
    if let Some(dir) = var("ESCAPE_CONFIG_DIR") {
        return PathBuf::from(dir);
    }
    if let Some(dir) = var("XDG_CONFIG_HOME") {
        return PathBuf::from(dir).join("escape-agent");
    }
    if windows && let Some(dir) = var("APPDATA") {
        return PathBuf::from(dir).join("escape-agent");
    }
    if let Some(home) = var("HOME") {
        return PathBuf::from(home).join(".config/escape-agent");
    }
    if windows && let Some(home) = var("USERPROFILE") {
        return PathBuf::from(home).join(".config/escape-agent");
    }
    PathBuf::from(".escape-agent")
}

pub(crate) fn write_dir(state: &AppState) -> PathBuf {
    state
        .config()
        .and_then(|config| config.global_config_dir())
        .unwrap_or_else(global_dir)
}
