use std::ffi::OsStr;
#[cfg(unix)]
use std::io::Write;
use std::path::Path;
#[cfg(unix)]
use std::sync::Arc;
#[cfg(unix)]
use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(unix)]
use flate2::Compression;
#[cfg(unix)]
use flate2::write::GzEncoder;
#[cfg(unix)]
use tempfile::TempDir;
#[cfg(unix)]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(unix)]
use tokio::net::TcpListener;

use super::*;
#[cfg(unix)]
use crate::archive::sha256_hex;

#[cfg(unix)]
fn build_ripwire_tar_gz(script_body: &[u8]) -> Vec<u8> {
    let exe_name = if cfg!(windows) {
        "ripwire.exe"
    } else {
        "ripwire"
    };
    let name = format!("ripwire-0.7.2/{exe_name}");
    let mut tar = Vec::new();
    let mut hdr = [0_u8; 512];
    hdr[..name.len()].copy_from_slice(name.as_bytes());
    let mode_str = format!("{:07o}\0", 0o755_u32);
    hdr[100..108].copy_from_slice(mode_str.as_bytes());
    let size_str = format!("{:011o}\0", script_body.len());
    hdr[124..136].copy_from_slice(size_str.as_bytes());
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    hdr[148..156].fill(b' ');
    let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    let cksum = format!("{sum:06o}\0 ");
    hdr[148..156].copy_from_slice(cksum.as_bytes());
    tar.extend_from_slice(&hdr);
    tar.extend_from_slice(script_body);
    let rem = script_body.len() % 512;
    if rem != 0 {
        tar.resize(tar.len() + (512 - rem), 0);
    }
    tar.resize(tar.len() + 1024, 0);

    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&tar).expect("gz write");
    gz.finish().expect("gz finish")
}

#[cfg(unix)]
#[derive(Clone, Copy)]
enum ArchiveServerMode {
    Normal,
    TruncateFirstThenResume,
    IgnoreRangeOnce,
    Return416Once,
}

#[cfg(unix)]
struct MockReleaseServer {
    base_url: String,
    asset_hits: Arc<AtomicUsize>,
    range_headers: Arc<std::sync::Mutex<Vec<Option<String>>>>,
    task: tokio::task::JoinHandle<()>,
}

#[cfg(unix)]
impl Drop for MockReleaseServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

