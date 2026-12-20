use escape_types::{CapabilityAction, CapabilityGrant, CapabilityProfile};

use super::parse::{parse_shell_intents, parse_tool_intents};
use super::types::{
    CapabilityDelegationLayer, CapabilityIntent, EffectiveCapabilityProfile, is_core_action,
};
use serde_json::{Map, Value, json};

fn grant(action: &str, paths: Option<&[&str]>, commands: Option<&[&str]>) -> CapabilityGrant {
    CapabilityGrant {
        action: action.to_owned(),
        paths: paths.map(|p| p.iter().map(|s| (*s).to_owned()).collect()),
        commands: commands.map(|c| c.iter().map(|s| (*s).to_owned()).collect()),
    }
}

fn profile(grants: Vec<CapabilityGrant>, protected: Option<&[&str]>) -> CapabilityProfile {
    CapabilityProfile {
        version: 1,
        grants,
        protected_paths: protected.map(|p| p.iter().map(|s| (*s).to_owned()).collect()),
    }
}

fn map(value: &Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

#[test]
fn patch_symbol_edit_and_shell_intents_are_ast_and_path_aware() {
    let patch = map(&json!({
        "patchText": "*** Begin Patch\n*** Update File: docs/a.md\n@@\n-x\n+y\n*** End Patch\n"
    }));
    let intents = parse_tool_intents("patch", &patch, "/repo");
    assert_eq!(intents.len(), 1);
    assert_eq!(intents[0].action, CapabilityAction::FsWrite);
    assert_eq!(intents[0].path.as_deref(), Some("docs/a.md"));

    let symbol_preview = map(&json!({"operation": "preview", "symbol": "@crates/x.rs:10"}));
    let intents = parse_tool_intents("symbol_edit", &symbol_preview, "/repo");
    assert_eq!(intents[0].action, CapabilityAction::FsRead);
    assert_eq!(intents[0].path.as_deref(), Some("crates/x.rs"));
    let symbol_edit = map(&json!({"path": "crates/x.rs", "symbol": "foo"}));
    let intents = parse_tool_intents("symbol_edit", &symbol_edit, "/repo");
    assert_eq!(intents[0].action, CapabilityAction::FsWrite);

    let git_read = parse_shell_intents("git status --short", "/repo");
    assert_eq!(git_read[0].action, CapabilityAction::GitRead);
    let git_write = parse_shell_intents("env FOO=1 timeout 5 bash -lc 'git commit -m x'", "/repo");
    assert!(
        git_write
            .iter()
            .any(|intent| intent.action == CapabilityAction::FsWrite),
        "{git_write:?}"
    );
    let push = parse_shell_intents("git push origin main", "/repo");
    assert!(push.iter().any(|i| i.action == CapabilityAction::FsWrite));
    assert!(push.iter().any(|i| i.action == CapabilityAction::Network));
    let verify = parse_shell_intents("cargo test -p escape-tools", "/repo");
    assert_eq!(verify[0].action, CapabilityAction::Verify);
    let nested_rm = parse_shell_intents("xargs rm -f crates/other.txt", "/repo");
    assert!(
        nested_rm
            .iter()
            .any(|i| i.action == CapabilityAction::FsWrite
                && i.path.as_deref() == Some("crates/other.txt")),
        "{nested_rm:?}"
    );
    let network = parse_tool_intents(
        "webfetch",
        &map(&json!({"url": "https://example.com"})),
        "/repo",
    );
    assert_eq!(network[0].action, CapabilityAction::Network);
    let deploy = parse_tool_intents("job", &map(&json!({"action": "deploy"})), "/repo");
    assert_eq!(deploy[0].action, CapabilityAction::Deploy);
}

#[test]
fn profile_check_enforces_scope_protection_deploy_and_primary_core_exemption() {
    let base = profile(
        vec![
            grant("fs.write", Some(&["crates/**"]), None),
            grant("fs.read", None, None),
        ],
        Some(&["crates/secret/**"]),
    );
    let primary = EffectiveCapabilityProfile::new(
        "ses_root",
        "ses_root",
        Some("mis_1".into()),
        base.clone(),
        Vec::new(),
        true,
        true,
    );
    let write = |path: &str| {
        CapabilityIntent::new(CapabilityAction::FsWrite, path, Some(path.into()), None)
    };
    assert!(primary.check_intent("/repo", &write("crates/a.rs")).is_ok());
    let out = primary
        .check_intent("/repo", &write("docs/a.md"))
        .unwrap_err();
    assert!(
        out.message(CapabilityAction::FsWrite, "docs/a.md")
            .contains("outside")
    );
    let protected = primary
        .check_intent("/repo", &write("crates/secret/key.rs"))
        .unwrap_err();
    assert!(
        protected
            .message(CapabilityAction::FsWrite, "crates/secret/key.rs")
            .contains("protected")
    );
    let missing = primary
        .check_intent(
            "/repo",
            &CapabilityIntent::new(
                CapabilityAction::ProcessExec,
                "echo hi",
                None,
                Some("echo hi".into()),
            ),
        )
        .unwrap_err();
    assert!(
        missing
            .message(CapabilityAction::ProcessExec, "echo hi")
            .contains("not in the mission")
    );
    assert!(is_core_action(CapabilityAction::FsRead));
    // Primary core fs.read is exempt even when absent from a profile.
    let stripped = EffectiveCapabilityProfile::new(
        "ses_root",
        "ses_root",
        Some("mis_1".into()),
        profile(Vec::new(), None),
        Vec::new(),
        true,
        true,
    );
    assert!(
        stripped
            .check_intent(
                "/repo",
                &CapabilityIntent::new(
                    CapabilityAction::FsRead,
                    "hello.txt",
                    Some("hello.txt".into()),
                    None
                )
            )
            .is_ok()
    );
    let child = EffectiveCapabilityProfile::new(
        "ses_child",
        "ses_child",
        Some("mis_1".into()),
        base,
        Vec::new(),
        true,
        false,
    );
    assert!(
        child
            .check_intent(
                "/repo",
                &CapabilityIntent::new(
                    CapabilityAction::ProcessExec,
                    "echo",
                    None,
                    Some("echo".into())
                )
            )
            .is_err()
    );
}

#[test]
fn delegation_layers_intersect_action_and_scope() {
    let base = profile(
        vec![
            grant("fs.write", Some(&["crates/**"]), None),
            grant("fs.read", None, None),
        ],
        None,
    );
    let layers = vec![CapabilityDelegationLayer {
        session_id: "ses_child".into(),
        source_session_id: Some("ses_root".into()),
        grants: vec![grant("fs.write", Some(&["crates/escape-tools/**"]), None)],
    }];
    let effective = EffectiveCapabilityProfile::new(
        "ses_child",
        "ses_root",
        Some("mis_1".into()),
        base,
        layers,
        true,
        false,
    );
    assert_eq!(effective.grants.len(), 1);
    assert_eq!(effective.grants[0].action, "fs.write");
    assert_eq!(
        effective.grants[0].paths,
        Some(vec!["crates/escape-tools/**".to_owned()])
    );
    let introspect = |path: &str| {
        effective.check_intent(
            "/repo",
            &CapabilityIntent::new(CapabilityAction::FsWrite, path, Some(path.into()), None),
        )
    };
    assert!(introspect("crates/escape-tools/src/lib.rs").is_ok());
    assert!(introspect("crates/other/src/lib.rs").is_err());
    assert!(introspect("src/lib.rs").is_err());
    assert!(!effective.holds_action(CapabilityAction::ProcessExec));
    assert!(effective.holds_action(CapabilityAction::FsWrite));
}

#[test]
fn invalid_manifest_fails_closed_for_side_effects_and_deploy_while_allowing_reads() {
    use super::manifest::WorkspaceManifestPolicy;

    let base = profile(vec![grant("*", None, None)], None);
    let effective =
        EffectiveCapabilityProfile::new("ses_root", "ses_root", None, base, vec![], false, true)
            .with_workspace_policy(WorkspaceManifestPolicy {
                invalid_reason: Some("syntax error at line 3".to_owned()),
                ..WorkspaceManifestPolicy::default()
            });

    // Read-only core actions remain allowed so the manifest can be inspected.
    assert!(
        effective
            .check_intent(
                "/repo",
                &CapabilityIntent::new(
                    CapabilityAction::FsRead,
                    ".escape-agent/workspace.json",
                    Some(".escape-agent/workspace.json".into()),
                    None,
                ),
            )
            .is_ok()
    );

    // Side effects and deploy fail closed with a structured InvalidManifest denial.
    for intent in [
        CapabilityIntent::new(
            CapabilityAction::FsWrite,
            "src/lib.rs",
            Some("src/lib.rs".into()),
            None,
        ),
        CapabilityIntent::new(
            CapabilityAction::ProcessExec,
            "cargo test",
            None,
            Some("cargo test".into()),
        ),
        CapabilityIntent::new(CapabilityAction::Deploy, "svc", None, None),
    ] {
        let err = effective
            .check_intent("/repo", &intent)
            .expect_err("invalid manifest must fail closed");
        let denial = super::denial::capability_denial("tool", &intent, &err);
        assert_eq!(denial.reason_code, "workspace_manifest_invalid");
        assert!(denial.message.contains("syntax error at line 3"));
    }
}
