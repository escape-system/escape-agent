use serde_json::{Value, json};

use super::{render_box_index, render_project_box_index};

#[test]
fn index_renders_key_kind_size_and_description_only() {
    let boxes = vec![
        json!({
            "key": "decisions",
            "kind": "stable",
            "size": 12,
            "content": "SECRET BODY",
            "description": "architecture\ndecisions"
        }),
        json!({
            "key": "scratch",
            "kind": "temporary",
            "size": 80,
            "content": "more secret"
        }),
    ];
    let text = render_box_index("ses_root", &boxes, 100);
    assert!(text.contains("<boxes root=\"ses_root\">"), "{text}");
    assert!(
        text.contains("- [stable] decisions (12 chars) — architecture decisions"),
        "{text}"
    );
    assert!(text.contains("- [temporary] scratch (80 chars)"), "{text}");
    assert!(!text.contains("SECRET BODY"), "content stays out: {text}");
    assert!(!text.contains("more secret"), "{text}");
}

#[test]
fn expired_and_overflowing_boxes_are_omitted_from_the_index() {
    let boxes = vec![json!({
        "key": "gone",
        "kind": "temporary",
        "size": 1,
        "timeExpired": 5,
    })];
    assert!(render_box_index("ses_root", &boxes, 100).is_empty());

    let many: Vec<Value> = (0..3)
        .map(|index| json!({"key": format!("k{index}"), "kind": "stable", "size": 1}))
        .collect();
    let text = render_box_index("ses_root", &many, 2);
    assert!(text.contains("k0") && text.contains("k1"), "{text}");
    assert!(!text.contains("k2 "), "{text}");
    assert!(text.contains("1 more boxes"), "{text}");
}

#[test]
fn project_index_renders_key_size_and_description_only() {
    let boxes = vec![
        json!({
            "scope": "tree",
            "key": "session-only",
            "kind": "stable",
            "size": 10,
            "content": "skip me",
            "description": "session note"
        }),
        json!({
            "scope": "project",
            "key": "db-invariants",
            "kind": "stable",
            "size": 42,
            "content": "SECRET PROJECT BODY",
            "description": "SQLite WAL and schema rules"
        }),
    ];
    let text = render_project_box_index("prj_1", &boxes, 100);
    assert!(
        text.contains("<boxes scope=\"project\" project=\"prj_1\">"),
        "{text}"
    );
    assert!(
        text.contains("- [project] db-invariants (42 chars) — SQLite WAL and schema rules"),
        "{text}"
    );
    assert!(!text.contains("session-only"), "{text}");
    assert!(!text.contains("SECRET PROJECT BODY"), "{text}");
    assert!(render_box_index("ses_r", &boxes, 100).contains("session-only"));
    assert!(!render_box_index("ses_r", &boxes, 100).contains("db-invariants"));
}