#[cfg(unix)]
async fn start_mock_server(
    version_tag: &str,
    archive_bytes: Vec<u8>,
    sidecar_override: Option<String>,
    mode: ArchiveServerMode,
    delay_asset_ms: u64,
) -> MockReleaseServer {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base_url = format!("http://{addr}");
    let (asset_name, _) =
        ripwire_asset_for(std::env::consts::OS, std::env::consts::ARCH, version_tag)
            .expect("supported test host");
    let asset_path = format!("/releases/download/{version_tag}/{asset_name}");
    let sha_path = format!("{asset_path}.sha256");
    let sha_body = sidecar_override
        .unwrap_or_else(|| format!("{}  {asset_name}\n", sha256_hex(&archive_bytes)));
    let latest_json = format!(r#"{{"tag_name":"{version_tag}"}}"#);
    let asset_hits = Arc::new(AtomicUsize::new(0));
    let range_headers = Arc::new(std::sync::Mutex::new(Vec::new()));
    let hits_clone = Arc::clone(&asset_hits);
    let ranges_clone = Arc::clone(&range_headers);

    let task = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let asset_bytes = archive_bytes.clone();
            let asset_path = asset_path.clone();
            let sha_path = sha_path.clone();
            let sha_body = sha_body.clone();
            let latest_json = latest_json.clone();
            let hits = Arc::clone(&hits_clone);
            let ranges = Arc::clone(&ranges_clone);
            tokio::spawn(async move {
                let mut buf = vec![0_u8; 8192];
                let Ok(n) = socket.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let mut lines = req.lines();
                let req_line = lines.next().unwrap_or("");
                let path = req_line.split_whitespace().nth(1).unwrap_or("");
                let range_hdr = lines.find_map(|l| {
                    let (k, v) = l.split_once(':')?;
                    k.eq_ignore_ascii_case("range").then(|| v.trim().to_owned())
                });

                if path == "/releases/latest" {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{latest_json}",
                        latest_json.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    return;
                }
                if path == sha_path {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{sha_body}",
                        sha_body.len()
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                    return;
                }
                if path == asset_path {
                    let attempt = hits.fetch_add(1, Ordering::SeqCst);
                    ranges.lock().unwrap().push(range_hdr.clone());
                    if delay_asset_ms > 0 {
                        tokio::time::sleep(Duration::from_millis(delay_asset_ms)).await;
                    }
                    match (mode, attempt, range_hdr.as_deref()) {
                        (ArchiveServerMode::TruncateFirstThenResume, 0, _) => {
                            let half = (asset_bytes.len() / 2).max(1);
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                asset_bytes.len()
                            );
                            let _ = socket.write_all(hdr.as_bytes()).await;
                            let _ = socket.write_all(&asset_bytes[..half]).await;
                            // Drop connection abruptly before sending remaining bytes.
                            let _ = socket.shutdown().await;
                        }
                        (ArchiveServerMode::Return416Once, 0, Some(_)) => {
                            let resp = "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                            let _ = socket.write_all(resp.as_bytes()).await;
                        }
                        (ArchiveServerMode::IgnoreRangeOnce, 0, Some(_)) => {
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                asset_bytes.len()
                            );
                            let _ = socket.write_all(hdr.as_bytes()).await;
                            let _ = socket.write_all(&asset_bytes).await;
                        }
                        (_, _, Some(r)) if r.starts_with("bytes=") => {
                            let start = r
                                .trim_start_matches("bytes=")
                                .trim_end_matches('-')
                                .parse::<usize>()
                                .unwrap_or(0);
                            if start >= asset_bytes.len() {
                                let resp = "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                                let _ = socket.write_all(resp.as_bytes()).await;
                                return;
                            }
                            let slice = &asset_bytes[start..];
                            let end = asset_bytes.len() - 1;
                            let hdr = format!(
                                "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                asset_bytes.len(),
                                slice.len()
                            );
                            let _ = socket.write_all(hdr.as_bytes()).await;
                            let _ = socket.write_all(slice).await;
                        }
                        _ => {
                            let hdr = format!(
                                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                asset_bytes.len()
                            );
                            let _ = socket.write_all(hdr.as_bytes()).await;
                            let _ = socket.write_all(&asset_bytes).await;
                        }
                    }
                    return;
                }
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    )
                    .await;
            });
        }
    });

    MockReleaseServer {
        base_url,
        asset_hits,
        range_headers,
        task,
    }
}

#[test]
fn env_toggle_and_managed_path_precedence() {
    assert!(auto_install_enabled_for(None));
    assert!(auto_install_enabled_for(Some(OsStr::new(""))));
    assert!(auto_install_enabled_for(Some(OsStr::new("1"))));
    assert!(auto_install_enabled_for(Some(OsStr::new("true"))));
    for off in ["0", "false", "FALSE", "no", "Off", " off "] {
        assert!(!auto_install_enabled_for(Some(OsStr::new(off))), "{off}");
    }

    let tmp = Path::new("/tmp/t");
    assert_eq!(
        resolve_managed_ripwire_path_for(
            Some(OsStr::new("/custom/data")),
            Some(OsStr::new("/xdg")),
            Some(OsStr::new("/home/u")),
            None,
            None,
            tmp,
            false
        ),
        PathBuf::from("/custom/data/bin/ripwire")
    );
    assert_eq!(
        resolve_managed_ripwire_path_for(
            None,
            Some(OsStr::new("/xdg")),
            Some(OsStr::new("/home/u")),
            None,
            None,
            tmp,
            false
        ),
        PathBuf::from("/xdg/escape-agent/bin/ripwire")
    );
    assert_eq!(
        resolve_managed_ripwire_path_for(
            None,
            None,
            Some(OsStr::new("/home/u")),
            None,
            None,
            tmp,
            false
        ),
        PathBuf::from("/home/u/.local/share/escape-agent/bin/ripwire")
    );
    assert_eq!(
        resolve_managed_ripwire_path_for(
            None,
            None,
            None,
            Some(OsStr::new("C:\\Users\\u\\AppData\\Local")),
            Some(OsStr::new("C:\\Users\\u")),
            tmp,
            true
        ),
        PathBuf::from("C:\\Users\\u\\AppData\\Local")
            .join("escape-agent")
            .join("bin")
            .join("ripwire.exe")
    );
}

