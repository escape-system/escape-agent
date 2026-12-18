//! Boot-time job source reading `job` and legacy `lane_ticket` rows from the store.

use std::sync::Arc;

use escape_jobs::{BoxFuture, JobRecord, RestoreError};
use escape_store::Store;

/// Boot-time [`escape_jobs::JobSource`] reading `job` + legacy `lane_ticket` rows.
#[derive(Debug, Clone)]
pub(crate) struct StoreJobSource {
    store: Arc<Store>,
}

impl StoreJobSource {
    pub(crate) fn new(store: Arc<Store>) -> Self {
        Self { store }
    }
}

impl escape_jobs::JobSource for StoreJobSource {
    fn load(&self) -> BoxFuture<'_, Result<Vec<JobRecord>, RestoreError>> {
        Box::pin(async move {
            let rows = self
                .store
                .jobs_all()
                .await
                .map_err(|error| RestoreError::Source(error.to_string()))?;
            rows.iter()
                .map(|row| {
                    serde_json::from_value(row.clone())
                        .map_err(|error| RestoreError::Source(error.to_string()))
                })
                .collect()
        })
    }
}
