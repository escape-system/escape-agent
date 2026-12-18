use escape_store::{DeployPhaseUpdate, DeployRunRow, Store};
use escape_types::DeployPhase;
use tempfile::TempDir;

fn run_row(id: &str, phase: DeployPhase, created: i64) -> DeployRunRow {
    DeployRunRow {
        id: id.to_owned(),
        service_id: "api".to_owned(),
        repo_id: "escape".to_owned(),
        artifact_path: "/work/target/release/escape".to_owned(),
        target_path: "/work/var/lib/escape/escape".to_owned(),
        artifact_digest: String::new(),
        previous_target_path: None,
        rollback_path: None,
        phase,
        error: None,
        created,
        updated: created,
    }
}

#[tokio::test]
async fn save_get_update_round_trip_and_optional_fields() {
    let store = Store::open_memory().await.expect("memory store");
    let pending = run_row("job_deploy_1", DeployPhase::Pending, 1_000);
    store.save_deploy_run(pending.clone()).await.expect("save");
    assert_eq!(
        store.get_deploy_run("job_deploy_1").await.expect("get"),
        Some(pending)
    );
    assert_eq!(
        store.get_deploy_run("job_missing").await.expect("missing"),
        None
    );

    // staging: phase/error/updated written; optional fields stay untouched.
    let staged_phase = store
        .update_deploy_phase(
            "job_deploy_1",
            DeployPhaseUpdate {
                phase: DeployPhase::Staging,
                error: None,
                previous_target_path: None,
                rollback_path: None,
                artifact_digest: None,
                updated: 1_100,
            },
        )
        .await
        .expect("update staging")
        .expect("row exists");
    assert_eq!(staged_phase.phase, DeployPhase::Staging);
    assert_eq!(staged_phase.updated, 1_100);
    assert!(staged_phase.artifact_digest.is_empty());
    assert!(staged_phase.previous_target_path.is_none());

    // staged: record the digest.
    let staged = store
        .update_deploy_phase(
            "job_deploy_1",
            DeployPhaseUpdate {
                phase: DeployPhase::Staged,
                error: None,
                previous_target_path: None,
                rollback_path: None,
                artifact_digest: Some("sha256:abc123".to_owned()),
                updated: 1_200,
            },
        )
        .await
        .expect("update staged")
        .expect("row exists");
    assert_eq!(staged.phase, DeployPhase::Staged);
    assert_eq!(staged.artifact_digest, "sha256:abc123");

    // swapping: record backup/rollback paths while keeping the digest.
    let swapping = store
        .update_deploy_phase(
            "job_deploy_1",
            DeployPhaseUpdate {
                phase: DeployPhase::Swapping,
                error: None,
                previous_target_path: Some("/work/var/lib/escape/escape".to_owned()),
                rollback_path: Some("/work/var/lib/escape/escape.rollback".to_owned()),
                artifact_digest: None,
                updated: 1_300,
            },
        )
        .await
        .expect("update swapping")
        .expect("row exists");
    assert_eq!(swapping.phase, DeployPhase::Swapping);
    assert_eq!(swapping.artifact_digest, "sha256:abc123");
    assert_eq!(
        swapping.previous_target_path.as_deref(),
        Some("/work/var/lib/escape/escape")
    );
    assert_eq!(
        swapping.rollback_path.as_deref(),
        Some("/work/var/lib/escape/escape.rollback")
    );

    // later phase: None keeps previous optional fields.
    let rolling = store
        .update_deploy_phase(
            "job_deploy_1",
            DeployPhaseUpdate {
                phase: DeployPhase::RollingBack,
                error: Some("health check failed".to_owned()),
                previous_target_path: None,
                rollback_path: None,
                artifact_digest: None,
                updated: 1_400,
            },
        )
        .await
        .expect("update rolling back")
        .expect("row exists");
    assert_eq!(rolling.phase, DeployPhase::RollingBack);
    assert_eq!(rolling.error.as_deref(), Some("health check failed"));
    assert_eq!(
        rolling.rollback_path.as_deref(),
        Some("/work/var/lib/escape/escape.rollback")
    );

    // rolled_back with error cleared explicitly.
    let rolled = store
        .update_deploy_phase(
            "job_deploy_1",
            DeployPhaseUpdate {
                phase: DeployPhase::RolledBack,
                error: None,
                previous_target_path: None,
                rollback_path: None,
                artifact_digest: None,
                updated: 1_500,
            },
        )
        .await
        .expect("update rolled back")
        .expect("row exists");
    assert_eq!(rolled.phase, DeployPhase::RolledBack);
    assert!(rolled.error.is_none());
    assert_eq!(
        store.get_deploy_run("job_deploy_1").await.expect("get"),
        Some(rolled)
    );
}

