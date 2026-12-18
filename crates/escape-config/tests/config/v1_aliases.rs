use escape_config::Effect;

use super::helpers::{Fixture, get};

#[test]
#[allow(clippy::too_many_lines)] // One fixture exercises every V1 alias; splitting would fragment the assertions.
fn v1_aliases_are_normalized_and_dropped_keys_warn() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write(
        "project/escape.json",
        r#"{
  "provider": {"openai": {"npm": "@ai-sdk/openai", "name": "OpenAI"}},
  "agent": {
    "custom": {
      "prompt": "be nice",
      "model": "openai/gpt-5",
      "tools": {"write": true, "bash": false},
      "permission": {"read": "allow"},
      "mode": "subagent"
    }
  },
  "mode": {"planner": {"prompt": "plan"}},
  "plugin": [["some-plugin", {"a": 1}], "other"],
  "permission": {"bash": {"git status": "allow"}, "task": "deny"},
  "tools": {"patch": false},
  "command": {"hello": {"template": "hi", "model": "openai/gpt-5", "subtask": true}},
  "reference": {"docs": "/tmp/docs"},
  "attachment": {"image": {"max_width": 100}},
  "snapshot": false,
  "autoupdate": true,
  "autoshare": true,
  "small_model": "openai/gpt-4o-mini",
  "enabled_providers": ["azure-cognitive-services"],
  "disabled_providers": ["anthropic"],
  "experimental": {"mcp_timeout": 5000, "disable_paste_summary": true, "todo": true},
  "logLevel": "debug",
  "layout": "tabs"
}
"#,
    );

    let service = fixture.load(&project);
    let merged = &service.merged();

    assert_eq!(
        get(merged, &["providers", "openai", "package"]),
        "@ai-sdk/openai"
    );
    assert_eq!(get(merged, &["agents", "custom", "system"]), "be nice");
    assert_eq!(get(merged, &["agents", "custom", "mode"]), "subagent");
    assert_eq!(
        get(merged, &["agents", "custom", "model", "providerID"]),
        "openai"
    );
    let custom = get(merged, &["agents", "custom", "permissions"])
        .as_array()
        .expect("permissions");
    assert!(custom.iter().any(|rule| {
        rule["action"] == "edit" && rule["effect"] == "allow" && rule["resource"] == "*"
    }));
    assert!(custom.iter().any(|rule| {
        rule["action"] == "shell" && rule["effect"] == "deny" && rule["resource"] == "*"
    }));

    assert_eq!(get(merged, &["agents", "planner", "mode"]), "primary");
    assert_eq!(get(merged, &["agents", "planner", "system"]), "plan");
    assert_eq!(
        get(merged, &["agents", "title", "model", "model"]),
        "gpt-4o-mini"
    );

    let plugins = merged["plugins"].as_array().expect("plugins");
    assert_eq!(plugins.len(), 2);
    assert_eq!(plugins[0]["package"], "some-plugin");
    assert_eq!(plugins[0]["options"]["a"], 1);
    assert_eq!(plugins[1], "other");

    let rules = service.permissions();
    assert_eq!(rules[0].action, "edit");
    assert_eq!(rules[0].effect, Effect::Deny);
    assert!(rules.iter().any(|rule| {
        rule.action == "shell" && rule.resource == "git status" && rule.effect == Effect::Allow
    }));
    assert!(rules.iter().any(|rule| {
        rule.action == "subagent" && rule.resource == "*" && rule.effect == Effect::Deny
    }));

    assert_eq!(get(merged, &["commands", "hello", "subagent"]), true);
    assert_eq!(
        get(merged, &["commands", "hello", "model", "model"]),
        "gpt-5"
    );
    assert_eq!(get(merged, &["references", "docs"]), "/tmp/docs");
    assert_eq!(get(merged, &["media", "image", "max_width"]), 100);
    assert_eq!(merged["snapshots"], false);
    assert_eq!(merged["update"], "auto");
    assert_eq!(merged["share"], "auto");

    let policies = merged["policies"].as_array().expect("policies");
    assert_eq!(policies[0]["action"], "provider.use");
    assert_eq!(policies[0]["resource"], "*");
    assert_eq!(policies[0]["effect"], "deny");
    assert!(
        policies
            .iter()
            .any(|policy| { policy["resource"] == "azure" && policy["effect"] == "allow" })
    );
    assert!(
        policies
            .iter()
            .any(|policy| { policy["resource"] == "anthropic" && policy["effect"] == "deny" })
    );

    assert_eq!(get(merged, &["mcp", "timeout", "catalog"]), 5000);
    assert!(get(merged, &["mcp", "timeout"]).get("startup").is_none());
    assert_eq!(get(merged, &["experimental", "todo"]), true);
    assert!(
        get(merged, &["experimental"])
            .get("disable_paste_summary")
            .is_none()
    );

    for dropped in ["$.logLevel", "$.layout"] {
        assert!(
            service
                .diagnostics()
                .iter()
                .any(|diagnostic| diagnostic.path == dropped),
            "expected diagnostic for {dropped}"
        );
    }
    assert!(
        service
            .diagnostics()
            .iter()
            .any(|diagnostic| { diagnostic.path == "$.experimental.disable_paste_summary" })
    );
    // Translated keys must not leak through as unknown keys.
    assert!(merged.get("provider").is_none());
    assert!(merged.get("tools").is_none());
    assert!(merged.get("permission").is_none());
}
