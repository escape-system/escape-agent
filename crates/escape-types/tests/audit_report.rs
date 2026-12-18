//! Session Audit report wire shape (`docs/34-mission-runtime.md` §6.3, §8).

#![allow(clippy::too_many_lines)]

use std::collections::BTreeMap;

use escape_types::{
    AuditSeverity, AuditThresholds, AuditWarning, BackgroundAudit, ContextAudit,
    DEFAULT_AUDIT_JOB_LOCK_WAIT_MS, DEFAULT_AUDIT_POLICY_DENIAL_PATTERN,
    DEFAULT_AUDIT_VERIFY_NUDGE_LOOP, JobAudit, LockWaitAudit, LongestWaitAudit, ObserverAudit,
    ObserverRepairsAudit, PolicyAlternative, PolicyAudit, PolicyRecentAudit, ResourceAudit,
    SessionAuditReport, SessionTokensAudit, StepsAudit, TokensAudit, UnverifiedAudit, UsageAudit,
    VerificationRecentAudit, VerifyAudit,
};
use serde_json::{Value, json};

fn verification_recent(id: Option<&str>) -> VerificationRecentAudit {
    VerificationRecentAudit {
        id: id.map(str::to_owned),
        repo_root: "/work/repo".to_owned(),
        snapshot_hash: "sha256:abc".to_owned(),
        recipe_id: Some("verify-unit".to_owned()),
        command: "cargo test --workspace".to_owned(),
        status: "failed".to_owned(),
        exit_code: Some(101),
        duration_ms: Some(1250),
        created: 1_760_000_000_300,
    }
}

fn full_report() -> SessionAuditReport {
    SessionAuditReport {
        session_id: "ses_root".to_owned(),
        scope: "tree".to_owned(),
        generated: 1_760_000_009_000,
        policy: PolicyAudit {
            denials: 25,
            by_reason: BTreeMap::from([
                ("shell_search_builtin_deny".to_owned(), 9),
                ("complex_side_effect_denied".to_owned(), 6),
                ("permission_rule_denied".to_owned(), 10),
            ]),
            recent: vec![PolicyRecentAudit {
                reason_code: "shell_search_builtin_deny".to_owned(),
                action: "process.exec".to_owned(),
                resource: "rg foo".to_owned(),
                tool: Some("shell".to_owned()),
                alternative: Some(PolicyAlternative::tool(
                    "code_intel",
                    "Use structured search instead.",
                )),
                created: 1_760_000_000_100,
            }],
        },
        verify: VerifyAudit {
            nudges: 2,
            loops: 1,
            unverified: vec![UnverifiedAudit {
                repo_root: "/work/repo".to_owned(),
                snapshot_hash: "sha256:abc".to_owned(),
                files: vec!["src/lib.rs".to_owned()],
                failed_verifications: Some(vec![verification_recent(Some("ver_1"))]),
            }],
            recent: vec![verification_recent(Some("ver_1"))],
        },
        background: BackgroundAudit {
            requests: 3,
            noop_requests: 1,
            detached_waits: 1,
            foreground_waits: 0,
        },
        observer: ObserverAudit {
            cancellations: 2,
            repairs: ObserverRepairsAudit {
                notify: 1,
                steer: 1,
                requeue: 0,
                checkpoint: 1,
                cancel_tool: 1,
                restart_subagent: 1,
                interrupt: 0,
            },
            checkpoints: 4,
        },
        jobs: JobAudit {
            queued: 0,
            running: 1,
            failed: 1,
            succeeded: 5,
            lock_wait_ms: LockWaitAudit {
                total: 120_000,
                max: 60_000,
                p95: 60_000,
            },
            longest_wait: Some(LongestWaitAudit {
                job_id: "job_1".to_owned(),
                lane: "cargo:main".to_owned(),
                waited_ms: 60_000,
            }),
        },
        usage: UsageAudit {
            steps: StepsAudit {
                total: 180,
                per_session: BTreeMap::from([
                    ("ses_child".to_owned(), 60),
                    ("ses_root".to_owned(), 120),
                ]),
                extensions: 2,
                limit_hits: 1,
            },
            tokens: TokensAudit {
                input: 1_370_000,
                output: 42_000,
                by_session: BTreeMap::from([
                    (
                        "ses_child".to_owned(),
                        SessionTokensAudit {
                            input: 470_000,
                            output: 12_000,
                        },
                    ),
                    (
                        "ses_root".to_owned(),
                        SessionTokensAudit {
                            input: 900_000,
                            output: 30_000,
                        },
                    ),
                ]),
            },
            context: ContextAudit {
                compactions: 3,
                peak_tokens: 142_000,
            },
        },
        resources: ResourceAudit {
            disk_free_bytes: Some(96_636_764_160),
            ram_available_bytes: Some(4_294_967_296),
            active_target_dirs: Some(vec!["/root/escape-agent/target".to_owned()]),
        },
        warnings: vec![
            AuditWarning::new(
                "policy_denial_pattern",
                AuditSeverity::Warn,
                "10 denials share reason permission_rule_denied",
                Some(10),
            ),
            AuditWarning::new(
                "resources_low",
                AuditSeverity::Critical,
                "free disk below budget",
                None,
            ),
        ],
    }
}

