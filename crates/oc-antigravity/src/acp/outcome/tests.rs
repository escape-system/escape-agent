use tempfile::tempdir;

use super::*;

fn write_test_session_db(profile: &Path, session_id: &str, steps: &[(i64, i64, &[u8])]) -> PathBuf {
    let dir = profile.join("antigravity-acp").join("conversations");
    std::fs::create_dir_all(&dir).expect("mkdir");
    let db_path = dir.join(format!("{session_id}.db"));
    let conn = Connection::open(&db_path).expect("sqlite open");
    conn.execute_batch(
        "CREATE TABLE steps (idx INTEGER PRIMARY KEY, step_type INTEGER NOT NULL, status INTEGER, step_payload BLOB);",
    )
    .expect("create table");
    for &(idx, step_type, payload) in steps {
        conn.execute(
            "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (?1, ?2, 3, ?3)",
            rusqlite::params![idx, step_type, payload],
        )
        .expect("insert step");
    }
    db_path
}

#[test]
fn classifies_quota_reset_delay_and_broken_thinking_signature() {
    let tmp = tempdir().expect("tempdir");
    write_test_session_db(tmp.path(), "sess_q", &[(0, 15, b"ok")]);
    let baseline = PromptOutcomeBaseline::capture(tmp.path(), "sess_q");

    let conn = Connection::open(tmp.path().join("antigravity-acp/conversations/sess_q.db"))
        .expect("reopen");
    conn.execute(
        "INSERT INTO steps (idx, step_type, status, step_payload) VALUES (1, 17, 3, ?1)",
        rusqlite::params![b"RESOURCE_EXHAUSTED (code 429): Too fast. Resets in 4m42s.".as_slice()],
    )
    .expect("insert error");
    let base_ms = parse_rfc3339_utc_ms("2026-06-01T10:00:00Z").expect("ts");
    let outcome = baseline
        .classify("refusal", Some(base_ms))
        .expect("classified");
    assert_eq!(outcome.kind, TurnFailureKind::QuotaExhausted);
    assert_eq!(outcome.reset_at.as_deref(), Some("2026-06-01T10:04:42Z"));
    assert_eq!(outcome.disposition, SessionDisposition::Reusable);

    write_test_session_db(
        tmp.path(),
        "sess_sig",
        &[(
            1,
            17,
            b"Error 400, Message: messages.2.content.0.thinking.signature: Field required, Status: INVALID_ARGUMENT",
        )],
    );
    let sig_baseline = PromptOutcomeBaseline {
        db_path: safe_session_db_path(tmp.path(), "sess_sig"),
        before_idx: 0,
    };
    let sig = sig_baseline
        .classify("end_turn", Some(base_ms))
        .expect("sig");
    assert_eq!(sig.kind, TurnFailureKind::InvalidThinkingSignature);
    assert_eq!(sig.disposition, SessionDisposition::Broken);
}

#[test]
fn classifies_validation_required_and_post_model_404_transient() {
    let tmp = tempdir().expect("tempdir");
    let body = r#"Error 403, Message: blocked, Status: PERMISSION_DENIED {"error":{"code":403,"status":"PERMISSION_DENIED","details":[{"@type":"type.googleapis.com/google.rpc.ErrorInfo","domain":"cloudcode-pa.googleapis.com","reason":"VALIDATION_REQUIRED","metadata":{"validation_url":"https://accounts.google.com/verify"}}]}}"#;
    write_test_session_db(tmp.path(), "sess_ver", &[(1, 17, body.as_bytes())]);
    let ver_base = PromptOutcomeBaseline {
        db_path: safe_session_db_path(tmp.path(), "sess_ver"),
        before_idx: 0,
    };
    let ver = ver_base.classify("end_turn", None).expect("validation");
    assert_eq!(ver.kind, TurnFailureKind::ValidationRequired);
    assert_eq!(
        ver.verification_url.as_deref(),
        Some("https://accounts.google.com/verify")
    );

    write_test_session_db(
        tmp.path(),
        "sess_404",
        &[
            (1, 15, b"partial answer"),
            (2, 17, b"Error 404, Message: edge blip, Status: NOT_FOUND"),
        ],
    );
    let base_404 = PromptOutcomeBaseline {
        db_path: safe_session_db_path(tmp.path(), "sess_404"),
        before_idx: 0,
    };
    let transient = base_404.classify("end_turn", None).expect("404 transient");
    assert_eq!(transient.kind, TurnFailureKind::TransientNotFound);
    assert!(transient.retryable);
    assert_eq!(transient.resume_with.as_deref(), Some("continue"));
}
