use axum::http::header::{
    ACCEPT_RANGES, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_NONE_MATCH, LAST_MODIFIED,
};
use axum::http::{Method, StatusCode};
use escape_server::router;

use crate::support::{create_file_symlink, get, harness, json, request};

#[tokio::test]
async fn read_text_file_with_validators() {
    let harness = harness();
    let app = router(harness.state);

    let (status, headers, bytes) = get(&app, "/api/fs/read/text.txt").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"hello world");
    assert_eq!(headers.get(CONTENT_TYPE).unwrap(), "text/plain");
    assert_eq!(headers.get(ACCEPT_RANGES).unwrap(), "bytes");
    assert_eq!(headers.get("cache-control").unwrap(), "no-cache");

    let etag = headers.get(ETAG).unwrap().to_str().unwrap().to_owned();
    assert!(etag.starts_with('"') && etag.ends_with('"'), "{etag}");
    assert_eq!(etag.len(), 66, "quoted sha256 hex");
    assert!(etag[1..65].chars().all(|value| value.is_ascii_hexdigit()));
    let last_modified = headers.get(LAST_MODIFIED).unwrap().to_str().unwrap();
    assert!(last_modified.ends_with(" GMT"), "{last_modified}");

    // Conditional request, exact and weak forms.
    for candidate in [etag.clone(), format!("W/{etag}"), "*".to_owned()] {
        let (status, headers, bytes) = request(
            &app,
            Method::GET,
            "/api/fs/read/text.txt",
            &[(IF_NONE_MATCH.as_str(), candidate.as_str())],
        )
        .await;
        assert_eq!(status, StatusCode::NOT_MODIFIED, "{candidate}");
        assert!(bytes.is_empty());
        assert_eq!(headers.get(ETAG).unwrap().to_str().unwrap(), etag);
    }

    // A non-matching validator still returns the body.
    let (status, _, bytes) = request(
        &app,
        Method::GET,
        "/api/fs/read/text.txt",
        &[(IF_NONE_MATCH.as_str(), "\"nope\"")],
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"hello world");
}

#[tokio::test]
async fn read_binary_uses_octet_stream() {
    let harness = harness();
    let app = router(harness.state);

    let (status, headers, bytes) = get(&app, "/api/fs/read/binary.bin").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(CONTENT_TYPE).unwrap(),
        "application/octet-stream"
    );
    assert_eq!(bytes, vec![0u8, 1, 2, 255]);

    let (status, headers, bytes) = get(&app, "/api/fs/read/empty.txt").await;
    assert_eq!(status, StatusCode::OK);
    assert!(bytes.is_empty());
    assert_eq!(headers.get(CONTENT_TYPE).unwrap(), "text/plain");
}

