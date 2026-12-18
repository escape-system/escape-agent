use std::fs;
use std::time::Instant;

use escape_tools::read::MAX_FILE_BYTES;
use escape_tools::util::with_region_endings;
use escape_tools::webfetch::html_to_text;
use escape_tools::{
    CodeMapTool, EditTool, GrepTool, PatchTool, ReadTool, SymbolEditTool, Tool, WriteTool,
};
use serde_json::json;
use tempfile::TempDir;

use super::common::{ctx, read};

#[cfg(unix)]
#[tokio::test]
async fn symlink_to_protected_secret_is_blocked_across_file_tools() {
    let dir = TempDir::new().expect("tempdir");
    let secret_dir = dir.path().join(".ssh");
    fs::create_dir_all(&secret_dir).expect("mkdir");
    let secret = secret_dir.join("id_rsa");
    fs::write(&secret, "PRIVATE KEY MATERIAL").expect("write secret");
    let link = dir.path().join("harmless.txt");
    std::os::unix::fs::symlink(&secret, &link).expect("symlink");

    assert!(
        ReadTool
            .execute(&ctx(dir.path()), json!({"path": "harmless.txt"}))
            .await
            .is_err()
    );
    assert!(
        WriteTool
            .execute(
                &ctx(dir.path()),
                json!({"path": "harmless.txt", "content": "x"})
            )
            .await
            .is_err()
    );
    assert!(
        EditTool
            .execute(
                &ctx(dir.path()),
                json!({
                    "path": "harmless.txt",
                    "oldString": "PRIVATE",
                    "newString": "PUBLIC"
                })
            )
            .await
            .is_err()
    );
    let patch_text = "*** Begin Patch\n*** Update File: harmless.txt\n@@\n-PRIVATE KEY MATERIAL\n+SAFE\n*** End Patch\n";
    assert!(
        PatchTool
            .execute(&ctx(dir.path()), json!({"patchText": patch_text}))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn edit_rejects_missing_old_string_when_new_string_matches_elsewhere() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("target.rs");
    fs::write(&file, "fn keep() {\n    let x = 1;\n}\n").expect("write");

    let err = EditTool
        .execute(
            &ctx(dir.path()),
            json!({
                "path": "target.rs",
                "oldString": "let completely_absent = 999;",
                "newString": "let x = 1;"
            }),
        )
        .await
        .expect_err("bogus oldString must not be treated as already applied");
    assert!(
        err.message.contains("oldString") || err.message.contains("match"),
        "unexpected error: {}",
        err.message
    );
}

#[tokio::test]
async fn patch_add_preserves_utf8_bom_and_rejects_oversized_move() {
    let dir = TempDir::new().expect("tempdir");
    let bom_add = "\u{feff}*** Begin Patch\n*** Add File: added_bom.txt\n+\u{feff}line1\n+line2\n*** End Patch\n";
    let clean_patch = bom_add.strip_prefix('\u{feff}').expect("bom stripped");
    PatchTool
        .execute(&ctx(dir.path()), json!({"patchText": clean_patch}))
        .await
        .expect("patch add");
    let raw_added = fs::read(dir.path().join("added_bom.txt")).expect("read added");
    assert!(
        raw_added.starts_with(&[0xEF, 0xBB, 0xBF]),
        "BOM must be preserved on Add File"
    );

    let max_bytes = usize::try_from(MAX_FILE_BYTES).expect("fits usize");
    let big_src = dir.path().join("big.txt");
    fs::write(&big_src, vec![b'a'; max_bytes + 16]).expect("write big");
    let move_patch =
        "*** Begin Patch\n*** Update File: big.txt\n*** Move to: moved.txt\n*** End Patch\n";
    assert!(
        PatchTool
            .execute(&ctx(dir.path()), json!({"patchText": move_patch}))
            .await
            .is_err(),
        "oversized file move must be rejected"
    );
}

#[tokio::test]
async fn grep_preserves_after_context_at_limit() {
    let dir = TempDir::new().expect("tempdir");
    fs::write(
        dir.path().join("sample.txt"),
        "before\nNEEDLE one\nafter one\nafter two\nNEEDLE two\nafter three\n",
    )
    .expect("write");

    let res = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({
                "pattern": "NEEDLE",
                "output_mode": "content",
                "after": 2,
                "limit": 1
            }),
        )
        .await
        .expect("grep");
    let out = res.output.expect("output");
    assert!(out.contains("NEEDLE one"), "{out}");
    assert!(out.contains("after one"), "missing after-1 at limit: {out}");
    assert!(out.contains("after two"), "missing after-2 at limit: {out}");
    assert!(
        !out.contains("NEEDLE two"),
        "second match beyond limit=1 must not appear: {out}"
    );
}