#[test]
fn asset_mapping_url_validation_and_redaction() {
    assert_eq!(
        ripwire_asset_for("linux", "x86_64", "v0.7.2").unwrap(),
        (
            "ripwire-0.7.2-linux-x64.tar.gz".to_owned(),
            ArchiveFormat::TarGz
        )
    );
    assert_eq!(
        ripwire_asset_for("linux", "aarch64", "v0.7.2").unwrap().0,
        "ripwire-0.7.2-linux-arm64.tar.gz"
    );
    assert_eq!(
        ripwire_asset_for("macos", "aarch64", "v0.7.2").unwrap().0,
        "ripwire-0.7.2-macos-arm64.tar.gz"
    );
    assert_eq!(
        ripwire_asset_for("windows", "x86_64", "v0.7.2").unwrap(),
        (
            "ripwire-0.7.2-windows-x64.zip".to_owned(),
            ArchiveFormat::Zip
        )
    );
    let err = ripwire_asset_for("macos", "x86_64", "v0.7.2").unwrap_err();
    assert!(err.message.contains("v0.6.1"), "{err}");
    assert!(err.message.contains("source"), "{err}");

    assert!(validate_endpoint_url("http://example.com/a", false).is_err());
    assert!(validate_endpoint_url("http://example.com/a", true).is_err());
    assert!(validate_endpoint_url("https://evil.example.com/a", false).is_err());
    assert!(validate_endpoint_url("http://127.0.0.1:8080/a", false).is_err());
    assert!(validate_endpoint_url("http://127.0.0.1:8080/a", true).is_ok());
    assert!(validate_endpoint_url("http://[::1]:8080/a", true).is_ok());
    assert!(validate_endpoint_url("http://localhost:8080/a", true).is_ok());
    assert_eq!(
        redact_url("https://user:secret@github.com/a/b?token=abc#frag"),
        "https://github.com/a/b"
    );
}

#[test]
fn parse_sha256_sidecar_accepts_valid_and_rejects_mismatch() {
    let valid = "a".repeat(64);
    assert_eq!(
        parse_sha256_sidecar(&valid, "ripwire.tar.gz").unwrap(),
        valid
    );
    assert_eq!(
        parse_sha256_sidecar(
            &format!("{}  ripwire.tar.gz\n", valid.to_uppercase()),
            "ripwire.tar.gz"
        )
        .unwrap(),
        valid
    );
    assert_eq!(
        parse_sha256_sidecar(&format!("{valid} *./ripwire.tar.gz\n"), "ripwire.tar.gz").unwrap(),
        valid
    );
    assert!(parse_sha256_sidecar("not-a-hash  ripwire.tar.gz", "ripwire.tar.gz").is_err());
    assert!(parse_sha256_sidecar(&format!("{valid}  other.tar.gz"), "ripwire.tar.gz").is_err());
    assert!(parse_sha256_sidecar("", "ripwire.tar.gz").is_err());
}

