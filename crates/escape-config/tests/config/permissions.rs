use escape_config::Effect;

use super::helpers::Fixture;

#[test]
fn permissions_compose_and_last_match_wins() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write(
        "project/escape.json",
        r#"{
  "permissions": [
    {"action": "read", "resource": "*", "effect": "deny"},
    {"action": "read", "resource": "src/*", "effect": "allow"},
    {"action": "read", "resource": "*.env", "effect": "deny"},
    {"action": "read", "resource": "*.env.example", "effect": "allow"}
  ],
  "agents": {
    "build": {
      "permissions": [
        {"action": "read", "resource": "src/secret/*", "effect": "deny"}
      ]
    }
  }
}
"#,
    );

    let service = fixture.load(&project);

    // Document rules apply, then the agent's own rules.
    assert_eq!(
        service.evaluate(Some("engineer"), "read", "src/main.rs"),
        Effect::Allow
    );
    assert_eq!(
        service.evaluate(Some("engineer"), "read", "src/secret/key"),
        Effect::Deny
    );
    assert_eq!(
        service.evaluate(Some("engineer"), "read", "config.env.example"),
        Effect::Allow
    );
    assert_eq!(
        service.evaluate(Some("engineer"), "read", "config.env"),
        Effect::Deny
    );
    // Without an agent, only document rules apply (implicit fallback is allow).
    assert_eq!(service.evaluate(None, "read", "src/lib.rs"), Effect::Allow);
    assert_eq!(service.evaluate(None, "write", "src/lib.rs"), Effect::Allow);
    // Unknown agents fall back to document rules (implicit fallback is allow).
    assert_eq!(
        service.evaluate(Some("nope"), "write", "src/lib.rs"),
        Effect::Allow
    );
}

#[test]
fn wildcard_matching_uses_star_and_question() {
    assert!(escape_config::wildcard_match("src/main.rs", "src/?ain.rs"));
    assert!(escape_config::wildcard_match("any/path/at/all", "*"));
    assert!(escape_config::wildcard_match("a\\b", "a/b"));
    assert!(!escape_config::wildcard_match("src/mine.rs", "src/?ain.rs"));
    assert_eq!(
        escape_config::evaluate_rules(
            &[escape_config::PermissionRule::new(
                "read",
                "*.env*",
                Effect::Deny
            )],
            "read",
            "prod.env"
        ),
        Effect::Deny
    );
}

/// `code_map` is a read-only search tool; the explore subagent must be able to
/// see it (the runtime drops every tool whose action the agent denies), while
/// the write-capable actions stay denied.
///
/// Regression for the explore toolset omitting `code_map` from its allow list
/// while `deny("*","*")` hides everything not allowed explicitly.
#[test]
fn explore_toolset_allows_read_only_code_map_and_still_denies_edits() {
    let fixture = Fixture::new();
    let project = fixture.project();
    let service = fixture.load(&project);

    assert_eq!(
        service.evaluate(Some("explore"), "code_intel", "*"),
        Effect::Allow,
        "explore must see code_intel: its action is the tool name"
    );
    assert_eq!(
        service.evaluate(Some("explore"), "code_map", "*"),
        Effect::Allow,
        "legacy code_map action alias normalizes to code_intel"
    );
    assert_eq!(
        service.evaluate(Some("explore"), "skill", "*"),
        Effect::Allow,
        "explore may read skills"
    );
    assert_eq!(
        service.evaluate(Some("explore"), "skill:write", "*"),
        Effect::Deny,
        "explore must not write skills"
    );
    // `build` composes the default `* * allow`, so code_intel stays visible.
    assert_eq!(
        service.evaluate(Some("engineer"), "code_intel", "*"),
        Effect::Allow
    );
    for action in ["read", "grep", "glob", "webfetch", "websearch", "shell"] {
        assert_eq!(
            service.evaluate(Some("explore"), action, "*"),
            Effect::Allow,
            "explore keeps its read-only search toolset: {action}"
        );
    }
    for action in ["edit", "write", "patch"] {
        assert_eq!(
            service.evaluate(Some("explore"), action, "src/main.rs"),
            Effect::Deny,
            "explore must not gain write-capable tools: {action}"
        );
    }
}

#[test]
fn symbol_edit_permission_alias_normalizes_to_edit() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write(
        "project/escape.json",
        r#"{
  "permission": {
    "symbol_edit": "deny"
  }
}
"#,
    );
    let service = fixture.load(&project);
    assert_eq!(
        service.evaluate(Some("engineer"), "edit", "src/lib.rs"),
        Effect::Deny
    );
    assert_eq!(
        service.evaluate(Some("explore"), "edit", "src/lib.rs"),
        Effect::Deny
    );
    assert_eq!(
        service.evaluate(Some("explore"), "read", "src/lib.rs"),
        Effect::Allow
    );
}