#[test]
fn full_report_serializes_camel_case_with_acronyms_and_omits_nothing_required() {
    let report = full_report();
    let json = serde_json::to_value(&report).expect("serialize report");
    assert_eq!(json["sessionID"], "ses_root");
    assert_eq!(json["scope"], "tree");
    assert_eq!(json["generated"], 1_760_000_009_000_i64);
    assert_eq!(json["policy"]["denials"], 25);
    assert_eq!(json["policy"]["byReason"]["shell_search_builtin_deny"], 9);
    assert_eq!(
        json["policy"]["recent"][0],
        json!({
            "reasonCode": "shell_search_builtin_deny",
            "action": "process.exec",
            "resource": "rg foo",
            "tool": "shell",
            "alternative": {
                "kind": "tool",
                "description": "Use structured search instead.",
                "tool": "code_intel"
            },
            "created": 1_760_000_000_100_i64
        })
    );
    let verify_recent = &json["verify"]["recent"][0];
    assert_eq!(verify_recent["id"], "ver_1");
    assert_eq!(verify_recent["repoRoot"], "/work/repo");
    assert_eq!(verify_recent["snapshotHash"], "sha256:abc");
    assert_eq!(verify_recent["recipeID"], "verify-unit");
    assert_eq!(verify_recent["command"], "cargo test --workspace");
    assert_eq!(verify_recent["status"], "failed");
    assert_eq!(verify_recent["exitCode"], 101);
    assert_eq!(verify_recent["durationMs"], 1250);
    assert_eq!(verify_recent["created"], 1_760_000_000_300_i64);
    assert_eq!(
        json["verify"]["unverified"][0]["failedVerifications"][0],
        *verify_recent
    );
    assert_eq!(json["background"]["requests"], 3);
    assert_eq!(json["background"]["noopRequests"], 1);
    assert_eq!(json["background"]["detachedWaits"], 1);
    assert_eq!(json["background"]["foregroundWaits"], 0);
    assert_eq!(json["observer"]["cancellations"], 2);
    assert_eq!(json["observer"]["repairs"]["cancelTool"], 1);
    assert_eq!(json["observer"]["repairs"]["restartSubagent"], 1);
    assert_eq!(json["observer"]["repairs"]["interrupt"], 0);
    assert_eq!(json["jobs"]["lockWaitMs"]["p95"], 60_000);
    assert_eq!(
        json["jobs"]["longestWait"],
        json!({"jobID": "job_1", "lane": "cargo:main", "waitedMs": 60_000})
    );
    assert_eq!(json["usage"]["steps"]["perSession"]["ses_root"], 120);
    assert_eq!(json["usage"]["steps"]["limitHits"], 1);
    assert_eq!(
        json["usage"]["tokens"]["bySession"]["ses_child"]["input"],
        470_000
    );
    assert_eq!(json["usage"]["context"]["peakTokens"], 142_000);
    assert_eq!(json["resources"]["diskFreeBytes"], 96_636_764_160_u64);
    assert_eq!(json["resources"]["ramAvailableBytes"], 4_294_967_296_u64);
    assert_eq!(
        json["resources"]["activeTargetDirs"][0],
        "/root/escape-agent/target"
    );
    assert_eq!(
        json["warnings"][0],
        json!({
            "code": "policy_denial_pattern",
            "severity": "warn",
            "message": "10 denials share reason permission_rule_denied",
            "count": 10
        })
    );
    assert_eq!(json["warnings"][1]["severity"], "critical");
    assert!(json["warnings"][1].get("count").is_none());
    assert!(!json.to_string().contains("null"));

    let round_trip: SessionAuditReport = serde_json::from_value(json).expect("decode report");
    assert_eq!(round_trip, report);
}

