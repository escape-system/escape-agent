use std::path::Path;

use escape_config::{ConfigService, EntryKind};

use super::helpers::Fixture;

#[test]
fn precedence_low_to_high_matches_discovery_order() {
    let fixture = Fixture::new();
    let project = fixture.project();
    let global = fixture.write(
        "xdg/escape-agent/escape.json",
        r#"{"shell": "/bin/global", "model": "openai/gpt-5", "username": "global"}"#,
    );
    let direct = fixture.write("project/escape.json", r#"{"shell": "/bin/project-direct"}"#);
    let nested = fixture.write(
        "project/.escape-agent/escape.json",
        r#"{"shell": "/bin/project-opencode"}"#,
    );

    let service = fixture.load(&project);

    assert_eq!(service.merged()["shell"], "/bin/project-opencode");
    assert_eq!(service.model().as_deref(), Some("openai/gpt-5"));
    assert_eq!(service.merged()["username"], "global");
    assert_eq!(service.shell(), "/bin/project-opencode");

    let position = |target: &Path| {
        service
            .entries()
            .iter()
            .position(|entry| entry.path.as_deref().map(Path::new) == Some(target))
            .unwrap_or_else(|| panic!("missing entry {}", target.display()))
    };
    assert!(position(&global) < position(&direct));
    assert!(position(&direct) < position(&nested));
    let global_directory = service
        .entries()
        .iter()
        .position(|entry| {
            entry.kind == EntryKind::Directory
                && entry.path.as_deref().map(Path::new)
                    == Some(fixture.path("xdg/escape-agent").as_path())
        })
        .expect("global directory entry");
    assert!(position(&global) < global_directory);
    assert!(global_directory < position(&direct));

    // Wire shape has no nulls.
    let value = serde_json::to_value(&service.entries()[global_directory]).expect("serialize");
    assert_eq!(value["type"], "directory");
    assert!(value.get("info").is_none());
}

#[test]
fn explicit_file_and_inline_content_precedence() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write("project/escape.json", r#"{"shell": "/bin/project"}"#);
    let explicit = fixture.write(
        "explicit.json",
        r#"{"shell": "/bin/explicit", "username": "explicit-user"}"#,
    );

    let mut options = fixture.options(&project);
    options.env.insert(
        "ESCAPE_CONFIG".to_owned(),
        explicit.to_string_lossy().into_owned(),
    );
    let service = ConfigService::load(options).expect("load");
    assert_eq!(service.merged()["shell"], "/bin/project");
    assert_eq!(service.merged()["username"], "explicit-user");

    let mut options = fixture.options(&project);
    options.env.insert(
        "ESCAPE_CONFIG_CONTENT".to_owned(),
        r#"{"shell": "/bin/content"}"#.to_owned(),
    );
    let service = ConfigService::load(options).expect("load");
    assert_eq!(service.merged()["shell"], "/bin/content");
}

#[test]
fn jsonc_comments_trailing_commas_and_broken_siblings() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write("project/escape.json", r#"{"shell": "/bin/broken"#);
    fixture.write(
        "project/escape.jsonc",
        r#"{
  // comments are allowed
  "shell": "/bin/jsonc",
  "instructions": ["a.md", "b.md",],
}
"#,
    );

    let service = fixture.load(&project);
    assert_eq!(service.merged()["shell"], "/bin/jsonc");
    assert_eq!(service.merged()["instructions"][1], "b.md");
    // The malformed document is skipped with a diagnostic and does not kill the load.
    assert!(
        service
            .diagnostics()
            .iter()
            .any(|diagnostic| diagnostic.path == "$")
    );
    let documents = service
        .entries()
        .iter()
        .filter(|entry| entry.kind == EntryKind::Document)
        .count();
    assert_eq!(documents, 1);
}

#[test]
fn substitution_escapes_env_only_when_needed_and_skips_comments() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write("project/name.txt", "  agent name  \n");
    fixture.write(
        "project/escape.jsonc",
        r#"{
  // {file:commented-out.txt} must stay untouched
  "shell": "{env:ODD_SHELL}",
  "username": "{file:name.txt}",
  "timezone": "{file:missing.txt}"
}
"#,
    );

    let mut options = fixture.options(&project);
    options.env.insert(
        "ODD_SHELL".to_owned(),
        "C:\\Program Files\\pwsh.exe".to_owned(),
    );
    let service = ConfigService::load(options).expect("load");

    assert_eq!(service.merged()["shell"], "C:\\Program Files\\pwsh.exe");
    assert_eq!(service.merged()["username"], "agent name");
    assert_eq!(service.merged()["timezone"], "");
    let diags = service.diagnostics();
    let missing: Vec<_> = diags
        .iter()
        .filter(|diagnostic| {
            diagnostic.message.contains("{file:") || diagnostic.message.contains("file reference")
        })
        .collect();
    assert_eq!(missing.len(), 1);
    assert!(missing[0].message.contains("missing.txt"));
}

#[test]
fn broken_documents_are_diagnostics_not_failures() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write("project/escape.json", r#"{"shell": "#);
    fixture.write(
        "project/.escape-agent/escape.json",
        r#"["not", "an", "object"]"#,
    );
    fixture.write(
        "project/.escape-agent/escape.jsonc",
        r#"{"shell": "/bin/ok"}"#,
    );

    let service = fixture.load(&project);
    assert_eq!(service.merged()["shell"], "/bin/ok");
    let diagnostics = service.diagnostics();
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.kind == escape_config::DiagnosticKind::Invalid)
    );
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("root is not an object"))
    );
}

#[test]
fn schema_accepts_model_ref_string_and_normalized_object() {
    let valid_string = serde_json::json!({ "model": "opencode-go/deepseek-v4.1-flash#max" });
    assert!(escape_config::schema::validate_patch(&valid_string).is_empty());

    let valid_object = serde_json::json!({
        "model": {
            "providerID": "opencode-go",
            "model": "deepseek-v4.1-flash",
            "variant": "max"
        }
    });
    assert!(escape_config::schema::validate_patch(&valid_object).is_empty());

    let invalid_empty = serde_json::json!({ "model": "  " });
    assert_eq!(
        escape_config::schema::validate_patch(&invalid_empty).len(),
        1
    );

    let invalid_obj = serde_json::json!({ "model": { "providerID": "opencode-go" } });
    assert_eq!(escape_config::schema::validate_patch(&invalid_obj).len(), 1);
}