#[test]
fn util_text_large_region_endings_completes_under_cell_guard() {
    use std::fmt::Write as _;
    let mut before = String::new();
    let mut after = String::new();
    for i in 0..5000 {
        let _ = write!(before, "line {i}\r\n");
        let _ = writeln!(after, "line {i}_edit");
    }
    let started = Instant::now();
    let out = with_region_endings(&before, &after, "\r\n");
    assert!(
        started.elapsed().as_secs() < 5,
        "large line alignment took too long"
    );
    assert!(out.contains("line 0_edit\r\n"));
    assert!(out.contains("line 4999_edit\r\n"));
}

#[test]
fn webfetch_html_to_text_handles_quoted_gt_script_comments_and_entities() {
    let html = concat!(
        "<p><a title=\"x > y\">Click here</a></p>",
        "<script>const marker = \"<!--\"; alert(1);</script>",
        "<p>Visible &AMP; decoded</p>"
    );
    let text = html_to_text(html);
    assert!(text.contains("Click here"), "{text}");
    assert!(!text.contains("alert(1)"), "{text}");
    assert!(text.contains("Visible & decoded"), "{text}");
}

#[tokio::test]
async fn code_map_rejects_invalid_parameter_bounds() {
    let dir = TempDir::new().expect("tempdir");
    fs::write(dir.path().join("lib.rs"), "pub fn alpha() {}\n").expect("write");

    for bad in [
        json!({"operation": "outline", "start_line": 10, "end_line": 2}),
        json!({"operation": "outline", "limit": 0}),
        json!({"operation": "pattern", "query": "alpha", "context_lines": 99}),
        json!({"operation": "outline", "max_tokens": 10}),
    ] {
        assert!(
            CodeMapTool
                .execute(&ctx(dir.path()), bad.clone())
                .await
                .is_err(),
            "expected bounds error for {bad}"
        );
    }
}

#[tokio::test]
async fn symbol_edit_preserves_docs_and_raw_string_braces() {
    let dir = TempDir::new().expect("tempdir");
    let file = dir.path().join("lib.rs");
    fs::write(
        &file,
        "pub fn decoy() {\n    let s = r#\"pub fn fake() {} }\"#;\n    let _ = s;\n}\n\n/// Important doc\n#[inline]\npub fn target() -> i32 {\n    1\n}\n",
    )
    .expect("write");

    SymbolEditTool
        .execute(
            &ctx(dir.path()),
            json!({
                "operation": "replace",
                "path": "lib.rs",
                "symbol": "target",
                "content": "pub fn target() -> i32 {\n    42\n}"
            }),
        )
        .await
        .expect("symbol_edit replace");

    let updated = read(&file);
    assert_eq!(
        updated.matches("/// Important doc").count(),
        1,
        "doc comment duplicated or lost:\n{updated}"
    );
    assert_eq!(
        updated.matches("#[inline]").count(),
        1,
        "attribute duplicated or lost:\n{updated}"
    );
    assert!(updated.contains("42"), "{updated}");
    assert!(updated.contains("r#\"pub fn fake() {} }\"#"), "{updated}");
}

#[tokio::test]
async fn code_map_affected_avoids_stem_collisions() {
    let dir = TempDir::new().expect("tempdir");
    fs::create_dir_all(dir.path().join("src")).expect("mkdir src");
    fs::create_dir_all(dir.path().join("tests")).expect("mkdir tests");
    fs::write(dir.path().join("src/foo.rs"), "pub fn foo() {}\n").expect("write");
    fs::write(dir.path().join("tests/test_foo.rs"), "fn t() { foo(); }\n").expect("write");
    fs::write(
        dir.path().join("tests/test_foobar.rs"),
        "fn t() { foobar(); }\n",
    )
    .expect("write");

    let res = CodeMapTool
        .execute(
            &ctx(dir.path()),
            json!({"operation": "affected", "query": "src/foo.rs"}),
        )
        .await
        .expect("affected");
    let out = res.output.expect("output");
    assert!(out.contains("test_foo.rs"), "{out}");
    assert!(
        !out.contains("test_foobar.rs"),
        "unrelated stem foobar matched:\n{out}"
    );
}
