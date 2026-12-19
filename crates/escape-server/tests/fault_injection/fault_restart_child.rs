//! Scenario 2 (child process): commits durable mission/checkpoint/verification/
//! inbox/queued-job/retry rows and parks until the parent sends SIGKILL.

use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use escape_jobs::JobKind;
use escape_store::{
    Delivery, NewEvent, NewInbox, NewMission, NewMissionEvent, NewSession, NewSessionTree, Store,
    StoredCheckpoint,
};
use serde_json::json;

use crate::jobs_support::{stored_job, stored_retry_job};
use crate::support::path;

pub(crate) const CHILD_ENV: &str = "ESCAPE_FAULT_KILL_CHILD";
pub(crate) const DB_ENV: &str = "ESCAPE_FAULT_KILL_DB";
pub(crate) const WORK_ENV: &str = "ESCAPE_FAULT_KILL_WORK";
pub(crate) const MARKER_ENV: &str = "ESCAPE_FAULT_KILL_MARKER";
pub(crate) const SESSION: &str = "ses_fixture_sigkill";
pub(crate) const CHILD_SESSION: &str = "ses_fixture_sigkill_child";
pub(crate) const MISSION: &str = "mis_fixture_sigkill";
pub(crate) const CHECKPOINT: &str = "chk_fixture_sigkill";

pub(crate) struct KillChild {
    child: Child,
    reaped: bool,
}

impl KillChild {
    pub(crate) fn spawn(db: &Path, work: &Path, marker: &Path) -> Self {
        let exe = std::env::current_exe().expect("test executable");
        let child = Command::new(exe)
            .args([
                "--exact",
                "--test-threads",
                "1",
                "fault_restart_child::kill_child_entry",
            ])
            .env(CHILD_ENV, "1")
            .env(DB_ENV, db)
            .env(WORK_ENV, work)
            .env(MARKER_ENV, marker)
            .stdout(Stdio::null())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn kill child");
        Self {
            child,
            reaped: false,
        }
    }

    pub(crate) fn sigkill(&mut self) -> std::process::ExitStatus {
        let pid = self.child.id();
        #[cfg(unix)]
        {
            let alive = Command::new("kill")
                .args(["-0", &pid.to_string()])
                .status()
                .expect("kill -0");
            assert!(alive.success(), "child {pid} exited before SIGKILL");
            let status = Command::new("kill")
                .args(["-9", &pid.to_string()])
                .status()
                .expect("kill -9");
            assert!(status.success(), "kill -9 failed");
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            let status = Command::new("taskkill")
                .args(["/F", "/T", "/PID", &pid.to_string()])
                .creation_flags(0x0800_0000)
                .status()
                .expect("taskkill /F");
            assert!(status.success(), "taskkill /F failed");
        }
        let status = self.child.wait().expect("reap child");
        self.reaped = true;
        status
    }
}

