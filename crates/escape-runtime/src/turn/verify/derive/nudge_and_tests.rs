
pub(in crate::turn) async fn record_verification_nudge(
    runtime: &Runtime,
    session_id: &str,
    directory: &str,
    state: &UnverifiedState,
) -> Option<u32> {
    const MAX_NUDGES: u32 = 2;
    let store = &runtime.inner.config.store;
    let count = store
        .nudge_count(
            session_id,
            &state.repo_root,
            &state.snapshot_hash,
            &state.blocker_key,
        )
        .await
        .unwrap_or(0);
    if count >= MAX_NUDGES {
        return None;
    }
    let next = count.saturating_add(1);
    let now = escape_types::now_millis();
    if let Err(error) = store
        .bump_nudge(
            session_id,
            &state.repo_root,
            &state.snapshot_hash,
            &state.blocker_key,
            next,
            now,
        )
        .await
    {
        tracing::warn!(session = %session_id, %error, "failed to bump verification nudge counter");
        return None;
    }
    let payload = escape_types::payload::VerificationNudge {
        session_id: session_id.to_owned(),
        repo_root: state.repo_root.clone(),
        snapshot_hash: state.snapshot_hash.clone(),
        blocker_key: state.blocker_key.clone(),
        count: next,
    };
    if let Err(error) = runtime.emit(session_id, directory, payload).await {
        tracing::warn!(session = %session_id, %error, "failed to emit verification nudge event");
        return None;
    }
    Some(next)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(status: VerifyStatus) -> escape_store::VerificationRecordRow {
        escape_store::VerificationRecordRow {
            id: "ver_1".to_owned(),
            created: 100,
            session_id: "ses_1".to_owned(),
            actor_agent: None,
            repo_root: "/repo".to_owned(),
            snapshot_hash: "snap".to_owned(),
            scope: "root".to_owned(),
            paths: None,
            command: "cargo check".to_owned(),
            recipe_id: None,
            job_id: None,
            tool_call_id: None,
            source: "shell".to_owned(),
            status: status.as_str().to_owned(),
            exit_code: Some(0),
            duration_ms: Some(10),
            failure_signature: None,
            event_id: None,
            mission_id: None,
        }
    }

    #[test]
    fn degraded_status_never_covers_files_and_keeps_distinct_signature() {
        assert!(!covers(&row(VerifyStatus::Degraded), "src/lib.rs"));
        assert!(covers(&row(VerifyStatus::Passed), "src/lib.rs"));
        assert_eq!(
            failure_signature(VerifyStatus::Degraded, Some(0), "cargo   check"),
            "degraded:exit=0:cmd=cargo check"
        );
        assert_ne!(
            failure_signature(VerifyStatus::Degraded, Some(0), "cargo check"),
            failure_signature(VerifyStatus::Failed, Some(0), "cargo check")
        );
    }

    #[test]
    fn blocker_key_stays_verbatim_when_short_and_hashes_when_large() {
        assert_eq!(
            build_blocker_key(&[], &[], &["src/main.rs".to_owned()]),
            "unverified:src/main.rs"
        );
        let many: Vec<String> = (0..40)
            .map(|idx| format!("crates/pkg/src/module_{idx:02}.rs"))
            .collect();
        let hashed = build_blocker_key(&[], &[], &many);
        assert!(hashed.starts_with("unverified:sha256:"), "{hashed}");
        assert_eq!(hashed.len(), "unverified:sha256:".len() + 64);
        assert_eq!(hashed, build_blocker_key(&[], &[], &many));
    }
}
