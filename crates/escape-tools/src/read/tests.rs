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
    assert_eq!(MAX_MEDIA_BYTES, 10 * 1024 * 1024);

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
    assert!(
        error.message.contains(&(MAX_MEDIA_BYTES + 1).to_string()),
        "{}",
        error.message
    );
    assert!(
        error.message.contains(&MAX_MEDIA_BYTES.to_string()),
        "{}",
        error.message
    );
    assert!(error.message.contains("10 MiB"), "{}", error.message);
    assert!(
        error.message.contains("Resize") || error.message.contains("compress"),
        "{}",
        error.message
    );
    assert_eq!(
        error.metadata.as_ref().expect("metadata")["code"],
        "file_too_large"
    );
    assert_eq!(
        error.metadata.as_ref().expect("metadata")["limit"],
        MAX_MEDIA_BYTES
    );
    assert_eq!(
        error.metadata.as_ref().expect("metadata")["size"],
        MAX_MEDIA_BYTES + 1
    );
}

#[tokio::test]
async fn rejects_empty_image_and_pdf_files() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("empty.png"), b"").unwrap();
    fs::write(dir.path().join("empty.pdf"), b"").unwrap();

    for (name, kind) in [("empty.png", "image"), ("empty.pdf", "PDF")] {
        let error = ReadTool
            .execute(&ctx(dir.path()), json!({"path": name}))
            .await
            .unwrap_err();
        assert!(error.message.contains("Empty"), "{}", error.message);
        assert!(error.message.contains(kind), "{}", error.message);
        assert!(error.message.contains("0 bytes"), "{}", error.message);
        assert_eq!(
            error.metadata.as_ref().expect("metadata")["code"],
            "empty_media"
        );
    }
}

#[tokio::test]
async fn valid_png_returns_named_file_part_with_single_line_base64() {
    let dir = TempDir::new().unwrap();
    // Minimal 1x1 transparent PNG.
    let png_bytes: Vec<u8> = vec![
        0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
    ];
    fs::write(dir.path().join("pixel.png"), &png_bytes).unwrap();

    let result = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "pixel.png"}))
        .await
        .unwrap();
    assert_eq!(result.output.as_deref(), Some("Image read successfully"));
    let content = result.content.expect("content parts");
    let parts = content.as_array().expect("array");
    assert_eq!(parts.len(), 2);
    assert_eq!(parts[0]["type"], "text");
    assert_eq!(parts[1]["type"], "file");
    assert_eq!(parts[1]["mime"], "image/png");
    assert_eq!(parts[1]["name"], "pixel.png");

    let uri = parts[1]["uri"].as_str().expect("uri");
    let encoded = uri
        .strip_prefix("data:image/png;base64,")
        .expect("data url prefix");
    assert!(!encoded.is_empty());
    assert!(
        !encoded.chars().any(char::is_whitespace),
        "base64 must be single-line without whitespace"
    );
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(encoded)
        .expect("valid base64");
    assert_eq!(decoded, png_bytes);
}

