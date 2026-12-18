use escape_config::SkillSource;

use super::helpers::{Fixture, skill_file};

#[test]
#[allow(clippy::too_many_lines)]
fn discovers_skills_with_precedence_and_compatibility_roots() {
    let fixture = Fixture::new();
    let global = "xdg/escape-agent";
    let project_dir = fixture.make_dir("project");
    let project = project_dir.to_string_lossy().into_owned();

    fixture.write(
        "xdg/escape-agent/escape.json",
        r#"{"skills": ["https://example.com/bundle", "shared-skills"]}"#,
    );

    // Global config root: directory skill, loose markdown, nested directory.
    fixture.write(
        &format!("{global}/skill/alpha/SKILL.md"),
        &skill_file(
            "name: Alpha Skill\ndescription: first\nmetadata:\n  escape-agent/autoinvoke: false",
            "alpha body",
        ),
    );
    fixture.write(
        &format!("{global}/skill/loose.md"),
        &skill_file("name: Loose Skill", "loose body"),
    );
    fixture.write(
        &format!("{global}/skill/outer/inner/SKILL.md"),
        &skill_file("name: Inner", "inner body"),
    );
    // Missing `name`: id fallback plus diagnostic.
    fixture.write(
        &format!("{global}/skill/unnamed/SKILL.md"),
        &skill_file("description: no name", "unnamed body"),
    );
    // disable-model-invocation maps to autoinvoke=false.
    fixture.write(
        &format!("{global}/skill/no-model/SKILL.md"),
        &skill_file("name: No Model\ndisable-model-invocation: yes", "body"),
    );
    // Dot and heavy directories are skipped.
    fixture.write(
        &format!("{global}/skill/.hidden/SKILL.md"),
        &skill_file("name: Hidden", "hidden"),
    );
    fixture.write(
        &format!("{global}/skill/node_modules/pkg/SKILL.md"),
        &skill_file("name: Module", "module"),
    );
    // Depth boundary: seven directory levels are reachable, the eighth is not.
    fixture.write(
        &format!("{global}/skill/a/b/c/d/e/f/g/SKILL.md"),
        &skill_file("name: Deep", "deep"),
    );
    fixture.write(
        &format!("{global}/skill/a/b/c/d/e/f/g/h/SKILL.md"),
        &skill_file("name: Too Deep", "too deep"),
    );

    fixture.write(
        &format!("{project}/shared-skills/direct-skill/SKILL.md"),
        &skill_file("name: Direct Skill", "direct body"),
    );

    // Project root wins on id collisions.
    fixture.write(
        &format!("{project}/.escape-agent/skill/dupe/SKILL.md"),
        &skill_file("name: Project Dupe", "project body"),
    );
    fixture.write(
        &format!("{global}/skill/dupe/SKILL.md"),
        &skill_file("name: Global Dupe", "global body"),
    );

    // Compatibility roots.
    fixture.write(
        &format!("{project}/.escape-agent/skill/claude-dupe/SKILL.md"),
        &skill_file("name: Project Claude Dupe", "project wins over claude"),
    );
    fixture.write(
        "home/.claude/skills/claude-dupe/SKILL.md",
        &skill_file("name: Global Claude Dupe", "claude body"),
    );
    fixture.write(
        "home/.claude/skills/claude-one/SKILL.md",
        &skill_file("name: Claude One", "claude"),
    );
    fixture.write(
        "home/.agents/skills/agents-one/SKILL.md",
        &skill_file("name: Agents One", "agents"),
    );
    fixture.write(
        &format!("{project}/.claude/skills/project-claude/SKILL.md"),
        &skill_file("name: Project Claude", "project claude"),
    );

    let service = fixture.load(&project_dir);

    let alpha = service.skill("alpha").expect("alpha");
    assert_eq!(alpha.name, "Alpha Skill");
    assert_eq!(alpha.description.as_deref(), Some("first"));
    assert_eq!(alpha.autoinvoke, Some(false));
    assert_eq!(alpha.content, "alpha body");
    assert_eq!(alpha.source, SkillSource::Config);

    let loose = service.skill("loose").expect("loose");
    assert_eq!(loose.name, "Loose Skill");
    assert_eq!(loose.autoinvoke, None);

    assert_eq!(service.skill("inner").expect("inner").content, "inner body");
    assert_eq!(
        service.skill("direct-skill").expect("direct-skill").content,
        "direct body",
        "skills[] directories are scanned"
    );
    assert_eq!(
        service.skill("unnamed").expect("unnamed").name,
        "unnamed",
        "missing name falls back to the id"
    );
    assert_eq!(
        service.skill("no-model").expect("no-model").autoinvoke,
        Some(false)
    );
    assert!(service.skill("hidden").is_none());
    assert!(service.skill("pkg").is_none());
    assert!(service.skill("Module").is_none());
    assert!(service.skill("g").is_some(), "depth 6 is included");
    assert!(service.skill("h").is_none(), "depth 7 is beyond the limit");

    let dupe = service.skill("dupe").expect("dupe");
    assert_eq!(dupe.name, "Project Dupe");
    assert_eq!(dupe.content, "project body");
    assert_eq!(dupe.source, SkillSource::Project);

    let claude_dupe = service.skill("claude-dupe").expect("claude-dupe");
    assert_eq!(claude_dupe.name, "Project Claude Dupe");
    assert_eq!(claude_dupe.source, SkillSource::Project);

    assert_eq!(
        service.skill("claude-one").expect("claude").source,
        SkillSource::Claude
    );
    assert_eq!(
        service.skill("agents-one").expect("agents").source,
        SkillSource::Agents
    );
    assert_eq!(
        service
            .skill("project-claude")
            .expect("project claude")
            .source,
        SkillSource::Claude
    );

    let skills = service.skills();
    let ours: Vec<&str> = skills
        .iter()
        .filter(|skill| {
            [
                "alpha",
                "loose",
                "inner",
                "unnamed",
                "no-model",
                "dupe",
                "claude-one",
                "agents-one",
                "project-claude",
            ]
            .contains(&skill.id.as_str())
        })
        .map(|skill| skill.id.as_str())
        .collect();
    let mut sorted = ours.clone();
    sorted.sort_unstable();
    assert_eq!(ours, sorted, "skills are sorted by id");

    assert!(
        service
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.message.contains("skipped URL skill bundle")),
        "URL skill bundles are skipped with a diagnostic"
    );
    assert!(
        service
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.message.contains("duplicate skill id `dupe`")),
        "duplicate ids are reported and the later one wins"
    );
    assert!(
        service
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.message.contains("has no frontmatter `name`"))
    );
}

