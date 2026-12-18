use escape_config::Effect;

use super::helpers::{Fixture, skill_file};

#[test]
fn discovers_commands_with_frontmatter_and_precedence() {
    let fixture = Fixture::new();
    let global = "xdg/escape-agent";
    let project_dir = fixture.make_dir("project");
    let project = project_dir.to_string_lossy().into_owned();

    fixture.write(
        &format!("{global}/command/hello.md"),
        &skill_file("description: global hello", "global hello body"),
    );
    fixture.write(
        &format!("{project}/.escape-agent/command/hello.md"),
        &skill_file(
            "description: project hello\nagent: build\nmodel: anthropic/claude-sonnet-4-5\nsubtask: yes",
            "project hello body",
        ),
    );
    fixture.write(
        &format!("{project}/.escape-agent/command/nested/deep.md"),
        &skill_file("description: deep", "deep body"),
    );
    fixture.write(
        &format!("{global}/commands/plain.md"),
        "No frontmatter here",
    );
    fixture.write(
        &format!("{project}/.escape-agent/commands/aliased.md"),
        &skill_file("subagent: true", "alias body"),
    );

    let service = fixture.load(&project_dir);

    let hello = service.command("hello").expect("hello");
    assert_eq!(hello.description.as_deref(), Some("project hello"));
    assert_eq!(hello.agent.as_deref(), Some("build"));
    assert_eq!(hello.model.as_deref(), Some("anthropic/claude-sonnet-4-5"));
    assert_eq!(hello.subtask, Some(true));
    assert_eq!(hello.template, "project hello body");
    assert!(service.diagnostics().iter().any(|diagnostic| {
        diagnostic
            .message
            .contains("duplicate command name `hello`")
    }));

    assert_eq!(service.command("deep").expect("deep").template, "deep body");
    let plain = service.command("plain").expect("plain");
    assert_eq!(plain.template, "No frontmatter here");
    assert_eq!(plain.description, None);
    assert_eq!(
        service.command("aliased").expect("aliased").subtask,
        Some(true)
    );

    let commands = service.commands();
    let ours: Vec<&str> = commands
        .iter()
        .filter(|command| ["hello", "deep", "plain", "aliased"].contains(&command.name.as_str()))
        .map(|command| command.name.as_str())
        .collect();
    let mut sorted = ours.clone();
    sorted.sort_unstable();
    assert_eq!(ours, sorted, "commands are sorted by name");
}

#[test]
fn markdown_agents_merge_after_json_and_inherit_permissions() {
    let fixture = Fixture::new();
    let global = "xdg/escape-agent";
    let project = fixture.make_dir("project");

    fixture.write(
        &format!("{global}/escape.json"),
        r#"{
            "permissions": [{"action": "edit", "resource": "docs/*", "effect": "deny"}],
            "agents": {
                "reviewer": {"description": "from json", "model": "openai/gpt-5"},
                "retired": {"description": "json only"}
            }
        }"#,
    );
    fixture.write(
        &format!("{global}/agent/reviewer.md"),
        &skill_file(
            "description: from markdown\nmodel: anthropic/claude-sonnet-4-5",
            "You review.",
        ),
    );
    fixture.write(
        &format!("{global}/agent/helper.md"),
        &skill_file("description: helper\nmode: subagent", "Help."),
    );
    fixture.write(
        &format!("{global}/agent/defaulted.md"),
        &skill_file("description: defaulted", "Default."),
    );
    fixture.write(
        &format!("{global}/modes/quick.md"),
        &skill_file("description: quick\nmode: subagent", "Quick."),
    );
    fixture.write(
        &format!("{global}/agent/retired.md"),
        &skill_file("disabled: true", ""),
    );

    let service = fixture.load(&project);

    let reviewer = service.agent("reviewer").expect("reviewer");
    assert_eq!(reviewer["description"], "from markdown");
    assert_eq!(reviewer["system"], "You review.");
    assert_eq!(reviewer["model"]["id"], "claude-sonnet-4-5");
    assert_eq!(reviewer["model"]["providerID"], "anthropic");

    let helper = service.agent("helper").expect("helper");
    assert_eq!(helper["mode"], "subagent");
    assert_eq!(helper["system"], "Help.");
    assert_eq!(
        service.evaluate(Some("helper"), "edit", "docs/readme.md"),
        Effect::Deny,
        "markdown agents inherit document permissions"
    );

    assert_eq!(
        service.agent("defaulted").expect("defaulted")["mode"],
        "all",
        "markdown agents default to mode all"
    );
    assert_eq!(
        service.agent("quick").expect("quick")["mode"],
        "primary",
        "mode directories force primary"
    );
    assert!(
        service.agent("retired").is_none(),
        "disabled removes the agent"
    );
    // `build` is a legacy alias for `engineer`: the builtin survives under its
    // canonical id and the alias never becomes a ghost custom agent.
    assert!(service.agent("build").is_none(), "the alias is remapped");
    assert!(service.agent("engineer").is_some(), "built-ins survive");
}

#[test]
fn commands_for_scopes_discovery_and_invalidates() {
    let fixture = Fixture::new();
    let server = fixture.make_dir("server");
    let project = fixture.make_dir("project/sub");
    fixture.write(
        "server/.escape-agent/command/server_cmd.md",
        "server only\n",
    );
    fixture.write(
        "project/.escape-agent/commands/proj_cmd.md",
        "project root\n",
    );

    let service = fixture.load(&server);
    let names = |list: &[escape_config::CommandInfo]| -> Vec<String> {
        list.iter().map(|cmd| cmd.name.clone()).collect()
    };

    assert_eq!(names(&service.commands()), vec!["server_cmd"]);
    assert_eq!(names(&service.commands_for(&project)), vec!["proj_cmd"]);

    let cached = service.commands_for(&project);
    let again = service.commands_for(&project.join("."));
    assert!(std::sync::Arc::ptr_eq(&cached, &again));

    fixture.write(
        "project/sub/.escape-agent/command/late_cmd.md",
        "late command\n",
    );
    service.invalidate_commands();
    assert_eq!(
        names(&service.commands_for(&project)),
        vec!["late_cmd", "proj_cmd"]
    );
}