#[test]
fn optional_fields_are_omitted_not_null() {
    let report = SessionAuditReport {
        session_id: "ses_min".to_owned(),
        scope: "session".to_owned(),
        generated: 42,
        policy: PolicyAudit {
            denials: 1,
            by_reason: BTreeMap::from([("permission_rule_denied".to_owned(), 1)]),
            recent: vec![PolicyRecentAudit {
                reason_code: "permission_rule_denied".to_owned(),
                action: "fs.write".to_owned(),
                resource: "docs/a.md".to_owned(),
                tool: None,
                alternative: None,
                created: 10,
            }],
        },
        verify: VerifyAudit {
            nudges: 0,
            loops: 0,
            unverified: vec![UnverifiedAudit {
                repo_root: "/repo".to_owned(),
                snapshot_hash: "sha:empty".to_owned(),
                files: Vec::new(),
                failed_verifications: None,
            }],
            recent: vec![VerificationRecentAudit {
                id: None,
                repo_root: "/repo".to_owned(),
                snapshot_hash: "sha:empty".to_owned(),
                recipe_id: None,
                command: "cargo check".to_owned(),
                status: "passed".to_owned(),
                exit_code: None,
                duration_ms: None,
                created: 11,
            }],
        },
        background: BackgroundAudit::default(),
        observer: ObserverAudit::default(),
        jobs: JobAudit {
            queued: 1,
            running: 0,
            failed: 0,
            succeeded: 0,
            lock_wait_ms: LockWaitAudit::default(),
            longest_wait: None,
        },
        usage: UsageAudit::default(),
        resources: ResourceAudit::default(),
        warnings: vec![AuditWarning::new(
            "verify_nudge_loop",
            AuditSeverity::Warn,
            "loop",
            None,
        )],
    };
    let json = serde_json::to_value(&report).expect("serialize minimal");
    assert!(json["policy"]["recent"][0].get("tool").is_none());
    assert!(json["policy"]["recent"][0].get("alternative").is_none());
    assert!(json["verify"]["recent"][0].get("id").is_none());
    assert!(json["verify"]["recent"][0].get("recipeID").is_none());
    assert!(json["verify"]["recent"][0].get("exitCode").is_none());
    assert!(json["verify"]["recent"][0].get("durationMs").is_none());
    assert!(
        json["verify"]["unverified"][0]
            .get("failedVerifications")
            .is_none()
    );
    assert!(json["jobs"].get("longestWait").is_none());
    assert!(json["resources"].get("diskFreeBytes").is_none());
    assert!(json["resources"].get("ramAvailableBytes").is_none());
    assert!(json["resources"].get("activeTargetDirs").is_none());
    assert!(json["warnings"][0].get("count").is_none());
    assert_eq!(json["resources"], json!({}));
    assert!(!json.to_string().contains("null"));
    let round_trip: SessionAuditReport = serde_json::from_value(json).expect("decode minimal");
    assert_eq!(round_trip, report);
}

#[test]
fn maps_serialize_in_deterministic_sorted_order() {
    let mut report = full_report();
    report.policy.by_reason = BTreeMap::from([
        ("z_deny".to_owned(), 1),
        ("a_deny".to_owned(), 2),
        ("m_deny".to_owned(), 3),
    ]);
    let text = serde_json::to_string(&report).expect("serialize report");
    let a = text.find("a_deny").expect("a_deny");
    let m = text.find("m_deny").expect("m_deny");
    let z = text.find("z_deny").expect("z_deny");
    assert!(a < m && m < z, "BTreeMap order is deterministic: {text}");
    assert!(text.contains("\"perSession\":{\"ses_child\":60,\"ses_root\":120}"));
    assert!(text.contains(
        "\"bySession\":{\"ses_child\":{\"input\":470000,\"output\":12000},\
         \"ses_root\":{\"input\":900000,\"output\":30000}}"
    ));
    let value: Value = serde_json::from_str(&text).expect("json");
    assert_eq!(value["sessionID"], "ses_root");
}

#[test]
fn thresholds_have_documented_defaults_and_overrides() {
    let defaults = AuditThresholds::default();
    assert_eq!(defaults.verify_nudge_loop, 3);
    assert_eq!(defaults.policy_denial_pattern, 3);
    assert_eq!(defaults.job_lock_wait_ms, 60_000);
    assert_eq!(DEFAULT_AUDIT_VERIFY_NUDGE_LOOP, 3);
    assert_eq!(DEFAULT_AUDIT_POLICY_DENIAL_PATTERN, 3);
    assert_eq!(DEFAULT_AUDIT_JOB_LOCK_WAIT_MS, 60_000);

    let json = serde_json::to_value(defaults).expect("serialize thresholds");
    assert_eq!(
        json,
        json!({
            "verifyNudgeLoop": 3,
            "policyDenialPattern": 3,
            "jobLockWaitMs": 60_000
        })
    );
    let partial: AuditThresholds =
        serde_json::from_value(json!({"jobLockWaitMs": 1_000})).expect("partial thresholds");
    assert_eq!(partial.job_lock_wait_ms, 1_000);
    assert_eq!(partial.verify_nudge_loop, 3);
    assert_eq!(partial.policy_denial_pattern, 3);

    let custom = AuditThresholds::default()
        .with_verify_nudge_loop(5)
        .with_policy_denial_pattern(4)
        .with_job_lock_wait_ms(2_000);
    assert_eq!(custom.verify_nudge_loop, 5);
    assert_eq!(custom.policy_denial_pattern, 4);
    assert_eq!(custom.job_lock_wait_ms, 2_000);
    assert_eq!(
        serde_json::from_value::<AuditThresholds>(serde_json::to_value(custom).unwrap()).unwrap(),
        custom
    );
}

#[test]
fn audit_severity_serializes_lowercase() {
    assert_eq!(
        serde_json::to_value(AuditSeverity::Warn).unwrap(),
        json!("warn")
    );
    assert_eq!(
        serde_json::to_value(AuditSeverity::Critical).unwrap(),
        json!("critical")
    );
    assert_eq!(AuditSeverity::Warn.as_str(), "warn");
    assert_eq!(AuditSeverity::Critical.as_str(), "critical");
    assert_eq!(
        serde_json::from_value::<AuditSeverity>(json!("critical")).unwrap(),
        AuditSeverity::Critical
    );
    assert!(serde_json::from_value::<AuditSeverity>(json!("info")).is_err());
}