#[test]
fn rescan_skills_sees_files_written_after_load() {
    let fixture = Fixture::new();
    let project = fixture.make_dir("project/.escape-agent");
    fixture.write(
        "xdg/escape-agent/skill/before/SKILL.md",
        &skill_file("name: Before\ndescription: loaded", "before body"),
    );
    let service = fixture.load(&project);

    assert!(service.skill("after").is_none());
    fixture.write(
        "project/.escape-agent/skill/after/SKILL.md",
        &skill_file("name: After\ndescription: fresh", "after body"),
    );

    let skills = service.rescan_skills();
    let after = skills
        .iter()
        .find(|skill| skill.id == "after")
        .expect("rescan sees the new file");
    assert_eq!(after.content, "after body");
    assert_eq!(after.source, SkillSource::Project);
    let ids: Vec<&str> = skills.iter().map(|skill| skill.id.as_str()).collect();
    let mut sorted = ids.clone();
    sorted.sort_unstable();
    assert_eq!(ids, sorted, "rescan keeps the sorted order");
    assert!(
        service.skill("after").is_none(),
        "the load-time snapshot is unchanged"
    );
}

#[test]
fn rescan_marks_agent_authored_skills() {
    let fixture = Fixture::new();
    let project = fixture.make_dir("project/.escape-agent");
    fixture.write(
        "project/.escape-agent/skill/written-by-agent/SKILL.md",
        &skill_file(
            "name: Agent Skill\ndescription: authored\nmetadata:\n  escape-agent/agent: true",
            "agent body",
        ),
    );
    let service = fixture.load(&project);
    let skill = service.skill("written-by-agent").expect("skill");
    assert_eq!(skill.source, SkillSource::Agent);
    assert_eq!(
        service
            .rescan_skills()
            .into_iter()
            .find(|skill| skill.id == "written-by-agent")
            .expect("rescan")
            .source,
        SkillSource::Agent
    );
}
