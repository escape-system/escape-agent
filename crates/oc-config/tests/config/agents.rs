use oc_config::Effect;

use super::helpers::Fixture;

#[test]
fn configured_agent_overrides_and_custom_agents() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write(
        "project/opencode.json",
        r#"{
  "permissions": [{"action": "shell", "resource": "*", "effect": "allow"}],
  "agents": {
    "engineer": {"description": "custom engineer", "steps": 5, "model": "openai/gpt-5#high"},
    "helper": {"description": "custom helper", "mode": "subagent", "hidden": true}
  }
}
"#,
    );
    let service = fixture.load(&project);

    let engineer = service.agent("engineer").expect("engineer");
    assert_eq!(engineer["description"], "custom engineer");
    assert_eq!(engineer["steps"], 5);
    assert_eq!(engineer["model"]["id"], "gpt-5");
    assert_eq!(engineer["model"]["providerID"], "openai");
    assert_eq!(engineer["model"]["variant"], "high");
    // Config documents keep the selection shape.
    assert_eq!(
        service.merged()["agents"]["engineer"]["model"]["model"],
        "gpt-5"
    );
    assert_eq!(
        service.evaluate(Some("engineer"), "shell", "cargo test"),
        Effect::Allow
    );

    let helper = service.agent("helper").expect("helper");
    assert_eq!(helper["mode"], "subagent");
    assert_eq!(helper["hidden"], true);
    assert_eq!(helper["name"], "helper");
    // Custom agents are not selectable defaults, and engineer remains first.
    assert_eq!(service.agents()[0]["id"], "engineer");
    assert_eq!(service.default_agent(), "engineer");
}

/// The degenerate config where every builtin primary is disabled still resolves
/// the default to the post-rename agent id. Regression: the last-resort literal
/// was the pre-rename `build`, an id no builtin carries, so the reported default
/// pointed at an agent that cannot exist.
#[test]
fn default_agent_fallback_uses_the_post_rename_engineer_id() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write(
        "project/opencode.json",
        r#"{
  "agents": {
    "engineer": {"disabled": true},
    "architect": {"disabled": true},
    "review": {"disabled": true}
  }
}
"#,
    );
    let service = fixture.load(&project);

    // No selectable primary survives, so the last-resort literal decides.
    assert!(
        !service
            .agents()
            .iter()
            .any(|agent| agent["mode"] == "primary" && agent["hidden"] == false),
        "the fixture must leave no selectable primary"
    );
    assert_eq!(
        service.default_agent(),
        "engineer",
        "the fallback is the post-rename id, not the removed `build`"
    );
}

/// A selectable primary is always reported as the default, so callers never get
/// an id that is missing from `agents()`.
#[test]
fn default_agent_names_an_agent_that_exists() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write(
        "project/opencode.json",
        r#"{"agents": {"engineer": {"disabled": true}}}"#,
    );
    let service = fixture.load(&project);

    let default = service.default_agent();
    assert_ne!(default, "build", "the pre-rename id is never the default");
    assert_eq!(
        default, "architect",
        "the next selectable primary takes over"
    );
    assert!(
        service.agent(default).is_some(),
        "the default must name an agent that exists: {default}"
    );
}
