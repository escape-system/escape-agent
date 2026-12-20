use std::sync::Arc;

use escape_config::schema::{effective_with_defaults, schema, validate_patch};
use serde_json::json;

use super::helpers::Fixture;

#[test]
fn automations_defaults_true_and_merges_with_timezone() {
    let fixture = Fixture::new();
    let project = fixture.project();
    let service = fixture.load(&project);

    let field = schema()
        .fields
        .into_iter()
        .find(|f| f.path == "automations")
        .expect("automations schema field");
    assert_eq!(field.default, json!(true));
    assert_eq!(
        effective_with_defaults(&service.merged())["automations"],
        json!(true)
    );
    assert!(service.merged().get("automations").is_none());

    fixture.write(
        "xdg/escape-agent/escape.json",
        r#"{"automations": false, "timezone": "UTC"}"#,
    );
    fixture.write("project/escape.json", r#"{"timezone": "America/New_York"}"#);
    let service = fixture.load(&project);
    let merged = service.merged();
    assert_eq!(merged["automations"], json!(false));
    assert_eq!(merged["timezone"], json!("America/New_York"));
    assert_eq!(
        effective_with_defaults(&merged)["automations"],
        json!(false)
    );

    fixture.write(
        "project/.escape-agent/escape.json",
        r#"{"automations": true}"#,
    );
    let service = fixture.load(&project);
    assert_eq!(service.merged()["automations"], json!(true));

    assert!(validate_patch(&json!({"automations": true})).is_empty());
    assert!(validate_patch(&json!({"automations": false})).is_empty());
    assert!(validate_patch(&json!({"automations": null})).is_empty());
    assert_eq!(validate_patch(&json!({"automations": "yes"})).len(), 1);
}

#[test]
fn experimental_schedules_normalizes_to_automations() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write(
        "project/escape.json",
        r#"{"experimental": {"schedules": false}}"#,
    );
    let service = fixture.load(&project);
    let merged = service.merged();
    assert_eq!(merged["automations"], json!(false));
    assert!(merged.get("experimental").is_none());

    // Explicit top-level `automations` wins over legacy `experimental.schedules`.
    fixture.write(
        "project/escape.json",
        r#"{"automations": true, "experimental": {"schedules": false, "todo": true}}"#,
    );
    let service = fixture.load(&project);
    let merged = service.merged();
    assert_eq!(merged["automations"], json!(true));
    assert_eq!(merged["experimental"]["todo"], json!(true));
    assert!(merged["experimental"].get("schedules").is_none());

    // Invalid explicit top-level `automations` is not masked by `experimental.schedules`.
    fixture.write(
        "project/escape.json",
        r#"{"automations": "nope", "experimental": {"schedules": false}}"#,
    );
    let service = fixture.load(&project);
    assert!(service.merged().get("automations").is_none());
    assert!(
        service
            .diagnostics()
            .iter()
            .any(|diag| diag.path == "$.automations")
    );

    // Invalid `experimental.schedules` records a diagnostic without setting `automations`.
    fixture.write(
        "project/escape.json",
        r#"{"experimental": {"schedules": "nope"}}"#,
    );
    let service = fixture.load(&project);
    assert!(service.merged().get("automations").is_none());
    assert!(
        service
            .diagnostics()
            .iter()
            .any(|diag| diag.path == "$.experimental.schedules")
    );
}

#[test]
fn global_experimental_schedules_overridden_by_project_automations() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write(
        "xdg/escape-agent/escape.json",
        r#"{"experimental": {"schedules": false}}"#,
    );
    fixture.write("project/escape.json", r#"{"automations": true}"#);

    let service = fixture.load(&project);
    assert_eq!(service.merged()["automations"], json!(true));
}

#[test]
fn merged_arc_shares_pointer_until_reload_or_models_update() {
    let fixture = Fixture::new();
    let project = fixture.project();
    fixture.write("xdg/escape-agent/escape.json", r#"{"shell": "/bin/sh"}"#);
    let service = fixture.load(&project);

    let first = service.merged_arc();
    let second = service.merged_arc();
    assert!(Arc::ptr_eq(&first, &second));
    assert_eq!(*first, service.merged());

    fixture.write("xdg/escape-agent/escape.json", r#"{"shell": "/bin/bash"}"#);
    service.reload_from_disk("test").expect("reload");

    let after_reload = service.merged_arc();
    assert!(!Arc::ptr_eq(&first, &after_reload));
    assert_eq!(first["shell"], json!("/bin/sh"));
    assert_eq!(after_reload["shell"], json!("/bin/bash"));

    service.set_models(json!({"chain": ["openai/gpt-5"]}));
    let after_models = service.merged_arc();
    assert!(!Arc::ptr_eq(&after_reload, &after_models));
    assert!(after_reload.get("models").is_none());
    assert_eq!(after_models["models"]["chain"], json!(["openai/gpt-5"]));
}

#[test]
fn legacy_status_is_cached_until_reload() {
    let fixture = Fixture::new();
    let project = fixture.project();
    let service = fixture.load(&project);

    assert!(!service.legacy_status().available);

    fixture.write("xdg/opencode/opencode.json", r#"{"model": "openai/gpt-5"}"#);
    // Cached status stays unchanged until reload invalidates it.
    assert!(!service.legacy_status().available);

    service.reload_from_disk("test").expect("reload");
    let refreshed = service.legacy_status();
    assert!(refreshed.available);
    assert_eq!(refreshed.files, vec!["opencode.json".to_owned()]);
}

#[test]
fn mcp_timeout_schema_accepts_integer_and_object_forms() {
    assert!(validate_patch(&json!({"mcp": {"timeout": 5000}})).is_empty());
    assert!(validate_patch(&json!({"mcp": {"timeout": null}})).is_empty());
    assert!(
        validate_patch(&json!({
            "mcp": {
                "timeout": {
                    "startup": 5000,
                    "catalog": 10000,
                    "execution": 43_200_000
                }
            }
        }))
        .is_empty()
    );
    assert!(
        validate_patch(&json!({
            "mcp": {"timeout": {"startup": null, "catalog": 5000}}
        }))
        .is_empty()
    );

    assert_eq!(validate_patch(&json!({"mcp": {"timeout": 100}})).len(), 1);
    assert_eq!(
        validate_patch(&json!({"mcp": {"timeout": {"startup": 0}}})).len(),
        1
    );
    assert_eq!(
        validate_patch(&json!({"mcp": {"timeout": {"catalog": "fast"}}})).len(),
        1
    );
    assert_eq!(
        validate_patch(&json!({"mcp": {"timeout": {"bogus": 5000}}})).len(),
        1
    );
}
