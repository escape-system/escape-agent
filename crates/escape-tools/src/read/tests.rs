use super::*;
use std::fmt::Write as _;
use std::io::Write as _;
use tempfile::TempDir;

fn ctx(dir: &Path) -> ToolContext {
    ToolContext {
        session_id: "ses_read_limits".to_string(),
        directory: dir.to_path_buf(),
        cwd: dir.to_path_buf(),
        cancel: None,
        whole_read: false,
    }
}

fn heavy_ctx(dir: &Path) -> ToolContext {
    ToolContext {
        whole_read: true,
        ..ctx(dir)
    }
}

#[test]
fn bounded_tail_read_stops_one_past_limit() {
    let bytes = read_bounded(io::repeat(b'x'), b"prefix".to_vec(), 8).expect("bounded read");
    assert_eq!(bytes.len(), 9, "reads at most limit + 1 bytes in total");
    assert!(u64::try_from(bytes.len()).unwrap_or(0) > 8);

    let short = read_bounded(io::repeat(b'x'), Vec::new(), 0).expect("bounded read");
    assert_eq!(short.len(), 1);
}

#[test]
fn media_detection_uses_prefix_only() {
    assert_eq!(media_mime(b"\x89PNG\r\n\x1a\nrest"), Some("image/png"));
    assert_eq!(media_mime(b"%PDF-1.7"), Some("application/pdf"));
    assert_eq!(media_mime(b"GIF89a"), Some("image/gif"));
    assert_eq!(media_mime(b"plain text"), None);
}

#[tokio::test]
async fn rejects_text_files_over_the_read_limit() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("huge.txt");
    let file = File::create(&path).unwrap();
    file.set_len(MAX_FILE_BYTES + 1).unwrap();
    drop(file);

    let error = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "huge.txt"}))
        .await
        .unwrap_err();
    assert!(error.message.contains("too large"), "{}", error.message);
    assert_eq!(
        error.metadata.as_ref().expect("metadata")["code"],
        "file_too_large"
    );
    assert_eq!(
        error.metadata.as_ref().expect("metadata")["limit"],
        MAX_FILE_BYTES
    );
}

#[tokio::test]
async fn rejects_media_over_the_media_limit() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("huge.png");
    let mut file = File::create(&path).unwrap();
    file.write_all(b"\x89PNG\r\n\x1a\n").unwrap();
    file.set_len(MAX_MEDIA_BYTES + 1).unwrap();
    drop(file);

    let error = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "huge.png"}))
        .await
        .unwrap_err();
    assert!(error.message.contains("too large"), "{}", error.message);
    assert_eq!(
        error.metadata.as_ref().expect("metadata")["limit"],
        MAX_MEDIA_BYTES
    );
}

#[tokio::test]
async fn small_files_still_read() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("small.txt"), "a\nb\n").unwrap();
    let output = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "small.txt"}))
        .await
        .unwrap()
        .output
        .unwrap();
    assert!(output.contains("1: a"), "{output}");
    assert!(output.contains("2: b"), "{output}");
}

#[tokio::test]
async fn whole_mode_and_heavy_context_read_past_default_limits_without_truncation() {
    let dir = TempDir::new().unwrap();
    let total_lines = 2_600;
    let mut body = String::new();
    for i in 1..=total_lines {
        let _ = writeln!(body, "line-{i:04}: {}", "x".repeat(40));
    }
    assert!(body.len() > MAX_READ_BYTES);
    fs::write(dir.path().join("large.rs"), &body).unwrap();

    // Standard context paginates at 50 KB / 2000 lines.
    let standard = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "large.rs"}))
        .await
        .unwrap();
    assert_eq!(standard.metadata.as_ref().unwrap()["truncated"], true);
    assert!(
        standard
            .output
            .as_deref()
            .unwrap()
            .contains("Continue reading with offset:")
    );

    // Heavy context (`whole_read: true`) reads the entire file untruncated.
    let heavy = ReadTool
        .execute(&heavy_ctx(dir.path()), json!({"path": "large.rs"}))
        .await
        .unwrap();
    assert_eq!(heavy.metadata.as_ref().unwrap()["truncated"], false);
    assert_eq!(heavy.metadata.as_ref().unwrap()["whole"], true);
    assert_eq!(heavy.metadata.as_ref().unwrap()["lines"], total_lines);
    let text = heavy.output.as_deref().unwrap();
    assert!(text.contains("2600: line-2600:"), "must include final line");

    // Explicit `"whole": true` works for any session too (when offset/limit omitted).
    let explicit = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "large.rs", "whole": true}))
        .await
        .unwrap();
    assert_eq!(explicit.metadata.as_ref().unwrap()["truncated"], false);
    assert_eq!(explicit.metadata.as_ref().unwrap()["whole"], true);
    assert!(
        explicit
            .output
            .as_deref()
            .unwrap()
            .contains("2600: line-2600:")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn rejects_device_nodes() {
    let dir = TempDir::new().unwrap();
    for path in ["/dev/zero", "/dev/null"] {
        let error = ReadTool
            .execute(&ctx(dir.path()), json!({"path": path}))
            .await
            .unwrap_err();
        assert!(
            error.message.contains("non-regular"),
            "{path}: {}",
            error.message
        );
    }
}

#[tokio::test]
async fn rejects_binary_file_even_on_paged_text_slice() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("bin.dat"), b"\x00\x01bin\nline2\nline3\n").unwrap();

    let error = ReadTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "bin.dat", "offset": 2, "limit": 2}),
        )
        .await
        .unwrap_err();
    assert!(error.message.contains("binary"), "{}", error.message);
}

#[tokio::test]
async fn paged_read_reports_total_lines_and_missing_file_lists_nearby_entries() {
    let dir = TempDir::new().unwrap();
    let sub = dir.path().join("charts");
    fs::create_dir(&sub).unwrap();
    fs::write(sub.join("barstore.rs"), "1\n2\n3\n4\n5\n").unwrap();
    fs::write(sub.join("acp-profiles.json"), "{}").unwrap();

    let paged = ReadTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "charts/barstore.rs", "offset": 2, "limit": 2}),
        )
        .await
        .unwrap();
    let out = paged.output.unwrap();
    assert!(
        out.contains("Read file charts/barstore.rs, lines 2-3 of 5"),
        "{out}"
    );
    assert_eq!(paged.metadata.unwrap()["lines"], 5);

    let err = ReadTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "charts/barstore_flags.rs"}),
        )
        .await
        .unwrap_err();
    assert!(err.message.contains("File not found:"), "{}", err.message);
    assert!(err.message.contains("barstore.rs"), "{}", err.message);
    assert!(
        !err.message.contains("acp-profiles.json"),
        "{}",
        err.message
    );

    let dir_oob = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "charts", "offset": 99}))
        .await
        .unwrap_err();
    assert!(
        dir_oob.message.contains("out of range"),
        "{}",
        dir_oob.message
    );
}
