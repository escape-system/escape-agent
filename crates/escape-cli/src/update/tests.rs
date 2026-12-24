use std::fs;

use axum::Router;
use axum::body::Body;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::get;
use escape_antigravity::acp::archive::sha256_hex;
use escape_config::UpdateChannel;
use serde_json::json;

use super::download::{build_download_client, download_verified, fetch_text_pinned};
use super::github::{
    check_latest_release, is_newer, parse_sha256sums, platform_archive_name, validate_download_url,
};
use super::state::{UpdatePhase, UpdateState, load_json, save_json};
use super::swap::{atomic_swap, cleanup_old_binaries, restore_from_backups};

#[test]
fn semver_comparison_handles_v_prefix_and_prerelease() {
    assert!(is_newer("v0.10.0", "0.9.8"));
    assert!(is_newer("0.10.0", "0.10.0-rc.1"));
    assert!(is_newer("0.10.0-rc.2", "0.10.0-rc.1"));
    assert!(!is_newer("0.9.8", "0.9.8"));
    assert!(!is_newer("0.9.7", "0.9.8"));
    assert!(!is_newer("0.10.0-rc.1", "0.10.0"));
}

#[test]
fn platform_archive_names_match_release_workflow() {
    let (linux, _) = platform_archive_name("v0.10.0", "linux", "x86_64").unwrap();
    assert_eq!(linux, "escape-agent-0.10.0-linux-x86_64.tar.gz");
    let (win, _) = platform_archive_name("0.10.0", "windows", "x86_64").unwrap();
    assert_eq!(win, "escape-agent-0.10.0-windows-x86_64.zip");
    assert!(platform_archive_name("0.10.0", "macos", "aarch64").is_err());
}

#[test]
fn download_url_allowlist_pins_github_origin() {
    assert!(
        validate_download_url(
            "https://github.com/escape-system/escape-agent/releases/download/v0.10.0/escape-agent-0.10.0-linux-x86_64.tar.gz",
            false
        )
        .is_ok()
    );
    assert!(
        validate_download_url(
            "https://objects.githubusercontent.com/github-production-release-asset/123",
            false
        )
        .is_ok()
    );
    assert!(validate_download_url("https://evil.example/payload.tar.gz", false).is_err());
    assert!(
        validate_download_url(
            "https://github.com/other/repo/releases/download/v1.0.0/a.tar.gz",
            false
        )
        .is_err()
    );
    assert!(
        validate_download_url(
            "http://github.com/escape-system/escape-agent/releases/download/v0.10.0/a.tar.gz",
            false
        )
        .is_err()
    );
}

#[test]
fn parse_sha256sums_handles_binary_marker_and_rejects_bad_hex() {
    let hash = "a".repeat(64);
    let body = format!("{hash} *escape-agent-0.10.0-linux-x86_64.tar.gz\n");
    assert_eq!(
        parse_sha256sums(&body, "escape-agent-0.10.0-linux-x86_64.tar.gz").as_deref(),
        Some(hash.as_str())
    );
    assert!(parse_sha256sums("not-a-hash file.tar.gz\n", "file.tar.gz").is_none());
}

#[test]
fn quarantine_prevents_reinstall_loop_until_removed() {
    let mut state = UpdateState::default();
    assert!(!state.is_quarantined("v0.10.0"));
    state.quarantine("v0.10.0", "health failed".to_owned(), 100);
    assert!(state.is_quarantined("0.10.0"));
    assert!(state.unquarantine("v0.10.0"));
    assert!(!state.is_quarantined("0.10.0"));
}