impl Drop for KillChild {
    fn drop(&mut self) {
        if !self.reaped {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

#[tokio::test]
async fn kill_child_entry() {
    if std::env::var(CHILD_ENV).is_err() {
        return;
    }
    let db = PathBuf::from(std::env::var(DB_ENV).expect("db env"));
    let work = PathBuf::from(std::env::var(WORK_ENV).expect("work env"));
    let marker = PathBuf::from(std::env::var(MARKER_ENV).expect("marker env"));
    let store = Store::open(&db).await.expect("child store");
    store
        .create_session_with_tree(
            NewSession {
                id: SESSION.to_owned(),
                parent_id: None,
                project_id: "prj_fixture_kill".to_owned(),
                directory: path(&work),
                title: Some("sigkill mission".to_owned()),
                agent: Some("engineer".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: 1_700_000_000_000,
            },
            NewSessionTree {
                root_id: SESSION.to_owned(),
                depth: 0,
                role: "primary".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("child session");
    store
        .create_mission(
            NewMission {
                id: MISSION.to_owned(),
                root_session_id: SESSION.to_owned(),
                parent_mission_id: None,
                status: "active".to_owned(),
                objective: "survive kill -9".to_owned(),
                constraints: Vec::new(),
                capability_profile: json!({"version": 1, "grants": []}),
                budget: json!({"maxAutoExtensions": 2}),
                created: 1_700_000_000_000,
            },
            NewMissionEvent {
                id: "evt_fixture_mission_created".to_owned(),
                kind: "mission.created".to_owned(),
                created: 1_700_000_000_000,
                session_id: Some(SESSION.to_owned()),
                actor_session_id: None,
                repo_root: None,
                snapshot_hash: None,
                data: json!({
                    "missionID": MISSION,
                    "rootSessionID": SESSION,
                    "status": "active",
                    "objective": "survive kill -9",
                    "constraints": [],
                    "capabilityProfile": {"version": 1, "grants": []},
                    "budget": {"maxAutoExtensions": 2}
                }),
            },
        )
        .await
        .expect("child mission");
    store
        .insert_checkpoint(StoredCheckpoint {
            id: CHECKPOINT.to_owned(),
            mission_id: MISSION.to_owned(),
            session_id: SESSION.to_owned(),
            trigger: "turn.settle".to_owned(),
            step: Some(2),
            state: json!({
                "schemaVersion": 1,
                "trigger": "turn.settle",
                "missionID": MISSION,
                "objective": "survive kill -9",
                "plan": {"nodes": [], "currentNodeID": null},
                "capabilityProfile": {"version": 1, "grants": []},
                "budget": {"stepsUsed": 2, "stepCap": 8, "extensionsRemaining": 2},
                "repos": [],
                "checkpoints": [],
                "activeWaits": [],
                "constraints": [],
                "jobs": [],
                "children": []
            }),
            created: 1_700_000_001_000,
        })
        .await
        .expect("child checkpoint");
    for (id, kind, data, created) in [
        (
            "evt_fixture_mutation",
            "mutation.recorded",
            json!({
                "sessionID": SESSION,
                "tool": "write",
                "action": "fs.write",
                "repoRoot": path(&work),
                "snapshotHash": "fixture-snapshot",
                "files": ["src/main.rs"]
            }),
            1_700_000_002_000,
        ),
        (
            "evt_fixture_verification",
            "verification.recorded",
            json!({
                "sessionID": SESSION,
                "id": "ver_fixture_sigkill",
                "repoRoot": path(&work),
                "snapshotHash": "fixture-snapshot",
                "scope": "root",
                "command": "flock verify.lock cargo test",
                "source": "shell",
                "status": "passed",
                "exitCode": 0,
                "durationMs": 50
            }),
            1_700_000_003_000,
        ),
    ] {
        store
            .append_event(NewEvent {
                id: id.to_owned(),
                aggregate_id: SESSION.to_owned(),
                kind: kind.to_owned(),
                data,
                durable: true,
                version: 1,
                created,
            })
            .await
            .expect("child event");
    }
    store
        .create_session(NewSession {
            id: CHILD_SESSION.to_owned(),
            parent_id: None,
            project_id: "prj_fixture_kill".to_owned(),
            directory: path(&work),
            title: Some("sigkill sibling".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: 1_700_000_000_010,
        })
        .await
        .expect("child sibling session");
    store
        .enqueue(NewInbox {
            id: "msg_fixture_pending".to_owned(),
            session_id: CHILD_SESSION.to_owned(),
            kind: "user".to_owned(),
            payload: json!({"text": "pending inbox survives", "time": {"created": 1_700_000_004_000_i64}}),
            delivery: Delivery::Queue,
        })
        .await
        .expect("child inbox");
    let queued = stored_job(
        "job_fixture_queued",
        JobKind::Command,
        escape_jobs::JobState::Queued,
        SESSION,
        &work,
        1_700_000_004_000,
    );
    store
        .save_job(&serde_json::to_value(&queued).expect("queued json"))
        .await
        .expect("child queued job");
    let retry = stored_retry_job(
        "job_fixture_retry",
        CHILD_SESSION,
        &work,
        1_700_000_004_100,
        1_700_000_014_100,
        1,
    );
    store
        .save_job(&serde_json::to_value(&retry).expect("retry json"))
        .await
        .expect("child retry job");
    store
        .mark_session_busy(SESSION, escape_types::now_millis() + 10_000_000)
        .await
        .expect("child busy");
    std::fs::write(&marker, b"ready").expect("child marker");
    std::future::pending::<()>().await;
    panic!("child not killed");
}
