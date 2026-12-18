use std::fs;

use serde_json::json;
use tempfile::TempDir;

use escape_tools::{EditTool, PatchTool, ReadTool, Tool, WriteTool};

use super::common::{ctx, read};

#[tokio::test]
async fn edit_exact_replace_all_and_unicode_tier() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("a.txt");
    fs::write(&file, "one two one").unwrap();
    let result = EditTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "a.txt", "oldString": "one", "newString": "X", "replaceAll": true}),
        )
        .await
        .unwrap();
    assert_eq!(read(&file), "X two X");
    assert!(result.output.unwrap().contains("2 replacements"));

    let file = dir.path().join("b.txt");
    fs::write(&file, "He said \u{201c}hello\u{201d} today").unwrap();
    EditTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "b.txt", "oldString": "\"hello\"", "newString": "'hi'"}),
        )
        .await
        .unwrap();
    assert_eq!(read(&file), "He said 'hi' today");
}

#[tokio::test]
async fn edit_line_trim_tier_and_crlf_remap() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("trim.txt");
    fs::write(&file, "foo   \nbar\n").unwrap();
    EditTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "trim.txt", "oldString": "foo    ", "newString": "baz"}),
        )
        .await
        .unwrap();
    assert_eq!(read(&file), "baz\nbar\n");

    let file = dir.path().join("crlf.txt");
    fs::write(&file, "a\r\nb\r\n").unwrap();
    EditTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "crlf.txt", "oldString": "a\nb", "newString": "c\nd"}),
        )
        .await
        .unwrap();
    assert_eq!(fs::read(&file).unwrap(), b"c\r\nd\r\n");
}

#[tokio::test]
async fn edit_ambiguous_and_missing_match_errors() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("a.txt");
    fs::write(&file, "x x").unwrap();

    let error = EditTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "a.txt", "oldString": "x", "newString": "y"}),
        )
        .await
        .unwrap_err();
    assert!(error.message.contains("Found 2 matches"));

    let error = EditTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "a.txt", "oldString": "zzz", "newString": "y"}),
        )
        .await
        .unwrap_err();
    assert!(error.message.contains("Could not find oldString"));
}

#[tokio::test]
async fn edit_indented_tier_idempotent_retry_and_concurrent_file_locking() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("code.rs");
    fs::write(
        &file,
        "impl Server {\n    fn alpha(&self) -> i32 {\n        1\n    }\n\n    fn beta(&self) -> i32 {\n        2\n    }\n}\n",
    )
    .unwrap();

    // 1. Indentation-shifted unique block match re-indents newString to match file indentation.
    EditTool
        .execute(
            &ctx(dir.path()),
            json!({
                "path": "code.rs",
                "oldString": "fn alpha(&self) -> i32 {\n    1\n}",
                "newString": "fn alpha(&self) -> i32 {\n    10\n}"
            }),
        )
        .await
        .unwrap();
    assert!(read(&file).contains("    fn alpha(&self) -> i32 {\n        10\n    }"));

    // 2. Repeating the already-applied edit succeeds idempotently instead of failing.
    let retry = EditTool
        .execute(
            &ctx(dir.path()),
            json!({
                "path": "code.rs",
                "oldString": "    fn alpha(&self) -> i32 {\n        1\n    }",
                "newString": "    fn alpha(&self) -> i32 {\n        10\n    }"
            }),
        )
        .await
        .unwrap();
    assert!(retry.output.unwrap().contains("already present"));

    // 3. Missing oldString with a recognizable anchor line includes numbered context lines.
    let err = EditTool
        .execute(
            &ctx(dir.path()),
            json!({
                "path": "code.rs",
                "oldString": "    fn beta(&self) -> i32 {\n        999\n    }",
                "newString": "    fn beta(&self) -> i32 {\n        20\n    }"
            }),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("Could not find oldString"));
    assert!(err.message.contains("Closest matching lines in code.rs"));
    assert!(err.message.contains("fn beta(&self) -> i32"));

    // 4. Concurrent same-file edits serialize via per-file lock so neither edit is lost.
    let shared = dir.path().join("concurrent.txt");
    let lines: Vec<String> = (1..=20).map(|i| format!("line_{i} = old\n")).collect();
    let initial = lines.concat();
    fs::write(&shared, &initial).unwrap();

    let mut set = tokio::task::JoinSet::new();
    for i in 1..=20 {
        let c = ctx(dir.path());
        set.spawn(async move {
            EditTool
                .execute(
                    &c,
                    json!({
                        "path": "concurrent.txt",
                        "oldString": format!("line_{i} = old"),
                        "newString": format!("line_{i} = new")
                    }),
                )
                .await
                .unwrap();
        });
    }
    while let Some(res) = set.join_next().await {
        res.unwrap();
    }
    let final_text = read(&shared);
    for i in 1..=20 {
        assert!(
            final_text.contains(&format!("line_{i} = new\n")),
            "concurrent edit for line_{i} was lost"
        );
    }
}

