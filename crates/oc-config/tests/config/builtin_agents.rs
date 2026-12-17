use oc_config::Effect;

use super::helpers::{CONTRACT_ORDER, Fixture};

/// One long, table-like assertion over the whole contract agent set: modes,
/// order, prompts and permissions in one place beats ten fragmented tests.
#[test]
#[allow(clippy::too_many_lines)]
fn builtin_agents_have_contract_modes_permissions_and_prompts() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write("project/opencode.json", r#"{"default_agent": "architect"}"#);
    let service = fixture.load(&project);

    let agents = service.agents();
    assert_eq!(agents.len(), 13, "the contract builtin set");
    assert_eq!(
        agents[0]["id"], "architect",
        "the configured default agent is listed first"
    );
    // The configured default agent is listed first; the remaining agents keep
    // the contract order. `service.agents()` returns an owned `Vec<Value>`, so
    // it must be bound before iterating it (E0716 otherwise).
    let listed: Vec<String> = agents
        .iter()
        .filter_map(|agent| agent["id"].as_str().map(str::to_owned))
        .collect();
    let mut canonical = listed.clone();
    canonical.sort_by_key(|id| {
        CONTRACT_ORDER
            .iter()
            .position(|known| known == id)
            .unwrap_or(usize::MAX)
    });
    assert_eq!(
        canonical, CONTRACT_ORDER,
        "the eleven builtins are exactly the contract set"
    );
    // `agents()` lists the configured default first, then the remaining
    // builtins in contract order, so the tail is the contract order minus the
    // default itself.
    let mut expected_rest: Vec<&str> = CONTRACT_ORDER.to_vec();
    expected_rest.retain(|id| *id != "architect");
    let listed_rest: Vec<&str> = listed[1..].iter().map(String::as_str).collect();
    assert_eq!(
        listed_rest, expected_rest,
        "everything after the configured default keeps the contract order"
    );

    let engineer = service.agent("engineer").expect("engineer");
    assert_eq!(engineer["mode"], "primary");
    assert_eq!(engineer["hidden"], false);
    assert!(engineer.get("model").is_none());
    let engineer_prompt = engineer["system"]
        .as_str()
        .expect("engineer has a real prompt");
    assert!(
        engineer_prompt.contains("README.md") && engineer_prompt.contains("AGENTS.md"),
        "the engineer prompt encodes the generic docs-first invariant: {engineer_prompt}"
    );
    assert_eq!(engineer["request"]["settings"], serde_json::json!({}));

    // The configured `default_agent` wins; the builtin default is `engineer`
    // only when no document sets one.
    assert_eq!(
        service.default_agent(),
        "architect",
        "the configured default agent wins"
    );

    let general = service.agent("general").expect("general");
    assert_eq!(general["mode"], "subagent");
    let rules = general["permissions"].as_array().expect("rules");
    assert!(
        rules
            .iter()
            .any(|rule| rule["action"] == "question" && rule["effect"] == "deny")
    );
    assert!(
        !rules
            .iter()
            .any(|rule| rule["action"] == "subagent" && rule["effect"] == "deny"),
        "general has no subagent deny; depth and allow policy decide at spawn time: {rules:?}"
    );

    let explore = service.agent("explore").expect("explore");
    assert_eq!(explore["mode"], "subagent");
    assert!(
        explore["system"]
            .as_str()
            .expect("system")
            .starts_with("You are a file search specialist.")
    );
    let rules = explore["permissions"].as_array().expect("rules");
    assert!(
        rules
            .iter()
            .any(|rule| rule["action"] == "*" && rule["effect"] == "deny")
    );
    assert!(
        rules
            .iter()
            .any(|rule| rule["action"] == "subagent" && rule["effect"] == "deny"),
        "explore stays read-only and cannot spawn: {rules:?}"
    );

    let title = service.agent("title").expect("title");
    assert_eq!(title["hidden"], true);
    assert!(
        title["system"]
            .as_str()
            .expect("system")
            .contains("You name conversations")
    );
    let summary = service.agent("summary").expect("summary");
    assert_eq!(summary["hidden"], true);
    let compaction = service.agent("compaction").expect("compaction");
    assert_eq!(compaction["hidden"], true);
    for agent in [title, summary, compaction] {
        let rules = agent["permissions"].as_array().expect("rules");
        assert!(
            rules
                .iter()
                .any(|rule| rule["action"] == "*" && rule["effect"] == "deny")
        );
    }

    // architect: docs-only writes, deny-then-allow under `docs/`.
    let architect = service.agent("architect").expect("architect");
    assert!(
        architect["system"]
            .as_str()
            .expect("architect prompt")
            .contains("docs/"),
        "the architect prompt is a real design prompt"
    );
    assert_eq!(
        service.evaluate(Some("architect"), "edit", "crates/oc-config/src/lib.rs"),
        Effect::Deny,
        "architect must not edit code"
    );
    assert_eq!(
        service.evaluate(Some("architect"), "edit", "docs/17-interfaces.md"),
        Effect::Allow,
        "architect owns docs/"
    );

    // review: read-only everywhere.
    let review = service.agent("review").expect("review");
    assert!(!review["system"].as_str().expect("review prompt").is_empty());
    for action in ["edit", "write", "patch"] {
        assert_eq!(
            service.evaluate(Some("review"), action, "docs/17-interfaces.md"),
            Effect::Deny,
            "review is read-only: {action}"
        );
    }

    // docs: docs/, README.md and AGENTS.md only.
    for (resource, expected) in [
        ("docs/14-config-permissions.md", Effect::Allow),
        ("README.md", Effect::Allow),
        ("AGENTS.md", Effect::Allow),
        ("crates/oc-config/src/lib.rs", Effect::Deny),
    ] {
        assert_eq!(
            service.evaluate(Some("docs"), "edit", resource),
            expected,
            "docs scope for {resource}"
        );
    }

    // ui: ui/** and web/** only.
    for (resource, expected) in [
        ("ui/vendor/opencode/packages/app/src/app.tsx", Effect::Allow),
        ("web/dist/index.html", Effect::Allow),
        ("crates/oc-server/src/lib.rs", Effect::Deny),
    ] {
        assert_eq!(
            service.evaluate(Some("ui"), "edit", resource),
            expected,
            "ui scope for {resource}"
        );
    }

    // organizer: subagent coordinator, read-only source access, no direct edits.
    let organizer = service.agent("organizer").expect("organizer");
    assert_eq!(organizer["mode"], "subagent");
    assert_eq!(organizer["hidden"], false);
    assert!(
        organizer["system"]
            .as_str()
            .expect("organizer prompt")
            .contains("key_health"),
        "organizer prompt covers key_health resource checks"
    );
    for action in ["edit", "write", "patch", "question", "shell", "bash"] {
        assert_eq!(
            service.evaluate(Some("organizer"), action, "crates/oc-config/src/lib.rs"),
            Effect::Deny,
            "organizer must delegate edits/questions/shell: {action}"
        );
    }
    for action in ["read", "glob", "grep", "code_intel", "subagent"] {
        assert_eq!(
            service.evaluate(Some("organizer"), action, "*"),
            Effect::Allow,
            "organizer keeps {action}"
        );
    }

    // explore & heavy deny shell search/read utilities while keeping read-only git/tooling shell.
    for agent_id in ["explore", "heavy"] {
        for cmd in [
            "rg foo crates/",
            "cat Cargo.toml",
            "find . -name '*.rs'",
            "ls -la",
        ] {
            assert_eq!(
                service.evaluate(Some(agent_id), "shell", cmd),
                Effect::Deny,
                "{agent_id} should use structured tools instead of shell `{cmd}`"
            );
        }
        assert_eq!(
            service.evaluate(Some(agent_id), "shell", "git status"),
            Effect::Allow,
            "{agent_id} keeps git shell commands"
        );
    }

    // foreman: persistent conveyor supervisor & verification coordinator, read-only on source files.
    let foreman = service.agent("foreman").expect("foreman");
    assert_eq!(foreman["mode"], "subagent");
    assert_eq!(foreman["hidden"], false);
    assert_eq!(foreman["steps"], 120);
    assert_eq!(oc_config::normalize_agent_id("builder"), "foreman");
    for action in ["edit", "write", "patch", "question"] {
        assert_eq!(
            service.evaluate(Some("foreman"), action, "crates/oc-config/src/lib.rs"),
            Effect::Deny,
            "foreman must not edit files or prompt users: {action}"
        );
    }
    for action in [
        "job",
        "shell",
        "read",
        "glob",
        "grep",
        "code_intel",
        "subagent",
    ] {
        assert_eq!(
            service.evaluate(Some("foreman"), action, "*"),
            Effect::Allow,
            "foreman keeps {action}"
        );
    }

    // heavy: deep whole-file specialist with edit/read/shell access and 120-step budget.
    let heavy = service.agent("heavy").expect("heavy");
    assert_eq!(heavy["mode"], "subagent");
    assert_eq!(heavy["hidden"], false);
    assert_eq!(heavy["steps"], 120);
    assert!(
        heavy["system"]
            .as_str()
            .expect("heavy prompt")
            .contains("whole"),
        "heavy prompt instructs whole-file analysis"
    );
    for action in ["read", "edit", "write", "patch", "shell", "glob", "grep"] {
        assert_eq!(
            service.evaluate(Some("heavy"), action, "crates/oc-config/src/lib.rs"),
            Effect::Allow,
            "heavy allows {action}"
        );
    }
    assert_eq!(
        service.evaluate(Some("heavy"), "question", "*"),
        Effect::Deny,
        "heavy subagent delegates user questions upward"
    );
}

