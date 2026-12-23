use std::fs;
use std::time::Instant;

use escape_tools::read::MAX_FILE_BYTES;
use escape_tools::util::with_region_endings;
use escape_tools::webfetch::html_to_text;
use escape_tools::{CodeMapTool, EditTool, GrepTool, PatchTool, SymbolEditTool, Tool};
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
        escape_tools::ReadTool
            .execute(&ctx(dir.path()), json!({"path": "harmless.txt"}))
            .await
            .is_err()
    );
    assert!(
        escape_tools::WriteTool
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
        json!({"operation": "pattern", "query": "alpha", "context_lines": 99}),
        json!({"operation": "outline", "max_tokens": 10}),
        json!({"operation": "pack_task", "query": "alpha", "partitions": 99}),
        json!({"operation": "connect", "query": "alpha -> beta", "depth": 99}),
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

#[tokio::test]
async fn grammar_llm_all_keys_populated_payloads_fall_back_to_defaults() {
    use escape_tools::{GlobTool, ReadTool, ShellTool};

    let dir = TempDir::new().expect("tempdir");
    let nested = dir.path().join("a/b/c");
    fs::create_dir_all(&nested).expect("mkdir nested");
    fs::write(dir.path().join("top.rs"), "pub fn alpha() {}\n").expect("write top");
    fs::write(
        nested.join("deep.rs"),
        "top_ctx\npub fn needle_target() {}\nbottom_ctx\n",
    )
    .expect("write deep");

    // 1. `read`: offset=0, limit=0, whole=false preserves heavy `whole_read` and reads full file.
    let mut big = String::new();
    for i in 1..=2_200 {
        use std::fmt::Write as _;
        let _ = writeln!(big, "line-{i:04}: {}", "x".repeat(30));
    }
    fs::write(dir.path().join("big.txt"), &big).expect("write big");
    let mut heavy = ctx(dir.path());
    heavy.whole_read = true;
    let read_res = ReadTool
        .execute(
            &heavy,
            json!({
                "path": "big.txt",
                "offset": 0,
                "limit": 0,
                "whole": false
            }),
        )
        .await
        .expect("grammar-filled read succeeds");
    assert_eq!(read_res.metadata.as_ref().unwrap()["whole"], true);
    assert_eq!(read_res.metadata.as_ref().unwrap()["truncated"], false);
    assert!(
        read_res
            .output
            .as_deref()
            .unwrap()
            .contains("2200: line-2200:"),
        "heavy whole_read must not be defeated by offset=0/limit=0/whole=false"
    );

    // 2. `glob`: empty path/exclude/sort_by + max_depth=0 + limit=0 finds deeply nested files.
    let glob_res = GlobTool
        .execute(
            &ctx(dir.path()),
            json!({
                "pattern": "**/*.rs",
                "path": "",
                "exclude": "",
                "hidden": true,
                "no_ignore": true,
                "include_dirs": false,
                "max_depth": 0,
                "sort_by": "",
                "limit": 0
            }),
        )
        .await
        .expect("grammar-filled glob succeeds");
    let glob_out = glob_res.output.expect("glob output");
    assert!(glob_out.contains("top.rs"), "{glob_out}");
    assert!(glob_out.contains("a/b/c/deep.rs"), "{glob_out}");

    // 3. `grep`: empty path/include/exclude/output_mode + max_filesize=0 + limit=0 + before/after=0.
    let grep_res = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({
                "pattern": "needle_target",
                "path": "",
                "include": "",
                "exclude": "",
                "output_mode": "",
                "context": 1,
                "before": 0,
                "after": 0,
                "literal": false,
                "caseSensitive": true,
                "hidden": true,
                "no_ignore": true,
                "max_filesize": 0,
                "offset": 0,
                "limit": 0
            }),
        )
        .await
        .expect("grammar-filled grep succeeds");
    let grep_out = grep_res.output.expect("grep output");
    assert!(grep_out.contains("needle_target"), "{grep_out}");
    assert!(
        grep_out.contains("top_ctx"),
        "context=1 preserved: {grep_out}"
    );
    assert!(
        grep_out.contains("bottom_ctx"),
        "context=1 preserved: {grep_out}"
    );

    // 4. `code_intel`: all optional keys populated with "", [], 0, false (including partitions: 0 and 1).
    for partitions in [0, 1] {
        let cm_res = CodeMapTool
            .execute(
                &ctx(dir.path()),
                json!({
                    "operation": "recommend",
                    "path": "",
                    "query": "find impact before editing",
                    "limit": 0,
                    "max_tokens": 0,
                    "rank_by": "",
                    "start_line": 0,
                    "end_line": 0,
                    "compress": false,
                    "queries": [],
                    "partitions": partitions,
                    "adaptive": false,
                    "with_graph": false,
                    "sections": false,
                    "and": "",
                    "not": "",
                    "grep_in": "",
                    "context_lines": 0,
                    "var": "",
                    "flow": "",
                    "depth": 0,
                    "precision": ""
                }),
            )
            .await
            .expect("grammar-filled code_intel succeeds");
        assert!(
            cm_res
                .output
                .as_deref()
                .unwrap_or("")
                .contains("<recommendation"),
            "unexpected output: {:?}",
            cm_res.output
        );
    }

    // 5. `shell`: empty workdir + timeout=0 + background=false runs cleanly with default timeout.
    let shell_res = ShellTool
        .execute(
            &ctx(dir.path()),
            json!({
                "command": "echo ok_grammar",
                "workdir": "   ",
                "timeout": 0,
                "background": false
            }),
        )
        .await
        .expect("grammar-filled shell succeeds");
    assert!(
        shell_res
            .output
            .as_deref()
            .unwrap_or("")
            .contains("ok_grammar"),
        "{:?}",
        shell_res.output
    );
}
