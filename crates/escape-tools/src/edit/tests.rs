use super::*;
use std::fs;
use tempfile::TempDir;

fn ctx(dir: &std::path::Path) -> ToolContext {
    ToolContext {
        session_id: "ses_edit".to_string(),
        directory: dir.to_path_buf(),
        cwd: dir.to_path_buf(),
        cancel: None,
        whole_read: false,
    }
}

#[tokio::test]
async fn reports_line_numbers_on_multiple_matches_and_fuzzy_hint_on_miss() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("code.rs");
    fs::write(
        &file,
        "fn alpha() {\n    let x = 1;\n}\nfn beta() {\n    let x = 1;\n}\nfn compute_gamma(val: i64) {\n    println!(\"{val}\");\n}\n",
    )
    .unwrap();

    let multi = EditTool
        .execute(
            &ctx(dir.path()),
            json!({
                "path": "code.rs",
                "oldString": "    let x = 1;",
                "newString": "    let x = 2;"
            }),
        )
        .await
        .unwrap_err();
    assert!(multi.message.contains("lines: 2, 5"), "{}", multi.message);

    let fuzzy = EditTool
        .execute(
            &ctx(dir.path()),
            json!({
                "path": "code.rs",
                "oldString": "fn compute_gamma(other: usize) {",
                "newString": "fn compute_gamma(other: u64) {"
            }),
        )
        .await
        .unwrap_err();
    assert!(fuzzy.message.contains("compute_gamma"), "{}", fuzzy.message);
    assert!(
        fuzzy.message.contains("Closest matching lines"),
        "{}",
        fuzzy.message
    );

    let endings = EditTool
        .execute(
            &ctx(dir.path()),
            json!({
                "path": "code.rs",
                "oldString": "fn nonexistent_endings()\n",
                "newString": "fn nonexistent_endings()\r\n"
            }),
        )
        .await
        .unwrap_err();
    assert!(
        endings.message.contains("Could not find oldString"),
        "{}",
        endings.message
    );
}

#[tokio::test]
async fn edit_miss_without_fuzzy_anchor_includes_preview_snippet() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("preview.txt");
    let mut body = String::new();
    for idx in 1..=30 {
        use std::fmt::Write as _;
        let _ = writeln!(body, "entry_{idx:02} = value_{idx:02}");
    }
    fs::write(&file, body).unwrap();

    let err = EditTool
        .execute(
            &ctx(dir.path()),
            json!({
                "path": "preview.txt",
                "oldString": "zzz_completely_unrelated_xyz",
                "newString": "replacement"
            }),
        )
        .await
        .unwrap_err();
    assert!(
        err.message
            .contains("No close match found. Preview of preview.txt (first 20 of 30 lines"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("1: entry_01 = value_01"),
        "{}",
        err.message
    );
    assert!(
        err.message.contains("20: entry_20 = value_20"),
        "{}",
        err.message
    );
    assert!(
        !err.message.contains("21: entry_21 = value_21"),
        "{}",
        err.message
    );
}