/// P0-5 review of builtin shell-search denies: retained for `explore` and
/// `heavy`, piped stream shapers after an allowed command stay allowed, and a
/// document/session permission override can explicitly allow a denied utility.
#[test]
fn builtin_shell_search_denies_reviewed_and_pipelines_remain_allowed() {
    let fixture = Fixture::new();
    let project = fixture.project();
    let service = fixture.load(&project);
    let bins = [
        "rg", "grep", "fgrep", "egrep", "find", "fd", "cat", "bat", "head", "tail", "sed", "awk",
        "ls", "tree", "nl",
    ];
    for agent in ["explore", "heavy"] {
        for bin in bins {
            assert_eq!(
                service.evaluate(Some(agent), "shell", bin),
                Effect::Deny,
                "{agent} denies bare `{bin}`"
            );
            assert_eq!(
                service.evaluate(Some(agent), "shell", &format!("{bin} -n needle")),
                Effect::Deny,
                "{agent} denies `{bin} ...`"
            );
        }
        for allowed in [
            "cargo test 2>&1 | tail -n 20",
            "git log | head -n 20",
            "git log --oneline -20 | head -n 20",
            "git status",
            "cargo build",
        ] {
            assert_eq!(
                service.evaluate(Some(agent), "shell", allowed),
                Effect::Allow,
                "{agent} keeps allowed command/pipeline `{allowed}`"
            );
        }
    }
    for cmd in ["rg foo crates/", "cat Cargo.toml", "head -n 5 Cargo.toml"] {
        assert_eq!(
            service.evaluate(Some("general"), "shell", cmd),
            Effect::Allow,
            "general has no builtin shell-search deny for `{cmd}`"
        );
    }

    // A document-level permission override appends after builtin rules and can
    // explicitly allow a shell-search command for a session/agent.
    let override_fixture = Fixture::new();
    let override_project = override_fixture.project();
    override_fixture.write(
        "project/opencode.json",
        r#"{"permissions":[{"action":"shell","resource":"cat *","effect":"allow"}]}"#,
    );
    let override_service = override_fixture.load(&override_project);
    assert_eq!(
        override_service.evaluate(Some("explore"), "shell", "cat Cargo.toml"),
        Effect::Allow,
        "explicit document/session permission override wins over the builtin shell-search deny"
    );
    assert_eq!(
        override_service.evaluate(Some("explore"), "shell", "rg foo crates/"),
        Effect::Deny,
        "unrelated builtin shell-search denies remain in force"
    );
}
