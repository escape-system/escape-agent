
#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use escape_jobs::{Job, JobKind, JobState};

    use super::{TimeoutAction, format_terminal_job, timeout_action};

    #[test]
    fn a_live_shared_run_keeps_running() {
        assert_eq!(timeout_action(true), TimeoutAction::KeepRunning);
    }

    #[test]
    fn the_last_interested_party_stops_the_run() {
        assert_eq!(timeout_action(false), TimeoutAction::Stopped);
    }

    #[test]
    fn terminal_job_metadata_includes_queue_wait_run_duration_and_subscribed() {
        let job = Job {
            id: "job_42".to_owned(),
            kind: JobKind::Command,
            lane: "cargo:/repo".to_owned(),
            command: "cargo check".to_owned(),
            cwd: PathBuf::from("/repo"),
            priority: 0,
            owner_session: None,
            notify_session_id: None,
            notify_on_finish: false,
            prompt: None,
            reason: None,
            label: None,
            state: JobState::Succeeded { exit: 0 },
            depends_on: Vec::new(),
            parent_job_id: None,
            merged_into: None,
            merged_from: Vec::new(),
            schedule: None,
            run_count: 1,
            queued_ms: 1_000,
            started_ms: Some(15_500),
            finished_ms: Some(20_000),
            output_path: None,
            tree_rev: None,
            subscribers: Vec::new(),
            metadata: None,
        };
        let result = format_terminal_job(&job, true).expect("terminal result");
        let meta = result.metadata.expect("metadata");
        assert_eq!(meta["queueWaitMs"], 14_500);
        assert_eq!(meta["runDurationMs"], 4_500);
        assert_eq!(meta["subscribed"], true);
    }
}