#[tokio::test]
async fn rejects_svg_disguised_as_png_including_mid_file_polyglot() {
    let dir = TempDir::new().unwrap();

    // Pure SVG markup saved with a `.png` extension.
    fs::write(
        dir.path().join("fake.png"),
        b"<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"1\" height=\"1\"/></svg>",
    )
    .unwrap();
    let fake_err = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "fake.png"}))
        .await
        .unwrap_err();
    assert!(fake_err.message.contains("SVG"), "{}", fake_err.message);
    assert_eq!(
        fake_err.metadata.as_ref().expect("metadata")["code"],
        "unsupported_media_svg"
    );

    // PNG magic header + padding pushing `<svg>` far past head/tail inspection windows.
    let mut polyglot = b"\x89PNG\r\n\x1a\n".to_vec();
    polyglot.resize(8192, b'A');
    polyglot.extend_from_slice(b"<svg onload=\"alert(1)\"></svg>");
    polyglot.resize(16384, b'B');
    fs::write(dir.path().join("polyglot.png"), &polyglot).unwrap();
    let poly_err = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "polyglot.png"}))
        .await
        .unwrap_err();
    assert!(poly_err.message.contains("SVG"), "{}", poly_err.message);
    assert_eq!(
        poly_err.metadata.as_ref().expect("metadata")["code"],
        "unsupported_media_svg"
    );

    // Raster magic bytes disguised with `.svg` extension.
    fs::write(dir.path().join("wrong_ext.svg"), b"\x89PNG\r\n\x1a\nrest").unwrap();
    let ext_err = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "wrong_ext.svg"}))
        .await
        .unwrap_err();
    assert!(ext_err.message.contains("SVG"), "{}", ext_err.message);
    assert_eq!(
        ext_err.metadata.as_ref().expect("metadata")["code"],
        "unsupported_media_svg"
    );

    // Legitimate `.svg` source files remain readable as text.
    fs::write(
        dir.path().join("icon.svg"),
        "<svg xmlns=\"http://www.w3.org/2000/svg\"/>\n",
    )
    .unwrap();
    let text_svg = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "icon.svg"}))
        .await
        .unwrap();
    assert!(text_svg.content.is_none());
    assert!(
        text_svg.output.as_deref().unwrap().contains("1: <svg"),
        "{:?}",
        text_svg.output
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

#[tokio::test]
async fn streams_paginated_slice_from_file_over_10_mib() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("huge.log");
    {
        let mut file = File::create(&path).unwrap();
        let line = format!("{}\n", "a".repeat(120));
        for i in 0..95_000 {
            if i < 5 {
                writeln!(file, "header-{i}").unwrap();
            } else {
                file.write_all(line.as_bytes()).unwrap();
            }
        }
    }
    assert!(fs::metadata(&path).unwrap().len() > MAX_FILE_BYTES);

    let res = ReadTool
        .execute(
            &ctx(dir.path()),
            json!({"path": "huge.log", "offset": 2, "limit": 3}),
        )
        .await
        .expect("paged streaming read should succeed above MAX_FILE_BYTES");
    let out = res.output.unwrap();
    assert!(out.contains("Read file huge.log, lines 2-4"), "{out}");
    assert!(
        out.contains("2: header-1\n3: header-2\n4: header-3"),
        "{out}"
    );
    assert!(out.contains("Continue reading with offset: 5"), "{out}");
    assert_eq!(res.metadata.unwrap()["truncated"], true);
}

#[cfg(unix)]
#[tokio::test]
async fn list_directory_handles_symlinks_to_files_dirs_and_broken_links() {
    use std::os::unix::fs::symlink;

    let dir = TempDir::new().unwrap();
    let sub = dir.path().join("real_dir");
    fs::create_dir(&sub).unwrap();
    fs::write(dir.path().join("real_file.txt"), "hi").unwrap();
    symlink(&sub, dir.path().join("link_dir")).unwrap();
    symlink(
        dir.path().join("real_file.txt"),
        dir.path().join("link_file"),
    )
    .unwrap();
    symlink(dir.path().join("missing"), dir.path().join("broken_link")).unwrap();

    let res = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "."}))
        .await
        .unwrap();
    let output = res.output.unwrap();
    let lines: Vec<&str> = output.lines().collect();
    assert_eq!(
        &lines[1..],
        &[
            "link_dir/",
            "real_dir/",
            "broken_link",
            "link_file",
            "real_file.txt"
        ]
    );
}

#[test]
fn cloud_placeholder_predicates_and_svg_ns_ci() {
    assert!(windows_attributes_are_placeholder(FILE_ATTRIBUTE_OFFLINE));
    assert!(windows_attributes_are_placeholder(
        FILE_ATTRIBUTE_RECALL_ON_OPEN
    ));
    assert!(windows_attributes_are_placeholder(
        FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS
    ));
    assert!(!windows_attributes_are_placeholder(0x20 | 0x80));
    assert!(macos_flags_are_placeholder(SF_DATALESS));
    assert!(!macos_flags_are_placeholder(0x8000));

    assert!(contains_svg_payload(b"pad HTTP://WWW.W3.ORG/2000/SVG pad"));
    assert!(contains_svg_payload(b"pad <SvG > pad"));
    assert!(contains_svg_payload(b"pad </SVG> pad"));
    assert!(!contains_svg_payload(b"ordinary png payload bytes"));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn pseudo_file_read_finishes_quickly() {
    if !Path::new("/proc/self/pagemap").exists() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let started = std::time::Instant::now();
    let res = ReadTool
        .execute(&ctx(dir.path()), json!({"path": "/proc/self/pagemap"}))
        .await;
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    assert!(res.is_err());
}