#[tokio::test]
async fn single_ranges_return_partial_content() {
    let harness = harness();
    let app = router(harness.state);

    for (range, expected, content_range) in [
        ("bytes=0-4", "hello", "bytes 0-4/11"),
        ("bytes=6-", "world", "bytes 6-10/11"),
        ("bytes=-5", "world", "bytes 6-10/11"),
        ("bytes=0-999", "hello world", "bytes 0-10/11"),
    ] {
        let (status, headers, bytes) = request(
            &app,
            Method::GET,
            "/api/fs/read/text.txt",
            &[("range", range)],
        )
        .await;
        assert_eq!(status, StatusCode::PARTIAL_CONTENT, "{range}");
        assert_eq!(bytes, expected.as_bytes(), "{range}");
        assert_eq!(
            headers.get(CONTENT_RANGE).unwrap().to_str().unwrap(),
            content_range,
            "{range}"
        );
        assert_eq!(headers.get(ACCEPT_RANGES).unwrap(), "bytes");
    }

    // Multiple and malformed ranges fall back to the full response.
    for range in ["bytes=0-1,4-5", "bytes=abc", "chunks=0-1"] {
        let (status, _, bytes) = request(
            &app,
            Method::GET,
            "/api/fs/read/text.txt",
            &[("range", range)],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{range}");
        assert_eq!(bytes, b"hello world", "{range}");
    }

    // A range beyond EOF is unsatisfiable.
    let (status, headers, bytes) = request(
        &app,
        Method::GET,
        "/api/fs/read/text.txt",
        &[("range", "bytes=99-100")],
    )
    .await;
    assert_eq!(status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert!(bytes.is_empty());
    assert_eq!(headers.get(CONTENT_RANGE).unwrap(), "bytes */11");
}

#[tokio::test]
async fn head_has_headers_but_no_body() {
    let harness = harness();
    let app = router(harness.state);

    let (status, headers, bytes) = request(&app, Method::HEAD, "/api/fs/read/text.txt", &[]).await;
    assert_eq!(status, StatusCode::OK);
    assert!(bytes.is_empty());
    assert_eq!(headers.get(CONTENT_TYPE).unwrap(), "text/plain");
    assert!(headers.get(ETAG).is_some());
    assert!(headers.get(LAST_MODIFIED).is_some());
}

#[tokio::test]
async fn read_directory_and_missing_file_errors() {
    let harness = harness();
    let app = router(harness.state);

    let (status, _, bytes) = get(&app, "/api/fs/read/sub").await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let body = json(&bytes);
    assert_eq!(body["_tag"], "IsDirectoryError");
    assert_eq!(body["path"], "sub");

    let (status, _, bytes) = get(&app, "/api/fs/read/nope.txt").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = json(&bytes);
    assert_eq!(body["_tag"], "FileNotFoundError");
    assert_eq!(body["path"], "nope.txt");
}

/// Mirrors `MAX_READ_BYTES` in the route: the documented 64 MiB read cap.
const MAX_READ_BYTES: u64 = 64 * 1024 * 1024;

#[tokio::test]
async fn read_oversized_regular_file_is_413() {
    let harness = harness();
    let huge = harness.root.join("huge.bin");
    let file = std::fs::File::create(&huge).unwrap();
    file.set_len(MAX_READ_BYTES + 1).unwrap();
    drop(file);

    let app = router(harness.state);

    // The size check rejects before opening, so no 64 MiB is ever buffered.
    let (status, _, bytes) = get(&app, "/api/fs/read/huge.bin").await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(json(&bytes)["_tag"], "RequestTooLargeError");

    // Ranges on a regular file inside the cap still stream from the bytes read.
    let (status, headers, bytes) = request(
        &app,
        Method::GET,
        "/api/fs/read/text.txt",
        &[("range", "bytes=0-4")],
    )
    .await;
    assert_eq!(status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(bytes, b"hello");
    assert_eq!(headers.get(CONTENT_RANGE).unwrap(), "bytes 0-4/11");
}

#[tokio::test]
async fn read_follows_symlink_to_regular_file_inside_location() {
    let harness = harness();
    let target = harness.root.join("text.txt");
    let link = harness.root.join("link.txt");
    if !create_file_symlink(&target, &link) {
        eprintln!("skipping symlink assertion: no symlink privilege");
        return;
    }

    let app = router(harness.state);
    let (status, headers, bytes) = get(&app, "/api/fs/read/link.txt").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(bytes, b"hello world");
    assert_eq!(headers.get(CONTENT_TYPE).unwrap(), "text/plain");
}

/// Devices and FIFOs must never be opened; `fs::read` on `/dev/zero` would
/// exhaust memory and reading a FIFO with no writer blocks forever.
#[cfg(unix)]
#[tokio::test]
async fn read_rejects_non_regular_files() {
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use escape_server::AppState;

    let harness = harness();
    let info = harness.state.info().clone();
    let fifo = harness.root.join("pipe");
    let made = std::process::Command::new("mkfifo")
        .arg(&fifo)
        .status()
        .is_ok_and(|status| status.success());

    let app = router(harness.state);
    if made {
        let (status, _, bytes) =
            tokio::time::timeout(Duration::from_secs(5), get(&app, "/api/fs/read/pipe"))
                .await
                .expect("a FIFO must not block the read route");
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(json(&bytes)["_tag"], "FileNotFoundError");

        // Listing and finding never misreport a FIFO as a regular file.
        let (status, _, bytes) = get(&app, "/api/fs/list").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            !json(&bytes)["data"]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry["name"] == "pipe"),
            "FIFO leaked into the listing"
        );

        let (status, _, bytes) = get(&app, "/api/fs/find?query=pipe").await;
        assert_eq!(status, StatusCode::OK);
        assert!(
            json(&bytes)["data"].as_array().unwrap().is_empty(),
            "FIFO leaked into find"
        );
    } else {
        eprintln!("skipping FIFO assertion: mkfifo unavailable");
    }

    // The canonical device node answers like a missing file instead of
    // streaming forever.
    if Path::new("/dev/zero").exists() {
        let state = AppState::new(info, None, PathBuf::from("/dev"));
        let dev = router(state);
        let (status, _, bytes) =
            tokio::time::timeout(Duration::from_secs(5), get(&dev, "/api/fs/read/zero"))
                .await
                .expect("a device must not block the read route");
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert_eq!(json(&bytes)["_tag"], "FileNotFoundError");
    }
}
