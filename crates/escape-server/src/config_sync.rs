//! Live config synchronization across server subsystems and SSE subscribers.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use escape_config::{ConfigReloadEvent, ConfigService};
use escape_types::{EventEnvelope, EventLocation};
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::AppState;

/// Apply `tools.search.*` defaults immediately to `escape-tools`.
pub fn apply_search_defaults(config: &ConfigService) {
    let search = config.tools_config().search;
    escape_tools::search_defaults::apply(escape_tools::search_defaults::SearchDefaults {
        include_gitignored: search.include_gitignored,
        include_hidden: search.include_hidden,
        code_intel_include_gitignored: search.code_intel_include_gitignored,
    });
}

/// Apply live config changes to every attached subsystem once.
pub async fn sync_once(state: &AppState, changed_keys: &[String]) {
    let Some(config) = state.config() else {
        return;
    };
    apply_search_defaults(config);

    let all = changed_keys.iter().any(|k| k == "all");
    let touched = |prefix: &str| {
        all || changed_keys
            .iter()
            .any(|k| k == prefix || k.starts_with(&format!("{prefix}.")))
    };

    if touched("lanes")
        && let Some(jobs) = state.jobs()
    {
        let merged = config.merged();
        if let Some(lanes_obj) = merged.get("lanes").and_then(Value::as_object) {
            let mut lanes = HashMap::new();
            for (k, v) in lanes_obj {
                if let Some(n) = v.as_u64() {
                    lanes.insert(k.clone(), usize::try_from(n.max(1)).unwrap_or(1));
                }
            }
            if !lanes.is_empty() {
                jobs.update_lanes(lanes).await;
            }
        }
    }

    if touched("observer")
        && let Some(observer) = state.observer()
    {
        let value = config
            .merged()
            .get("observer")
            .cloned()
            .unwrap_or_else(|| json!({}));
        match serde_json::from_value::<escape_observer::ObserverConfig>(value) {
            Ok(next) => observer.update_config(next),
            Err(error) => tracing::warn!(%error, "live observer config parse failed"),
        }
    }

    if touched("mcp")
        && let Some(mcp) = state.mcp()
        && let Err(error) = mcp.reconcile_config(config).await
    {
        tracing::warn!(%error, "live MCP config reconcile failed");
    }

    if (touched("providers") || touched("models"))
        && let Some(catalog_cell) = state.catalog_cell()
    {
        match crate::catalog_from_config(config) {
            Ok(catalog) => catalog_cell.replace(catalog),
            Err(error) => tracing::warn!(%error, "live catalog rebuild failed"),
        }
    }
}

/// Publish an ephemeral `config.updated` SSE event on the server bus.
pub fn publish_reload_event(state: &AppState, event: &ConfigReloadEvent) {
    let mut envelope = EventEnvelope::now(
        "config.updated",
        json!({
            "revision": event.revision,
            "changedKeys": event.changed_keys,
            "source": event.source,
            "at": event.at,
        }),
    );
    envelope.location = Some(EventLocation {
        directory: state.directory().to_string_lossy().into_owned(),
    });
    let _ = state.bus().send(Arc::new(envelope));
}

/// Spawn both the polling config watcher and the live subsystem sync task.
pub fn spawn_config_sync(state: AppState, stop: watch::Receiver<bool>) {
    let Some(config) = state.config().cloned() else {
        return;
    };
    apply_search_defaults(&config);
    let mut rx = config.subscribe();
    let _watcher = escape_config::watcher::spawn_watcher(
        Arc::clone(&config),
        Duration::from_millis(1500),
        stop.clone(),
    );
    let mut stop_rx = stop;
    tokio::spawn(async move {
        loop {
            tokio::select! {
                res = rx.recv() => {
                    match res {
                        Ok(event) => {
                            sync_once(&state, &event.changed_keys).await;
                            publish_reload_event(&state, &event);
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                            sync_once(&state, &["all".to_owned()]).await;
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    }
                }
                changed = stop_rx.changed() => {
                    if changed.is_err() || *stop_rx.borrow() {
                        break;
                    }
                }
            }
        }
    });
}
