use super::*;
use serde_json::json;

#[test]
fn places_unique_snippet_on_exact_line_and_supports_snake_case() {
    let file = "line 1\nline 2\nconst x = 1;\nline 4\n";
    let input = json!({
        "target_content": "const x = 1;",
        "replacement_content": "const x = 2;",
        "start_line": 2
    });
    let preview =
        antigravity_edit_patch("src/main.rs", Some(&input), None, Some(file)).expect("preview");
    let EditDiffPreview::Patch { text, is_snippet } = preview else {
        panic!("expected patch");
    };
    assert!(!is_snippet);
    assert!(text.contains("@@ -3,1 +3,1 @@\n-const x = 1;\n+const x = 2;\n"));
    assert!(!is_snippet_patch(&text));
}

#[test]
fn shifts_multiple_chunks_and_omits_ambiguous_or_mixed() {
    let file = "a\nb\nc\nd\ne\nf\n";
    let multi = json!({
        "ReplacementChunks": [
            {
                "TargetContent": "b",
                "ReplacementContent": "b1\nb2",
                "StartLine": 1
            },
            {
                "TargetContent": "e",
                "ReplacementContent": "e1",
                "StartLine": 4
            }
        ]
    });
    let preview =
        antigravity_edit_patch("foo.txt", Some(&multi), None, Some(file)).expect("multi patch");
    let EditDiffPreview::Patch { text, is_snippet } = preview else {
        panic!("expected placed patch");
    };
    assert!(!is_snippet);
    assert!(text.contains("@@ -2,1 +2,2 @@"));
    assert!(text.contains("@@ -5,1 +6,1 @@"));

    let dup_file = "x\ny\nx\n";
    let dup_edit = json!({
        "TargetContent": "x",
        "ReplacementContent": "z"
    });
    let snippet_preview =
        antigravity_edit_patch("dup.txt", Some(&dup_edit), None, Some(dup_file)).expect("snippet");
    let EditDiffPreview::Patch { text, is_snippet } = snippet_preview else {
        panic!("expected snippet");
    };
    assert!(is_snippet);
    assert!(is_snippet_patch(&text));

    let bad_eol = json!({
        "TargetContent": "x",
        "ReplacementContent": "z\n"
    });
    assert_eq!(
        antigravity_edit_patch("eol.txt", Some(&bad_eol), None, Some(dup_file)),
        Some(EditDiffPreview::Omitted)
    );
}
