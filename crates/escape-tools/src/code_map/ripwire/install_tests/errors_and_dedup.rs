
#[cfg(unix)]
#[tokio::test]
async fn rejects_bad_checksum_and_failing_sigill_probe() {
    let tmp = TempDir::new().unwrap();
    let archive = build_ripwire_tar_gz(b"#!/bin/sh\necho 'ripwire 0.7.2'\n");
    let srv_bad_sha = start_mock_server(
        "v0.7.2",
        archive,
        Some("0".repeat(64)),
        ArchiveServerMode::Normal,
        0,
    )
    .await;
    let dest_bad = tmp.path().join("bad-sha/ripwire");
    let err = install_ripwire_from_base(&srv_bad_sha.base_url, &dest_bad, Some("v0.7.2"), None)
        .await
        .expect_err("wrong sha rejected");
    assert_eq!(err.code, "checksum_mismatch");
    assert!(!dest_bad.exists());

    let bad_bin_archive = build_ripwire_tar_gz(b"#!/bin/sh\nexit 132\n");
    let srv_probe = start_mock_server(
        "v0.7.2",
        bad_bin_archive,
        None,
        ArchiveServerMode::Normal,
        0,
    )
    .await;
    let dest_probe = tmp.path().join("bad-probe/ripwire");
    let err = install_ripwire_from_base(&srv_probe.base_url, &dest_probe, Some("v0.7.2"), None)
        .await
        .expect_err("SIGILL probe rejected");
    assert_eq!(err.code, "probe_failed");
    assert!(
        err.message.contains("x86-64-v3") || err.message.contains("SIGILL"),
        "{err}"
    );
    assert!(!dest_probe.exists());
}

#[cfg(unix)]
#[test]
fn swap_rolls_back_when_dest_cannot_be_promoted() {
    let tmp = TempDir::new().unwrap();
    let existing = tmp.path().join("ripwire");
    std::fs::write(&existing, b"old-good-binary").unwrap();
    let staged = tmp.path().join("missing-staged");
    let err = swap_staged_into_dest(&staged, &existing).expect_err("missing staged fails");
    assert_eq!(err.code, "install_failed");
    assert_eq!(
        std::fs::read(&existing).unwrap(),
        b"old-good-binary",
        "original executable must be rolled back on failed swap"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn single_flight_dedup_child_runner() {
    let Some(base_url) = std::env::var_os("RW_SINGLE_FLIGHT_BASE") else {
        return;
    };
    let base_url = base_url.to_string_lossy().into_owned();
    let mut handles = Vec::new();
    for _ in 0..4 {
        handles.push(tokio::spawn(async {
            ensure_ripwire_installed(None)
                .await
                .expect("ensure installed")
        }));
    }
    let mut paths = Vec::new();
    for h in handles {
        paths.push(h.await.expect("join"));
    }
    for p in &paths[1..] {
        assert_eq!(p, &paths[0]);
    }
    assert!(base_url.starts_with("http://127.0.0.1:"));
}

#[cfg(unix)]
#[tokio::test]
async fn single_flight_dedup_shares_one_download() {
    let tmp = TempDir::new().unwrap();
    let data_dir = tmp.path().join("data");
    let empty = tmp.path().join("empty");
    std::fs::create_dir_all(&empty).unwrap();
    let archive = build_ripwire_tar_gz(b"#!/bin/sh\necho 'ripwire 0.7.2'\n");
    let srv = start_mock_server("v0.7.2", archive, None, ArchiveServerMode::Normal, 80).await;

    let exe = std::env::current_exe().unwrap();
    let out = tokio::process::Command::new(exe)
        .arg("code_map::ripwire::install::tests::single_flight_dedup_child_runner")
        .arg("--exact")
        .arg("--test-threads=1")
        .env("RW_SINGLE_FLIGHT_BASE", &srv.base_url)
        .env("ESCAPE_RIPWIRE_RELEASE_BASE_URL", &srv.base_url)
        .env("ESCAPE_DATA_DIR", &data_dir)
        .env("HOME", &empty)
        .env("PATH", &empty)
        .env_remove("RIPWIRE_PATH")
        .env_remove("ESCAPE_RIPWIRE_AUTO_INSTALL")
        .output()
        .await
        .expect("spawn child");
    assert!(
        out.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(
        srv.asset_hits.load(Ordering::SeqCst),
        1,
        "concurrent ensure_ripwire_installed calls must share ONE download"
    );
    assert!(data_dir.join("bin/ripwire").exists());
}
