use super::*;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn ctx(dir: &Path) -> ToolContext {
    ToolContext {
        session_id: "ses_grep".to_string(),
        directory: dir.to_path_buf(),
        cwd: dir.to_path_buf(),
        cancel: None,
        whole_read: false,
    }
}

#[tokio::test]
async fn skips_binary_files_with_nul_bytes() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("binary.bin"), b"\x00needle\n").unwrap();
    fs::write(dir.path().join("text.rs"), "let needle = 1;\n").unwrap();

    let result = GrepTool
        .execute(&ctx(dir.path()), json!({"pattern": "needle"}))
        .await
        .expect("grep should succeed");
    let output = result.output.expect("text output");
    assert!(output.contains("text.rs"), "{output}");
    assert!(!output.contains("binary.bin"), "{output}");
}

#[tokio::test]
async fn grep_skips_protected_secret_files_and_direct_file_target() {
    let dir = TempDir::new().unwrap();
    let acp_path = dir.path().join("acp-profiles.json");
    fs::write(&acp_path, "{\"token\":\"SECRET_NEEDLE\"}\n").unwrap();
    fs::write(
        dir.path().join("antigravity-oauth-token.json"),
        "\"SECRET_NEEDLE\"\n",
    )
    .unwrap();
    fs::write(dir.path().join("clean.rs"), "// SECRET_NEEDLE\n").unwrap();

    let dir_result = GrepTool
        .execute(&ctx(dir.path()), json!({"pattern": "SECRET_NEEDLE"}))
        .await
        .expect("directory grep should succeed");
    let dir_output = dir_result.output.expect("text output");
    assert!(dir_output.contains("clean.rs"), "{dir_output}");
    assert!(!dir_output.contains("acp-profiles.json"), "{dir_output}");
    assert!(
        !dir_output.contains("antigravity-oauth-token.json"),
        "{dir_output}"
    );

    let direct_result = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({
                "pattern": "SECRET_NEEDLE",
                "path": acp_path.to_string_lossy(),
            }),
        )
        .await
        .expect("direct file grep should not error");
    let direct_output = direct_result.output.expect("text output");
    assert_eq!(direct_output, "No matches found");
    assert_eq!(direct_result.metadata.expect("meta")["matches"], json!(0));
}

#[tokio::test]
async fn grep_supports_modes_context_exclude_offset_and_missing_hints() {
    let dir = TempDir::new().unwrap();
    fs::write(
        dir.path().join("alpha.rs"),
        "top\nfn target_one() {\n    body\n}\n",
    )
    .unwrap();
    fs::write(
        dir.path().join("beta.rs"),
        "fn target_one() {}\nfn target_two() {}\n",
    )
    .unwrap();
    fs::write(dir.path().join("alpha.test.rs"), "fn target_one() {}\n").unwrap();

    let files_mode = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({
                "pattern": "target_one",
                "output_mode": "files_with_matches",
                "exclude": "*.test.rs"
            }),
        )
        .await
        .unwrap();
    let files_out = files_mode.output.unwrap();
    assert!(files_out.contains("alpha.rs"), "{files_out}");
    assert!(files_out.contains("beta.rs"), "{files_out}");
    assert!(!files_out.contains("alpha.test.rs"), "{files_out}");

    let count_mode = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({
                "pattern": "target_",
                "output_mode": "count",
                "exclude": "*.test.rs"
            }),
        )
        .await
        .unwrap();
    let count_out = count_mode.output.unwrap();
    assert!(count_out.contains("alpha.rs: 1"), "{count_out}");
    assert!(count_out.contains("beta.rs: 2"), "{count_out}");

    let ctx_mode = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({
                "pattern": "target_one",
                "path": "alpha.rs",
                "before": 1,
                "after": 1
            }),
        )
        .await
        .unwrap();
    let ctx_out = ctx_mode.output.unwrap();
    assert!(ctx_out.contains("Line 1- top"), "{ctx_out}");
    assert!(ctx_out.contains("Line 2: fn target_one()"), "{ctx_out}");
    assert!(ctx_out.contains("Line 3-     body"), "{ctx_out}");

    let paged = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({
                "pattern": "target_",
                "path": "beta.rs",
                "offset": 1,
                "limit": 1
            }),
        )
        .await
        .unwrap();
    let paged_out = paged.output.unwrap();
    assert!(paged_out.contains("target_two"), "{paged_out}");
    assert!(!paged_out.contains("target_one"), "{paged_out}");

    let miss = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({"pattern": "target", "path": "alph.rs"}),
        )
        .await
        .unwrap_err();
    assert!(miss.message.contains("alpha.rs"), "{}", miss.message);
}

#[tokio::test]
async fn includes_gitignore_by_default_and_filters_when_no_ignore_is_false() {
    let dir = TempDir::new().unwrap();
    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".gitignore"), "node_modules/\n").unwrap();
    fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
    fs::write(
        dir.path().join("node_modules/pkg/index.js"),
        "export const SECRET_MARKER = 42;\n",
    )
    .unwrap();
    fs::write(dir.path().join("app.js"), "console.log('clean');\n").unwrap();

    let default_res = GrepTool
        .execute(&ctx(dir.path()), json!({"pattern": "SECRET_MARKER"}))
        .await
        .expect("default grep succeeds");
    let meta = default_res.metadata.unwrap();
    assert_eq!(meta["matches"], 1);
    let out = default_res.output.unwrap();
    assert!(out.contains("node_modules/pkg/index.js"), "{out}");

    let ignored = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({"pattern": "SECRET_MARKER", "no_ignore": false}),
        )
        .await
        .expect("no_ignore=false grep succeeds");
    assert_eq!(ignored.metadata.unwrap()["matches"], 0);
}