#[cfg(unix)]
#[tokio::test]
async fn installs_fresh_tar_gz_and_replaces_existing_binary() {
    let tmp = TempDir::new().unwrap();
    let archive = build_ripwire_tar_gz(b"#!/bin/sh\necho 'ripwire 0.7.2'\n");
    let srv = start_mock_server("v0.7.2", archive, None, ArchiveServerMode::Normal, 0).await;
    let dest = tmp.path().join("bin/ripwire");

    let installed = install_ripwire_from_base(&srv.base_url, &dest, None, None)
        .await
        .expect("fresh install");
    assert_eq!(installed, dest);
    assert!(super::super::is_executable_file(&dest));
    assert!(
        std::fs::read_to_string(&dest)
            .unwrap()
            .contains("ripwire 0.7.2")
    );

    // Replace existing binary cleanly via `.old` swap.
    let archive_v2 = build_ripwire_tar_gz(b"#!/bin/sh\necho 'ripwire 0.7.3'\n");
    let srv_v2 = start_mock_server("v0.7.3", archive_v2, None, ArchiveServerMode::Normal, 0).await;
    install_ripwire_from_base(&srv_v2.base_url, &dest, Some("v0.7.3"), None)
        .await
        .expect("upgrade install");
    assert!(
        std::fs::read_to_string(&dest)
            .unwrap()
            .contains("ripwire 0.7.3")
    );
    assert!(!tmp.path().join("bin/.ripwire.old").exists());
}

#[cfg(unix)]
#[tokio::test]
async fn resumable_download_handles_range_416_and_200_reset() {
    let tmp = TempDir::new().unwrap();
    let archive = build_ripwire_tar_gz(b"#!/bin/sh\necho 'ripwire 0.7.2'\n");
    let (asset_name, _) =
        ripwire_asset_for(std::env::consts::OS, std::env::consts::ARCH, "v0.7.2").unwrap();

    // 1. Mid-stream disconnect -> next attempt sends Range: bytes=N- and completes cleanly.
    let srv_resume = start_mock_server(
        "v0.7.2",
        archive.clone(),
        None,
        ArchiveServerMode::TruncateFirstThenResume,
        0,
    )
    .await;
    let dest1 = tmp.path().join("resume/ripwire");
    install_ripwire_from_base(&srv_resume.base_url, &dest1, Some("v0.7.2"), None)
        .await
        .expect("resume install");
    assert_eq!(srv_resume.asset_hits.load(Ordering::SeqCst), 2);
    let ranges = srv_resume.range_headers.lock().unwrap().clone();
    assert!(ranges[0].is_none(), "{ranges:?}");
    assert!(
        ranges[1]
            .as_deref()
            .is_some_and(|h| h.starts_with("bytes=")),
        "{ranges:?}"
    );

    // 2. Oversized/stale .part triggers 416 -> discards partial and restarts from 0.
    let dest2_dir = tmp.path().join("reset416");
    std::fs::create_dir_all(&dest2_dir).unwrap();
    let part2 = dest2_dir.join(format!(".{asset_name}.part"));
    std::fs::write(&part2, vec![b'x'; 50]).unwrap();
    let srv_416 = start_mock_server(
        "v0.7.2",
        archive.clone(),
        None,
        ArchiveServerMode::Return416Once,
        0,
    )
    .await;
    let dest2 = dest2_dir.join("ripwire");
    install_ripwire_from_base(&srv_416.base_url, &dest2, Some("v0.7.2"), None)
        .await
        .expect("416 reset install");
    assert!(srv_416.asset_hits.load(Ordering::SeqCst) >= 2);
    assert!(!part2.exists());

    // 3. Server ignores Range and answers 200 OK -> truncates/restarts cleanly.
    let dest3_dir = tmp.path().join("reset200");
    std::fs::create_dir_all(&dest3_dir).unwrap();
    let part3 = dest3_dir.join(format!(".{asset_name}.part"));
    std::fs::write(&part3, b"stale-prefix-bytes").unwrap();
    let srv_200 = start_mock_server(
        "v0.7.2",
        archive,
        None,
        ArchiveServerMode::IgnoreRangeOnce,
        0,
    )
    .await;
    let dest3 = dest3_dir.join("ripwire");
    install_ripwire_from_base(&srv_200.base_url, &dest3, Some("v0.7.2"), None)
        .await
        .expect("200 reset install");
    assert!(!part3.exists());
}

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
