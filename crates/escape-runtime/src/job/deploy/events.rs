//! Deploy phase persistence, durable mission-ledger `deploy.phase` events and
//! ephemeral SSE `job.deploy.phase` publication (`docs/34` §6.2.1, §8.2).

use escape_store::{DeployPhaseUpdate, DeployRunRow, NewMissionEvent, Store};
use escape_types::payload::{DeployPhasePayload, EventPayload};
use escape_types::{DeployPhase, EventEnvelope, EventId, EventLocation, now_millis};

use crate::runtime::EventSink;

/// Persists a phase transition on `deploy_run`, then mirrors it into the
/// mission ledger (`deploy.phase`, ledger-only) and the ephemeral SSE bus
/// (`job.deploy.phase`). Returns `false` when the row does not exist.
#[allow(clippy::too_many_arguments)]
pub(super) async fn persist_and_emit(
    store: &Store,
    sink: Option<&dyn EventSink>,
    job_id: &str,
    service_id: &str,
    session_id: Option<&str>,
    directory: &str,
    phase: DeployPhase,
    error: Option<&str>,
    previous_target_path: Option<&str>,
    rollback_path: Option<&str>,
    artifact_digest: Option<&str>,
) -> Result<bool, escape_store::StoreError> {
    let updated = store
        .update_deploy_phase(
            job_id,
            DeployPhaseUpdate {
                phase,
                error: error.map(str::to_owned),
                previous_target_path: previous_target_path.map(str::to_owned),
                rollback_path: rollback_path.map(str::to_owned),
                artifact_digest: artifact_digest.map(str::to_owned),
                updated: now_millis(),
            },
        )
        .await?;
    if updated.is_none() {
        return Ok(false);
    }
    emit_notifications(
        store, sink, job_id, service_id, session_id, directory, phase, error,
    )
    .await;
    Ok(true)
}

/// Emits the ledger and ephemeral SSE records for an already-persisted phase.
#[allow(clippy::too_many_arguments)]
pub(super) async fn emit_notifications(
    store: &Store,
    sink: Option<&dyn EventSink>,
    job_id: &str,
    service_id: &str,
    session_id: Option<&str>,
    directory: &str,
    phase: DeployPhase,
    error: Option<&str>,
) {
    let payload = DeployPhasePayload {
        job_id: job_id.to_owned(),
        service_id: service_id.to_owned(),
        phase,
        error: error.map(str::to_owned),
    };
    append_ledger(store, session_id, &payload).await;
    if let Some(sink) = sink {
        let mut envelope = EventEnvelope::now("job.deploy.phase", payload.data());
        if !directory.is_empty() {
            envelope.location = Some(EventLocation {
                directory: directory.to_owned(),
            });
        }
        sink.publish(envelope);
    }
}

async fn append_ledger(store: &Store, session_id: Option<&str>, payload: &DeployPhasePayload) {
    let Some(session_id) = session_id.filter(|session| !session.trim().is_empty()) else {
        return;
    };
    let Ok(Some(node)) = store.session_node(session_id).await else {
        return;
    };
    let Ok(Some(mission)) = store.active_mission(&node.root_id).await else {
        return;
    };
    let event = NewMissionEvent {
        id: EventId::new().into_inner(),
        kind: "deploy.phase".to_owned(),
        created: now_millis(),
        session_id: Some(session_id.to_owned()),
        actor_session_id: None,
        repo_root: None,
        snapshot_hash: None,
        data: payload.data(),
    };
    if let Err(error) = store.append_mission_event(&mission.id, event).await {
        tracing::warn!(session = %session_id, %error, "failed to append deploy.phase ledger event");
    }
}

/// Upserts the initial `pending` row when a deploy job was enqueued directly
/// without the HTTP route having created one.
pub(super) async fn ensure_row(store: &Store, row: &DeployRunRow) -> Result<(), String> {
    if store
        .get_deploy_run(&row.id)
        .await
        .map_err(|error| format!("deploy_run read failed: {error}"))?
        .is_some()
    {
        return Ok(());
    }
    store
        .save_deploy_run(row.clone())
        .await
        .map_err(|error| format!("deploy_run insert failed: {error}"))
}
