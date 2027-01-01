
#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use escape_jobs::{Job, JobEvents, JobKind, JobState};
    use escape_store::{NewSession, Store};

    use super::BusJobEvents;

    fn job(id: &str, kind: JobKind) -> Job {
        Job {
            id: id.to_owned(),
            kind,
            lane: "deploy".to_owned(),
            command: "deploy api".to_owned(),
            cwd: std::path::PathBuf::from("/repo"),
            priority: 0,
            owner_session: Some("ses_cli_deploy".to_owned()),
            notify_session_id: Some("ses_cli_deploy".to_owned()),
            notify_on_finish: true,
            prompt: None,
            reason: None,
            label: Some("deploy api".to_owned()),
            state: JobState::Succeeded { exit: 0 },
            depends_on: Vec::new(),
            parent_job_id: None,
            merged_into: None,
            merged_from: Vec::new(),
            schedule: None,
            run_count: 0,
            queued_ms: 1,
            started_ms: Some(1),
            finished_ms: Some(2),
            output_path: None,
            tree_rev: None,
            subscribers: Vec::new(),
            metadata: None,
        }
    }

    #[tokio::test]
    async fn deploy_terminal_delivers_inbox_and_skips_compat_lane_events() {
        let root = tempfile::tempdir().expect("temp dir");
        let store = Arc::new(
            Store::open(root.path().join("db.sqlite"))
                .await
                .expect("store"),
        );
        store
            .create_session(NewSession {
                id: "ses_cli_deploy".to_owned(),
                parent_id: None,
                project_id: "prj_cli".to_owned(),
                directory: root.path().to_string_lossy().into_owned(),
                title: Some("cli deploy".to_owned()),
                agent: Some("engineer".to_owned()),
                model: None,
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            })
            .await
            .expect("session");
        let (bus, mut rx) = tokio::sync::broadcast::channel(64);
        let events = BusJobEvents::new(
            bus,
            root.path().to_string_lossy().into_owned(),
            Some(Arc::clone(&store)),
        );
        events.changed(&job("job_cli_deploy", JobKind::Deploy));
        let mut kinds = Vec::new();
        while let Ok(event) = rx.try_recv() {
            kinds.push(event.kind.clone());
        }
        assert!(kinds.iter().any(|kind| kind == "job.finished"), "{kinds:?}");
        assert!(
            !kinds.iter().any(|kind| kind.starts_with("lane.")),
            "deploy must not emit compat lane events: {kinds:?}"
        );
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let inbox = store.list_inbox("ses_cli_deploy").await.expect("inbox");
            if let Some(item) = inbox.first() {
                assert_eq!(item["type"], "synthetic", "{item}");
                assert_eq!(item["delivery"], "steer", "{item}");
                assert_eq!(item["payload"]["metadata"]["source"], "job", "{item}");
                assert_eq!(
                    item["payload"]["metadata"]["jobID"], "job_cli_deploy",
                    "{item}"
                );
                assert_eq!(item["payload"]["metadata"]["lane"], "deploy", "{item}");
                assert_eq!(item["payload"]["metadata"]["status"], "succeeded", "{item}");
                let text = item["payload"]["text"].as_str().unwrap_or_default();
                assert!(text.contains("<job-completed"), "{text}");
                assert!(text.contains("job_cli_deploy"), "{text}");
                break;
            }
            assert!(
                Instant::now() < deadline,
                "deploy notification never arrived"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let mut command = job("job_cli_cmd", JobKind::Command);
        command.notify_on_finish = false;
        events.changed(&command);
        let mut command_kinds = Vec::new();
        while let Ok(event) = rx.try_recv() {
            command_kinds.push(event.kind.clone());
        }
        assert!(
            command_kinds.iter().any(|kind| kind == "lane.finished"),
            "command compat event missing: {command_kinds:?}"
        );
        assert!(!command_kinds.iter().any(|kind| kind == "lane.held"));
    }

    #[tokio::test]
    async fn updated_silent_and_persist_sync_keep_fifo_order_without_events() {
        let root = tempfile::tempdir().expect("temp dir");
        let store = Arc::new(
            Store::open(root.path().join("db.sqlite"))
                .await
                .expect("store"),
        );
        store
            .create_session(NewSession {
                id: "ses_cli_deploy".to_owned(),
                parent_id: None,
                project_id: "prj_cli".to_owned(),
                directory: root.path().to_string_lossy().into_owned(),
                title: Some("fifo".to_owned()),
                agent: Some("engineer".to_owned()),
                model: None,
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            })
            .await
            .expect("session");
        let (bus, mut rx) = tokio::sync::broadcast::channel(64);
        let events = BusJobEvents::new(
            bus,
            root.path().to_string_lossy().into_owned(),
            Some(Arc::clone(&store)),
        );
        let mut queued = job("job_fifo", JobKind::Command);
        queued.state = JobState::Queued;
        events.updated_silent(&queued);

        let mut running = job("job_fifo", JobKind::Command);
        running.state = JobState::Running;
        events.updated_silent(&running);

        let succeeded = job("job_fifo", JobKind::Command);
        events.persist_sync(&succeeded).await.expect("persist_sync");

        assert!(
            rx.try_recv().is_err(),
            "updated_silent and persist_sync must not emit SSE events"
        );
        assert!(
            store
                .list_inbox("ses_cli_deploy")
                .await
                .expect("inbox")
                .is_empty(),
            "updated_silent and persist_sync must not deliver completion notifications"
        );
        let rows = store.jobs_all().await.expect("jobs_all");
        let saved: Job = serde_json::from_value(
            rows.into_iter()
                .find(|row| row["id"] == "job_fifo")
                .expect("saved job"),
        )
        .expect("decode job");
        assert!(matches!(saved.state, JobState::Succeeded { exit: 0 }));
    }

    #[tokio::test]
    async fn duplicate_terminal_changed_emits_and_notifies_once() {
        let root = tempfile::tempdir().expect("temp dir");
        let store = Arc::new(
            Store::open(root.path().join("db.sqlite"))
                .await
                .expect("store"),
        );
        store
            .create_session(NewSession {
                id: "ses_cli_deploy".to_owned(),
                parent_id: None,
                project_id: "prj_cli".to_owned(),
                directory: root.path().to_string_lossy().into_owned(),
                title: Some("dedup".to_owned()),
                agent: Some("engineer".to_owned()),
                model: None,
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            })
            .await
            .expect("session");
        let (bus, mut rx) = tokio::sync::broadcast::channel(64);
        let events = BusJobEvents::new(
            bus,
            root.path().to_string_lossy().into_owned(),
            Some(Arc::clone(&store)),
        );
        let cmd = job("job_dup_term", JobKind::Command);
        events.changed(&cmd);
        events.changed(&cmd);

        let mut job_finished = 0_usize;
        let mut lane_finished = 0_usize;
        while let Ok(event) = rx.try_recv() {
            match event.kind.as_str() {
                "job.finished" => job_finished += 1,
                "lane.finished" => lane_finished += 1,
                _ => {}
            }
        }
        assert_eq!(job_finished, 1, "duplicate terminal job.finished");
        assert_eq!(lane_finished, 1, "duplicate terminal lane.finished");

        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let inbox = store.list_inbox("ses_cli_deploy").await.expect("inbox");
            if !inbox.is_empty() {
                assert_eq!(inbox.len(), 1, "duplicate notification: {inbox:?}");
                break;
            }
            assert!(Instant::now() < deadline, "notification never arrived");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(
            store
                .list_inbox("ses_cli_deploy")
                .await
                .expect("inbox")
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn prompt_due_delivers_synthetic_steer_with_session_directory() {
        let root = tempfile::tempdir().expect("temp dir");
        let store = Arc::new(
            Store::open(root.path().join("db.sqlite"))
                .await
                .expect("store"),
        );
        let session_dir = root.path().join("worktree-a");
        let session_dir_str = session_dir.to_string_lossy().into_owned();
        store
            .create_session(NewSession {
                id: "ses_cli_deploy".to_owned(),
                parent_id: None,
                project_id: "prj_cli".to_owned(),
                directory: session_dir_str.clone(),
                title: Some("scheduled".to_owned()),
                agent: Some("engineer".to_owned()),
                model: None,
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            })
            .await
            .expect("session");
        let (bus, mut rx) = tokio::sync::broadcast::channel(64);
        let events = BusJobEvents::new(
            bus,
            root.path().join("host-root").to_string_lossy().into_owned(),
            Some(Arc::clone(&store)),
        );
        let mut scheduled = job("job_sched_1", JobKind::Prompt);
        scheduled.prompt = Some("check status".to_owned());
        scheduled.label = Some("hourly-check".to_owned());
        events.prompt_due(&scheduled, 2, 1_700_000_000_000);

        let deadline = Instant::now() + Duration::from_secs(10);
        let enqueued = loop {
            match tokio::time::timeout(Duration::from_millis(50), rx.recv()).await {
                Ok(Ok(event)) if event.kind == "session.inbox.enqueued" => break event,
                Ok(Ok(_)) | Err(_) => {}
                Ok(Err(error)) => panic!("bus error: {error}"),
            }
            assert!(
                Instant::now() < deadline,
                "session.inbox.enqueued never arrived"
            );
        };
        assert_eq!(
            enqueued.location.as_ref().map(|loc| loc.directory.as_str()),
            Some(session_dir_str.as_str())
        );
        let inbox = store.list_inbox("ses_cli_deploy").await.expect("inbox");
        let item = inbox.first().expect("scheduled inbox item");
        assert_eq!(item["type"], "synthetic", "{item}");
        assert_eq!(item["delivery"], "steer", "{item}");
        assert_eq!(
            item["payload"]["metadata"]["source"], "scheduled_job",
            "{item}"
        );
        assert_eq!(
            item["payload"]["metadata"]["jobID"], "job_sched_1",
            "{item}"
        );
        assert_eq!(item["payload"]["metadata"]["runNumber"], 2, "{item}");
    }
}