#[test]
fn atomic_swap_and_rollback_preserve_binary_and_web_dist() {
    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("escape-agent");
    let web = tmp.path().join("web/dist");
    fs::create_dir_all(&web).unwrap();
    fs::write(&bin, b"old-bin").unwrap();
    fs::write(web.join("index.html"), b"old-ui").unwrap();

    let staged_dir = tmp.path().join("staged");
    let staged_web = staged_dir.join("web/dist");
    fs::create_dir_all(&staged_web).unwrap();
    let staged_bin = staged_dir.join("escape-agent");
    fs::write(&staged_bin, b"new-bin").unwrap();
    fs::write(staged_web.join("index.html"), b"new-ui").unwrap();

    let staged = super::swap::StagedRelease {
        binary: staged_bin,
        web_dist: staged_web,
    };
    let backups = atomic_swap(&bin, Some(&web), &staged, "100").unwrap();
    assert_eq!(fs::read(&bin).unwrap(), b"new-bin");
    assert_eq!(fs::read(web.join("index.html")).unwrap(), b"new-ui");

    let state = UpdateState {
        phase: UpdatePhase::Restarting,
        bin_path: Some(bin.clone()),
        bin_backup_path: Some(backups.bin_backup),
        web_dist_path: Some(web.clone()),
        web_dist_backup_path: backups.web_dist_backup,
        ..UpdateState::default()
    };
    restore_from_backups(&state, false).unwrap();
    assert_eq!(fs::read(&bin).unwrap(), b"old-bin");
    assert_eq!(fs::read(web.join("index.html")).unwrap(), b"old-ui");

    let old_marker = tmp.path().join("escape-agent.old-123");
    fs::write(&old_marker, b"stale").unwrap();
    cleanup_old_binaries(&bin);
    assert!(!old_marker.exists());

    let state_file = tmp.path().join("update-state.json");
    save_json(&state_file, &state).unwrap();
    let reloaded: UpdateState = load_json(&state_file).unwrap().unwrap();
    assert_eq!(reloaded.phase, UpdatePhase::Restarting);
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn github_check_supports_etag_304_and_verified_range_download() {
    let payload = b"fake-release-archive-bytes-for-testing-0123456789".to_vec();
    let expected_hash = sha256_hex(&payload);
    let sums = format!("{expected_hash}  escape-agent-0.10.0-linux-x86_64.tar.gz\n");

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let base = format!("http://{addr}");
    let archive_url = format!("{base}/escape-agent-0.10.0-linux-x86_64.tar.gz");
    let sums_url = format!("{base}/SHA256SUMS");

    let payload_dl = payload.clone();
    let app = Router::new()
        .route(
            "/repos/escape-system/escape-agent/releases/latest",
            get(move |headers: HeaderMap| {
                let archive_url = archive_url.clone();
                let sums_url = sums_url.clone();
                async move {
                    if headers
                        .get(header::IF_NONE_MATCH)
                        .and_then(|v| v.to_str().ok())
                        == Some("\"etag-v10\"")
                    {
                        return StatusCode::NOT_MODIFIED.into_response();
                    }
                    let body = json!({
                        "tag_name": "v0.10.0",
                        "html_url": "https://github.com/escape-system/escape-agent/releases/tag/v0.10.0",
                        "body": "Release notes",
                        "prerelease": false,
                        "assets": [
                            {
                                "name": "escape-agent-0.10.0-linux-x86_64.tar.gz",
                                "browser_download_url": archive_url,
                                "size": 49
                            },
                            {
                                "name": "SHA256SUMS",
                                "browser_download_url": sums_url
                            }
                        ]
                    });
                    ([(header::ETAG, "\"etag-v10\"")], axum::Json(body)).into_response()
                }
            }),
        )
        .route(
            "/SHA256SUMS",
            get(move || {
                let sums = sums.clone();
                async move { sums }
            }),
        )
        .route(
            "/escape-agent-0.10.0-linux-x86_64.tar.gz",
            get(move |headers: HeaderMap| {
                let bytes = payload_dl.clone();
                async move {
                    if let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                        && let Some(start_str) = range.strip_prefix("bytes=").and_then(|s| s.strip_suffix('-'))
                        && let Ok(start) = start_str.parse::<usize>()
                        && start < bytes.len()
                    {
                        return (StatusCode::PARTIAL_CONTENT, Body::from(bytes[start..].to_vec()))
                            .into_response();
                    }
                    (StatusCode::OK, Body::from(bytes)).into_response()
                }
            }),
        );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let api = super::github::build_api_client().unwrap();
    let first = check_latest_release(
        &api,
        &base,
        UpdateChannel::Stable,
        None,
        None,
        "linux",
        "x86_64",
    )
    .await
    .unwrap();
    let super::github::CheckResult::Release(info) = first else {
        panic!("expected release");
    };
    assert_eq!(info.version, "0.10.0");
    assert_eq!(info.etag.as_deref(), Some("\"etag-v10\""));

    let second = check_latest_release(
        &api,
        &base,
        UpdateChannel::Stable,
        info.etag.as_deref(),
        None,
        "linux",
        "x86_64",
    )
    .await
    .unwrap();
    assert!(matches!(
        second,
        super::github::CheckResult::NotModified { .. }
    ));

    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("release.tar.gz");
    // Seed partial file to prove Range resume + SHA256 verify works end-to-end.
    fs::write(dest.with_extension("part"), &payload[..10]).unwrap();
    let dl = build_download_client(true).unwrap();
    let fetched_sums = fetch_text_pinned(&dl, &info.sha256sums.url, None, true)
        .await
        .unwrap();
    let sha = parse_sha256sums(&fetched_sums, &info.archive.name).unwrap();
    let total = download_verified(&dl, &info.archive.url, &dest, &sha, None, true, |_, _| {})
        .await
        .unwrap();
    assert_eq!(total, payload.len() as u64);
    assert_eq!(fs::read(&dest).unwrap(), payload);

    // Bad SHA must fail verification.
    let bad_dest = tmp.path().join("bad.tar.gz");
    assert!(
        download_verified(
            &dl,
            &info.archive.url,
            &bad_dest,
            &"0".repeat(64),
            None,
            true,
            |_, _| {}
        )
        .await
        .is_err()
    );

    server.abort();
}

#[tokio::test]
async fn download_verified_resets_part_file_on_http_416() {
    let payload = b"fresh-release-archive-bytes-after-416-reset".to_vec();
    let expected_hash = sha256_hex(&payload);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let archive_url = format!("http://{addr}/archive.tar.gz");
    let payload_dl = payload.clone();
    let app = Router::new().route(
        "/archive.tar.gz",
        get(move |headers: HeaderMap| {
            let bytes = payload_dl.clone();
            async move {
                if headers.contains_key(header::RANGE) {
                    return StatusCode::RANGE_NOT_SATISFIABLE.into_response();
                }
                (StatusCode::OK, Body::from(bytes)).into_response()
            }
        }),
    );
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let dest = tmp.path().join("archive.tar.gz");
    // Seed an oversized corrupt `.part` file to force HTTP 416.
    fs::write(dest.with_extension("part"), vec![b'x'; payload.len() + 32]).unwrap();
    let dl = build_download_client(true).unwrap();
    let total = download_verified(
        &dl,
        &archive_url,
        &dest,
        &expected_hash,
        None,
        true,
        |_, _| {},
    )
    .await
    .unwrap();
    assert_eq!(total, payload.len() as u64);
    assert_eq!(fs::read(&dest).unwrap(), payload);

    server.abort();
}

#[cfg(unix)]
#[test]
fn verify_binary_version_drains_large_stderr_without_deadlock() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let stderr_file = tmp.path().join("stderr.bin");
    fs::write(&stderr_file, vec![b'e'; 128 * 1024]).unwrap();
    let script = tmp.path().join("fake-escape-agent");
    fs::write(
        &script,
        format!(
            "#!/bin/sh\ncat '{}' >&2\necho 'escape-agent 1.2.3'\n",
            stderr_file.display()
        ),
    )
    .unwrap();
    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();

    super::swap::verify_binary_version(&script, "1.2.3").unwrap();
}