#[tokio::test]
async fn write_preserves_bom_and_creates_parents() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("bom.txt");
    fs::write(&file, b"\xef\xbb\xbfold").unwrap();
    WriteTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "bom.txt", "content": "new"}),
        )
        .await
        .unwrap();
    let bytes = fs::read(&file).unwrap();
    assert!(bytes.starts_with(&[0xEF, 0xBB, 0xBF]));
    assert_eq!(&bytes[3..], b"new");

    WriteTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "deep/nested/file.txt", "content": "hi"}),
        )
        .await
        .unwrap();
    assert_eq!(read(&dir.path().join("deep/nested/file.txt")), "hi");
}

#[tokio::test]
async fn read_pagination_binary_and_clamping() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("lines.txt");
    fs::write(&file, "1\n2\n3\n4\n5\n").unwrap();
    let result = ReadTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "lines.txt", "offset": 2, "limit": 2}),
        )
        .await
        .unwrap();
    let output = result.output.unwrap();
    assert!(output.contains("Read file lines.txt, lines 2-3"));
    assert!(output.contains("2: 2\n3: 3"));
    assert!(output.contains("[Output truncated. Continue reading with offset: 4]"));
    assert_eq!(result.metadata.unwrap()["truncated"].as_bool(), Some(true));

    let binary = dir.path().join("binary.dat");
    fs::write(&binary, b"a\0b").unwrap();
    let error = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "binary.dat"}))
        .await
        .unwrap_err();
    assert!(error.message.contains("Cannot read binary file"));

    let long = dir.path().join("long.txt");
    fs::write(&long, "a".repeat(2100)).unwrap();
    let output = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "long.txt"}))
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(output.contains("... (line truncated to 2000 chars)"));
}

#[tokio::test]
async fn read_directory_listing_is_sorted_dirs_first() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join("sub")).unwrap();
    fs::write(dir.path().join("a.txt"), "a").unwrap();
    let output = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "."}))
        .await
        .unwrap()
        .output
        .unwrap();
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(lines[0], "Read directory ., entries 1-2");
    assert_eq!(lines[1], "sub/");
    assert_eq!(lines[2], "a.txt");
}

#[tokio::test]
async fn patch_add_update_delete_and_move() {
    let dir = TempDir::new().unwrap();
    let added = dir.path().join("new.txt");
    let result = PatchTool
        .execute(
            &ctx(dir.path()),
            json!({"patchText": "*** Begin Patch\n*** Add File: new.txt\n+hello\n+world\n*** End Patch\n"}),
        )
        .await
        .unwrap();
    assert_eq!(read(&added), "hello\nworld\n");
    assert!(result.output.unwrap().contains("A new.txt"));

    let update_target = dir.path().join("f.txt");
    fs::write(&update_target, "a\nb\nc\n").unwrap();
    PatchTool
        .execute(
            &ctx(dir.path()),
            json!({"patchText": "*** Begin Patch\n*** Update File: f.txt\n@@\n a\n-b\n+B\n c\n*** End Patch\n"}),
        )
        .await
        .unwrap();
    assert_eq!(read(&update_target), "a\nB\nc\n");

    let move_source = dir.path().join("m.txt");
    fs::write(&move_source, "old\n").unwrap();
    PatchTool
        .execute(
            &ctx(dir.path()),
            json!({"patchText": "*** Begin Patch\n*** Update File: m.txt\n*** Move to: moved.txt\n@@\n-old\n+new\n*** End Patch\n"}),
        )
        .await
        .unwrap();
    assert!(!move_source.exists());
    assert_eq!(read(&dir.path().join("moved.txt")), "new\n");

    let deleted = dir.path().join("gone.txt");
    fs::write(&deleted, "x\n").unwrap();
    let result = PatchTool
        .execute(
            &ctx(dir.path()),
            json!({"patchText": "*** Begin Patch\n*** Delete File: gone.txt\n*** End Patch\n"}),
        )
        .await
        .unwrap();
    assert!(!deleted.exists());
    assert!(result.output.unwrap().contains("D gone.txt"));
}

#[tokio::test]
async fn patch_partial_failure_applies_nothing() {
    let dir = TempDir::new().unwrap();
    let result = PatchTool
        .execute(
            &ctx(dir.path()),
            json!({"patchText": "*** Begin Patch\n*** Add File: created.txt\n+x\n*** Delete File: missing.txt\n*** End Patch\n"}),
        )
        .await;
    let error = result.unwrap_err();
    assert!(error.message.contains("patch verification failed"));
    assert!(!dir.path().join("created.txt").exists());
}
