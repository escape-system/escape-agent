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

#[test]
fn confined_pre_edit_rejects_outside_root_and_multibyte_duplicate_never_panics() {
    let dir = tempfile::tempdir().expect("tempdir");
    let root = dir.path().join("workspace");
    let outside = dir.path().join("outside");
    std::fs::create_dir_all(&root).expect("mkdir root");
    std::fs::create_dir_all(&outside).expect("mkdir outside");

    let in_file = root.join("tr.txt");
    let secret_file = outside.join("secret.txt");
    std::fs::write(&in_file, "in-root-content\n").expect("write in");
    std::fs::write(&secret_file, "SECRET_KEY=123\n").expect("write secret");

    assert_eq!(
        read_pre_edit_file_confined(
            std::slice::from_ref(&root),
            Some(&root),
            secret_file.to_str().expect("s")
        ),
        None
    );
    assert_eq!(
        read_pre_edit_file_confined(std::slice::from_ref(&root), Some(&root), "tr.txt").as_deref(),
        Some("in-root-content\n")
    );

    #[cfg(unix)]
    {
        let sym_dir = root.join("link_out");
        std::os::unix::fs::symlink(&outside, &sym_dir).expect("symlink");
        assert_eq!(
            read_pre_edit_file_confined(
                std::slice::from_ref(&root),
                Some(&root),
                sym_dir.join("secret.txt").to_str().expect("s"),
            ),
            None
        );
    }

    // Duplicate multi-byte UTF-8 snippet must advance by char boundary rather than panicking,
    // falling back to an unlocated snippet preview.
    let dup_mb = "şğü🌍 satır\nara\nşğü🌍 satır\n";
    let args = json!({
        "TargetContent": "şğü🌍 satır",
        "ReplacementContent": "güncel"
    });
    assert!(matches!(
        antigravity_edit_patch("tr.txt", Some(&args), None, Some(dup_mb)),
        Some(EditDiffPreview::Patch {
            is_snippet: true,
            ..
        })
    ));
}

#[test]
fn multi_hunk_chunk_does_not_double_shift_second_hunk_header() {
    let old_lines: Vec<String> = (1..=30).map(|i| format!("line {i}")).collect();
    let mut new_lines = old_lines.clone();
    // Modify two separated lines inside one chunk (gap <= 6 lines) adding lines to the first hunk.
    new_lines.splice(
        1..2,
        vec![
            "line 2 A".to_owned(),
            "line 2 B".to_owned(),
            "line 2 C".to_owned(),
        ],
    );
    // Index 10 -> shifted by +2 in new_lines (was index 9 -> 11).
    new_lines[11] = "line 10 EDITED".to_owned();

    let pre_edit = old_lines.join("\n") + "\n";
    let target = old_lines[1..12].join("\n");
    let replacement = new_lines[1..14].join("\n");
    let args = json!({
        "TargetContent": target,
        "ReplacementContent": replacement,
    });
    let Some(EditDiffPreview::Patch { text: patch, .. }) =
        antigravity_edit_patch("multi.txt", Some(&args), None, Some(&pre_edit))
    else {
        panic!("expected patch");
    };
    let headers: Vec<&str> = patch.lines().filter(|l| l.starts_with("@@ ")).collect();
    assert_eq!(headers.len(), 2, "expected 2 hunks in patch: {patch}");
    // Second hunk starts at context line 7 (`old_start = 7`), so `new_start` must reflect the
    // +2 shift once (`+9`), NOT twice (`+11`).
    assert!(
        headers[1].contains("+9,"),
        "second hunk must not double-shift: {headers:?}"
    );
}