#[tokio::test]
async fn save_upsert_replaces_existing_row_and_update_missing_is_none() {
    let store = Store::open_memory().await.expect("memory store");
    let mut row = run_row("job_1", DeployPhase::Pending, 10);
    store.save_deploy_run(row.clone()).await.expect("insert");
    row.phase = DeployPhase::Failed;
    row.error = Some("staging failed".to_owned());
    row.updated = 20;
    store.save_deploy_run(row.clone()).await.expect("upsert");
    assert_eq!(store.get_deploy_run("job_1").await.expect("get"), Some(row));
    assert_eq!(
        store.list_deploy_runs(None, 0).await.expect("list").len(),
        1
    );

    let missing = store
        .update_deploy_phase(
            "job_missing",
            DeployPhaseUpdate {
                phase: DeployPhase::Staged,
                error: None,
                previous_target_path: None,
                rollback_path: None,
                artifact_digest: None,
                updated: 30,
            },
        )
        .await
        .expect("update missing");
    assert!(missing.is_none());
    assert!(
        store
            .get_deploy_run("job_missing")
            .await
            .expect("get")
            .is_none()
    );
}

#[tokio::test]
async fn open_deploy_runs_filters_terminal_phases_and_orders_by_created() {
    let store = Store::open_memory().await.expect("memory store");
    for (index, phase) in DeployPhase::ALL.into_iter().enumerate() {
        let created = 1_000 - i64::try_from(index).unwrap() * 10;
        let id = format!("job_{index}");
        store
            .save_deploy_run(run_row(&id, phase, created))
            .await
            .expect("save");
    }
    // Same created timestamp tie-breaks by id ascending.
    store
        .save_deploy_run(run_row("job_tie_b", DeployPhase::Staging, 500))
        .await
        .expect("save tie b");
    store
        .save_deploy_run(run_row("job_tie_a", DeployPhase::Verifying, 500))
        .await
        .expect("save tie a");

    let open = store.open_deploy_runs().await.expect("open runs");
    let phases: Vec<DeployPhase> = open.iter().map(|row| row.phase).collect();
    assert_eq!(
        phases,
        vec![
            DeployPhase::Verifying,
            DeployPhase::Staging,
            DeployPhase::RollingBack,
            DeployPhase::Verifying,
            DeployPhase::Restarting,
            DeployPhase::Swapping,
            DeployPhase::Staged,
            DeployPhase::Staging,
            DeployPhase::Pending,
        ]
    );
    let ids: Vec<&str> = open.iter().map(|row| row.id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "job_tie_a",
            "job_tie_b",
            "job_8",
            "job_5",
            "job_4",
            "job_3",
            "job_2",
            "job_1",
            "job_0"
        ]
    );
    assert!(open.iter().all(|row| row.phase.is_open()));
    for terminal in [
        DeployPhase::Succeeded,
        DeployPhase::Failed,
        DeployPhase::RolledBack,
        DeployPhase::RollbackFailed,
    ] {
        assert!(open.iter().all(|row| row.phase != terminal));
    }
}

