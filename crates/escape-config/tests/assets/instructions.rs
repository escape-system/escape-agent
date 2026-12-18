use std::path::Path;

use super::helpers::{Fixture, link_directory};

#[test]
fn instructions_walk_upward_outermost_first_and_dedupe() {
    let fixture = Fixture::new();
    fixture.make_dir("project");
    let nested = fixture.make_dir("project/sub");

    fixture.write("project/AGENTS.md", "outer");
    fixture.write("project/sub/AGENTS.md", "inner");
    fixture.write("project/sub/CLAUDE.md", "claude");

    // The same file reached through `.escape-agent/AGENTS.md` must appear once.
    link_directory(
        &fixture.path("project"),
        &fixture.path("project").join(".escape-agent"),
    );

    let service = fixture.load(&nested);
    let instructions = service.instructions();
    let ours: Vec<_> = instructions
        .iter()
        .filter(|file| file.path.starts_with(fixture.root.path()))
        .collect();

    assert_eq!(
        ours.iter()
            .map(|file| file.text.as_str())
            .collect::<Vec<_>>(),
        ["outer", "inner", "claude"],
        "outermost first, per-directory order AGENTS.md then CLAUDE.md"
    );
    assert!(
        ours[0].path.ends_with("project/AGENTS.md"),
        "the first path found wins the dedupe"
    );
}

#[test]
fn instructions_skip_oversized_files_and_missing_directories() {
    let fixture = Fixture::new();
    let empty = fixture.make_dir("project/empty");
    let service = fixture.load(&empty);
    assert!(
        service
            .instructions()
            .iter()
            .all(|file| !file.path.starts_with(fixture.root.path())),
        "no instruction files when none exist"
    );

    let oversized = "x".repeat(1024 * 1024 + 1);
    fixture.write("project/AGENTS.md", &oversized);
    let service = fixture.load(&fixture.path("project"));
    assert!(
        service
            .instructions()
            .iter()
            .all(|file| !file.path.ends_with("project/AGENTS.md")),
        "files above 1 MiB are skipped"
    );
    assert!(
        service
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.message.contains("1 MiB cap")),
        "the skip is reported"
    );
}

#[test]
fn global_config_dir_is_the_discovered_global_root() {
    let fixture = Fixture::new();
    let project = fixture.make_dir("project");
    let service = fixture.load(&project);
    let global = service.global_config_dir().expect("global config dir");
    assert_eq!(global, fixture.path("xdg/escape-agent"));
}

#[test]
fn instructions_for_scopes_discovery_to_the_requested_directory() {
    let fixture = Fixture::new();

    // The server process would load from `server`; a session lives in
    // `project`, a sibling directory with its own contract.
    let server = fixture.make_dir("server");
    let project = fixture.make_dir("project/sub");
    fixture.write("server/AGENTS.md", "SERVER_CONTRACT_TOKEN");
    fixture.write("project/AGENTS.md", "PROJECT_CONTRACT_TOKEN");
    fixture.write("project/sub/AGENTS.md", "SUB_CONTRACT_TOKEN");

    let service = fixture.load(&server);

    let ours = |files: &[escape_config::InstructionFile]| -> Vec<String> {
        files
            .iter()
            .filter(|file| file.path.starts_with(fixture.root.path()))
            .map(|file| file.text.clone())
            .collect()
    };

    assert_eq!(
        ours(&service.instructions()),
        ["SERVER_CONTRACT_TOKEN"],
        "the load-time snapshot stays scoped to the load directory"
    );
    assert_eq!(
        ours(&service.instructions_for(&project)),
        ["PROJECT_CONTRACT_TOKEN", "SUB_CONTRACT_TOKEN"],
        "the session directory gets its own ancestors, outermost first"
    );

    // Same-directory requests reuse the load-time snapshot, and repeated
    // requests are cached rather than re-walking.
    assert_eq!(
        ours(&service.instructions_for(&server)),
        ["SERVER_CONTRACT_TOKEN"]
    );
    let first = service.instructions_for(&project);
    let second = service.instructions_for(&project.join("."));
    assert!(
        std::sync::Arc::ptr_eq(&first, &second),
        "the same directory resolves through one cached entry"
    );

    // A file added after the first call appears once the cache is invalidated.
    fixture.write("project/.escape-agent/AGENTS.md", "LATE_CONTRACT_TOKEN");
    service.invalidate_instructions();
    assert_eq!(
        ours(&service.instructions_for(&project)),
        [
            "PROJECT_CONTRACT_TOKEN",
            "LATE_CONTRACT_TOKEN",
            "SUB_CONTRACT_TOKEN"
        ],
        "invalidation picks up a newly added instruction file"
    );
}

#[test]
fn instructions_for_falls_back_to_the_load_snapshot_without_a_directory() {
    let fixture = Fixture::new();
    let server = fixture.make_dir("server");
    fixture.write("server/AGENTS.md", "SERVER_CONTRACT_TOKEN");
    let service = fixture.load(&server);

    let fallback = service.instructions_for(Path::new(""));
    assert!(
        fallback
            .iter()
            .any(|file| file.text == "SERVER_CONTRACT_TOKEN"),
        "an empty session directory keeps the historical snapshot"
    );
}
