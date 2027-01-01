use std::sync::Arc;

use escape_server::AppState;
use tokio_util::sync::CancellationToken;

use super::sync::{RefreshOutcome, is_discovery_due, run_catalog_refresh_sync};

pub(in crate::bootstrap) fn spawn_catalog_refresh_loop(
    cell: Arc<escape_llm::CatalogCell>,
    state: AppState,
    shutdown: CancellationToken,
) {
    tokio::spawn(async move {
        let mut first = true;
        let mut conditional = false;
        let mut last_full = std::time::Instant::now();
        let mut last_discovery: Option<std::time::Instant> = None;
        loop {
            let delay = if first {
                escape_llm::catalog::refresh::BOOT_DELAY
            } else if conditional {
                escape_llm::catalog::refresh::CONDITIONAL_REFRESH_INTERVAL
            } else {
                escape_llm::catalog::refresh::REFRESH_INTERVAL
            };
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = shutdown.cancelled() => break,
            }
            let now = std::time::Instant::now();
            let force_full =
                first || last_full.elapsed() >= escape_llm::catalog::refresh::REFRESH_INTERVAL;
            let discovery_due = is_discovery_due(last_discovery, now);
            let outcome = refresh_catalog_once(&cell, &state, force_full, discovery_due).await;
            if force_full {
                last_full = std::time::Instant::now();
            }
            if outcome.ran_discovery {
                last_discovery = Some(std::time::Instant::now());
            }
            if let Some(value) = outcome.conditional {
                conditional = value;
            }
            first = false;
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            escape_alloc::purge_idle_memory();
        }
    });
}

async fn refresh_catalog_once(
    cell: &Arc<escape_llm::CatalogCell>,
    state: &AppState,
    force_full: bool,
    discovery_due: bool,
) -> RefreshOutcome {
    let models_url = escape_llm::catalog::refresh::models_url();
    let credentials = match state.store() {
        Some(store) => store.list_credentials().await.unwrap_or_else(|error| {
            tracing::debug!(%error, "credentials unavailable for provider discovery");
            Vec::new()
        }),
        None => Vec::new(),
    };
    let config = state.config().cloned();
    let antigravity = state.antigravity().cloned();
    let antigravity_acp = state.antigravity_acp().cloned();
    let cell_for_thread = Arc::clone(cell);

    let (done_tx, done_rx) = tokio::sync::oneshot::channel();
    let Ok(handle) = std::thread::Builder::new()
        .name("catalog-refresh".to_owned())
        .spawn(move || {
            struct DoneNotify(Option<tokio::sync::oneshot::Sender<()>>);
            impl Drop for DoneNotify {
                fn drop(&mut self) {
                    if let Some(tx) = self.0.take() {
                        let _ = tx.send(());
                    }
                }
            }
            let _notify = DoneNotify(Some(done_tx));
            let outcome = run_catalog_refresh_sync(
                &cell_for_thread,
                &models_url,
                &credentials,
                config.as_deref(),
                antigravity.as_deref(),
                antigravity_acp.as_deref(),
                force_full,
                discovery_due,
            );
            escape_alloc::purge_idle_memory();
            outcome
        })
    else {
        return RefreshOutcome::default();
    };

    let _ = done_rx.await;
    while !handle.is_finished() {
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let outcome = handle.join().ok().unwrap_or_default();
    escape_llm::catalog::gc_interned_strings();
    escape_alloc::purge_idle_memory();
    if outcome.published {
        state.publish(escape_types::EventEnvelope::now(
            "models-dev.refreshed",
            serde_json::json!({}),
        ));
    }
    outcome
}
