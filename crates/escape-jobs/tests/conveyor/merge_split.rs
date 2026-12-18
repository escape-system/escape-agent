use std::{sync::Arc, time::Duration};

use escape_jobs::{JobConfig, JobService, JobState, MergeRequest, SplitRequest};

use crate::support::{RecordingEvents, RecordingRunner, TestClock, new_cmd};

#[tokio::test]
async fn hold_merge_split_and_transparent_wait_work() {
    let clock = TestClock::new(10_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let svc = JobService::new(JobConfig::default(), runner.clone(), events.clone(), clock);

    let mut j1 = new_cmd("cargo test -p a");
    j1.hold = true;
    let id1 = svc.enqueue("cargo:repo".to_owned(), j1).await.expect("j1");

    let mut j2 = new_cmd("cargo test -p b");
    j2.hold = true;
    j2.owner_session = Some("ses_2".to_owned());
    j2.notify_session_id = Some("ses_2".to_owned());
    let id2 = svc.enqueue("cargo:repo".to_owned(), j2).await.expect("j2");

    assert!(runner.executed.lock().expect("exec").is_empty());

    // Merge two held jobs into a held compound job, then release it.
    let merged = svc
        .merge_jobs(MergeRequest {
            job_ids: vec![id1.clone(), id2.clone()],
            command: None,
            separator: None,
            priority: Some(5),
            owner_session: None,
            label: Some("merged-tests".to_owned()),
            hold: true,
        })
        .await
        .expect("merge");
    assert_eq!(merged.command, "cargo test -p a && cargo test -p b");
    assert_eq!(merged.priority, 5);
    assert!(matches!(merged.state, JobState::Held));
    assert!(merged.subscribers.contains(&"ses_1".to_owned()));
    assert!(merged.subscribers.contains(&"ses_2".to_owned()));

    // Waiter on original id1 follows Merged -> merged.id seamlessly when released.
    let waiter = svc.clone();
    let wait_handle = tokio::spawn(async move {
        waiter
            .wait(&id1, Duration::from_secs(2))
            .await
            .expect("merged wait")
    });
    svc.release(&merged.id).await.expect("release");
    let finished = wait_handle.await.expect("join");
    assert_eq!(finished.id, merged.id);
    assert!(matches!(finished.state, JobState::Succeeded { exit: 0 }));

    // Split a held job sequentially.
    let mut big = new_cmd("cargo fmt && cargo clippy && cargo test");
    big.hold = true;
    let big_id = svc
        .enqueue("cargo:repo".to_owned(), big)
        .await
        .expect("big");
    let children = svc
        .split_job(SplitRequest {
            job_id: big_id.clone(),
            commands: vec!["cargo fmt --check".to_owned(), "cargo clippy".to_owned()],
            sequential: true,
            priority: None,
            reason: Some("isolate failure".to_owned()),
        })
        .await
        .expect("split");
    assert_eq!(children.len(), 2);
    assert_eq!(children[1].depends_on, vec![children[0].id.clone()]);
    assert!(matches!(
        svc.job(&big_id).await.expect("parent").state,
        JobState::Cancelled
    ));
}

#[tokio::test]
async fn waiting_dependents_retarget_on_merge_and_split() {
    let clock = TestClock::new(30_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let svc = JobService::new(JobConfig::default(), runner, events, clock);

    // 1) Merge retargets existing WaitingDep dependent.
    let mut a = new_cmd("echo a");
    a.hold = true;
    let a_id = svc.enqueue("cargo:repo".to_owned(), a).await.expect("a");
    let mut b = new_cmd("echo b");
    b.hold = true;
    let b_id = svc.enqueue("cargo:repo".to_owned(), b).await.expect("b");
    let mut after_merge = new_cmd("echo after-merge");
    after_merge.depends_on = vec![a_id.clone()];
    let after_merge_id = svc
        .enqueue("default".to_owned(), after_merge)
        .await
        .expect("after_merge");

    let merged = svc
        .merge_jobs(MergeRequest {
            job_ids: vec![a_id, b_id],
            command: None,
            separator: None,
            priority: None,
            owner_session: None,
            label: None,
            hold: true,
        })
        .await
        .expect("merge");
    assert!(matches!(
        svc.job(&after_merge_id).await.expect("retargeted").state,
        JobState::WaitingDep { ref depends_on } if depends_on == std::slice::from_ref(&merged.id)
    ));
    svc.release(&merged.id).await.expect("release merged");
    let merged_dep_done = svc
        .wait(&after_merge_id, Duration::from_secs(2))
        .await
        .expect("after_merge done");
    assert!(matches!(
        merged_dep_done.state,
        JobState::Succeeded { exit: 0 }
    ));

    // 2) Split retargets existing WaitingDep dependent to split children.
    let mut parent = new_cmd("echo p1 && echo p2");
    parent.hold = true;
    let parent_id = svc
        .enqueue("cargo:repo".to_owned(), parent)
        .await
        .expect("parent");
    let mut after_split = new_cmd("echo after-split");
    after_split.depends_on = vec![parent_id.clone()];
    let after_split_id = svc
        .enqueue("default".to_owned(), after_split)
        .await
        .expect("after_split");
    let children = svc
        .split_job(SplitRequest {
            job_id: parent_id,
            commands: vec!["echo p1".to_owned(), "echo p2".to_owned()],
            sequential: true,
            priority: None,
            reason: None,
        })
        .await
        .expect("split");
    svc.release(&children[0].id)
        .await
        .expect("release first child");
    let split_dep_done = svc
        .wait(&after_split_id, Duration::from_secs(2))
        .await
        .expect("after_split done");
    assert!(matches!(
        split_dep_done.state,
        JobState::Succeeded { exit: 0 }
    ));
}