#[test]
fn pid_alive_and_watchdog_rollback_skip_db_restore_while_server_alive() {
    let self_pid = std::process::id();
    assert!(super::watchdog::pid_alive(self_pid));

    let tmp = tempfile::tempdir().unwrap();
    let bin = tmp.path().join("escape-agent");
    let bin_bak = tmp.path().join("escape-agent.bak-1");
    let db = tmp.path().join("escape.db");
    let db_wal = tmp.path().join("escape.db-wal");
    let db_shm = tmp.path().join("escape.db-shm");
    let db_bak = tmp.path().join("escape.db.bak-1");
    fs::write(&bin, b"new-bin").unwrap();
    fs::write(&bin_bak, b"old-bin").unwrap();
    fs::write(&db, b"live-db").unwrap();
    fs::write(&db_wal, b"live-wal").unwrap();
    fs::write(&db_shm, b"live-shm").unwrap();
    fs::write(&db_bak, b"backup-db").unwrap();

    let state = UpdateState {
        phase: UpdatePhase::HealthChecking,
        to_version: Some("0.13.0".to_owned()),
        bin_path: Some(bin.clone()),
        bin_backup_path: Some(bin_bak),
        db_path: Some(db.clone()),
        db_backup_path: Some(db_bak),
        pre_update_user_version: Some(1),
        old_pid: Some(self_pid),
        new_pid: Some(self_pid),
        watchdog_pid: Some(4242),
        supervised: true,
        ..UpdateState::default()
    };
    let state_file = tmp.path().join("update-state.json");
    super::watchdog::execute_rollback(&state_file, state, "health timeout".to_owned()).unwrap();

    assert_eq!(fs::read(&bin).unwrap(), b"old-bin");
    assert_eq!(fs::read(&db).unwrap(), b"live-db");
    assert!(db_wal.exists());
    assert!(db_shm.exists());

    let reloaded: UpdateState = load_json(&state_file).unwrap().unwrap();
    assert_eq!(reloaded.phase, UpdatePhase::RollingBack);
    assert!(reloaded.watchdog_pid.is_none());
    assert!(
        reloaded
            .rollback_reason
            .as_deref()
            .is_some_and(|r| r.contains("skipped DB restore"))
    );
    let raw = fs::read_to_string(&state_file).unwrap();
    assert!(
        !raw.contains("watchdogPid"),
        "None field must be omitted: {raw}"
    );
}