#[tokio::test]
async fn list_deploy_runs_orders_newest_first_filters_service_and_caps() {
    let store = Store::open_memory().await.expect("memory store");
    let mut first = run_row("job_a", DeployPhase::Pending, 100);
    first.service_id = "api".to_owned();
    let mut second = run_row("job_b", DeployPhase::Succeeded, 200);
    second.service_id = "web".to_owned();
    let mut third = run_row("job_c", DeployPhase::Failed, 300);
    third.service_id = "api".to_owned();
    for row in [first, second, third] {
        store.save_deploy_run(row).await.expect("save");
    }

    let all = store.list_deploy_runs(None, 0).await.expect("all");
    assert_eq!(
        all.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["job_c", "job_b", "job_a"]
    );
    let api = store.list_deploy_runs(Some("api"), 0).await.expect("api");
    assert_eq!(
        api.iter().map(|row| row.id.as_str()).collect::<Vec<_>>(),
        vec!["job_c", "job_a"]
    );
    let limited = store
        .list_deploy_runs(Some("api"), 1)
        .await
        .expect("limited");
    assert_eq!(limited.len(), 1);
    assert_eq!(limited[0].id, "job_c");
    let unknown = store
        .list_deploy_runs(Some("missing"), 0)
        .await
        .expect("unknown service");
    assert!(unknown.is_empty());
}

#[tokio::test]
async fn deploy_rows_persist_across_store_reopen() {
    let dir = TempDir::new().expect("temp dir");
    let path = dir.path().join("deploy.sqlite");
    let mut open_row = run_row("job_open", DeployPhase::Swapping, 1_000);
    open_row.artifact_digest = "sha256:deadbeef".to_owned();
    open_row.previous_target_path = Some("/live/old".to_owned());
    open_row.rollback_path = Some("/live/rollback".to_owned());
    let done_row = run_row("job_done", DeployPhase::Succeeded, 2_000);
    {
        let store = Store::open(&path).await.expect("open store");
        store
            .save_deploy_run(open_row.clone())
            .await
            .expect("save open");
        store
            .save_deploy_run(done_row.clone())
            .await
            .expect("save done");
    }
    // A fresh Store on the same database sees every committed row (the same
    // durability path used after kill -9 restart).
    let reopened = Store::open(&path).await.expect("reopen store");
    assert_eq!(
        reopened.get_deploy_run("job_open").await.expect("get open"),
        Some(open_row)
    );
    assert_eq!(
        reopened.get_deploy_run("job_done").await.expect("get done"),
        Some(done_row)
    );
    let open = reopened.open_deploy_runs().await.expect("open runs");
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].id, "job_open");
    let updated = reopened
        .update_deploy_phase(
            "job_open",
            DeployPhaseUpdate {
                phase: DeployPhase::Failed,
                error: Some("crash recovered".to_owned()),
                previous_target_path: None,
                rollback_path: None,
                artifact_digest: None,
                updated: 3_000,
            },
        )
        .await
        .expect("update")
        .expect("row exists");
    assert_eq!(updated.phase, DeployPhase::Failed);
    drop(reopened);
    let again = Store::open(&path).await.expect("reopen again");
    assert_eq!(
        again.get_deploy_run("job_open").await.expect("get"),
        Some(updated)
    );
    assert!(again.open_deploy_runs().await.expect("open").is_empty());
}

#[tokio::test]
async fn save_rejects_empty_required_fields() {
    let store = Store::open_memory().await.expect("memory store");
    for mutate in [
        |row: &mut DeployRunRow| row.id.clear(),
        |row: &mut DeployRunRow| row.service_id = "  ".to_owned(),
        |row: &mut DeployRunRow| row.repo_id.clear(),
        |row: &mut DeployRunRow| row.artifact_path.clear(),
        |row: &mut DeployRunRow| row.target_path = " ".to_owned(),
    ] {
        let mut row = run_row("job_invalid", DeployPhase::Pending, 1);
        mutate(&mut row);
        let error = store
            .save_deploy_run(row)
            .await
            .expect_err("empty field rejected");
        assert!(matches!(error, escape_store::StoreError::Invalid(_)));
    }
    assert!(
        store
            .get_deploy_run("job_invalid")
            .await
            .expect("get")
            .is_none()
    );
}
