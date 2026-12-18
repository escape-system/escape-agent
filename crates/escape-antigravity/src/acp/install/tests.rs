use super::*;
use crate::acp::archive::ArchiveFormat;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::json;
use std::io::Write;
use tempfile::tempdir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

fn build_single_tar_gz(name: &str, payload: &[u8]) -> Vec<u8> {
    let mut tar = Vec::new();
    let mut hdr = [0_u8; 512];
    hdr[..name.len()].copy_from_slice(name.as_bytes());
    hdr[100..108].copy_from_slice(b"0000755\0");
    let size_str = format!("{:011o}\0", payload.len());
    hdr[124..136].copy_from_slice(size_str.as_bytes());
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    hdr[148..156].fill(b' ');
    let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    hdr[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    tar.extend_from_slice(&hdr);
    tar.extend_from_slice(payload);
    let rem = payload.len() % 512;
    if rem != 0 {
        tar.resize(tar.len() + (512 - rem), 0);
    }
    tar.resize(tar.len() + 1024, 0);

    let mut enc = GzEncoder::new(Vec::new(), Compression::fast());
    enc.write_all(&tar).expect("gz write");
    enc.finish().expect("gz finish")
}

async fn spawn_release_server(
    manifest: serde_json::Value,
    archive_bytes: Vec<u8>,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local addr");
    let base = format!("http://{addr}");
    let handle = tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                break;
            };
            let manifest = manifest.clone();
            let archive = archive_bytes.clone();
            tokio::spawn(async move {
                let mut buf = [0_u8; 2048];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, content_type, body): (&str, &str, Vec<u8>) =
                    if path.starts_with("/manifests/") {
                        (
                            "200 OK",
                            "application/json",
                            serde_json::to_vec(&manifest).expect("json"),
                        )
                    } else if path == "/release.tar.gz" {
                        ("200 OK", "application/octet-stream", archive)
                    } else {
                        ("404 Not Found", "text/plain", b"not found".to_vec())
                    };
                let header = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(header.as_bytes()).await;
                let _ = sock.write_all(&body).await;
            });
        }
    });
    (base, handle)
}

#[test]
fn cli_target_and_official_manifest_validation_work() {
    assert_eq!(
        cli_target("linux", "x86_64", false).as_deref(),
        Some("linux_amd64")
    );
    assert_eq!(
        cli_target("linux", "aarch64", true).as_deref(),
        Some("linux_arm64_musl")
    );
    assert_eq!(
        cli_target("macos", "aarch64", false).as_deref(),
        Some("darwin_arm64")
    );

    let good_manifest = json!({
        "version": "1.5.22",
        "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.22-1710000000/linux-x64/cli_linux_x64.tar.gz",
        "sha512": "a".repeat(128)
    });
    let asset =
        parse_cli_manifest(&good_manifest, "linux", "x86_64", false).expect("valid manifest");
    assert_eq!(asset.version, "1.5.22");
    assert_eq!(asset.format, ArchiveFormat::TarGz);

    let evil_manifest = json!({
        "version": "1.5.22",
        "url": "https://evil.example/cli_linux_x64.tar.gz",
        "sha512": "a".repeat(128)
    });
    assert!(parse_cli_manifest(&evil_manifest, "linux", "x86_64", false).is_none());
}

#[test]
fn acp_registry_parser_extracts_binary_entry() {
    let reg = json!({
        "agents": [{
            "id": "antigravity",
            "version": "1.5.22",
            "distribution": {
                "binary": {
                    "linux_amd64": {
                        "archive": "https://example.invalid/agy.tar.gz",
                        "cmd": "./antigravity",
                        "sha256": "b".repeat(64)
                    }
                }
            }
        }]
    });
    let asset = parse_acp_registry_asset(&reg, "linux_amd64").expect("parsed");
    assert_eq!(asset.executable_name, "antigravity");
    assert_eq!(asset.format, ArchiveFormat::TarGz);
    assert_eq!(asset.sha256, Some("b".repeat(64)));
}

#[tokio::test]
async fn offline_manifest_fetch_and_digest_rejection_work() {
    let archive = build_single_tar_gz("bin/antigravity", b"not-a-real-binary");
    let manifest = json!({
        "version": "1.5.22",
        "url": "placeholder",
        "sha512": "0".repeat(128),
        "executable_name": "antigravity",
        "format": "tar.gz"
    });
    let (base, server) = spawn_release_server(manifest, archive).await;

    let managed_root = tempdir().expect("tempdir");
    let mut cfg = InstallerConfig::new(managed_root.path().to_path_buf());
    cfg.manifest_base_url = format!("{base}/manifests");
    cfg.min_free_bytes = 1024;
    cfg.skip_official_url_check = true;
    let installer = AntigravityInstaller::new(cfg);

    let checked = installer
        .check_latest_manifest()
        .await
        .expect("manifest check");
    assert_eq!(checked.version, "1.5.22");

    let bad_asset = ReleaseAsset {
        version: "1.5.22".to_owned(),
        url: format!("{base}/release.tar.gz"),
        sha512: Some("0".repeat(128)),
        sha256: None,
        executable_name: "antigravity".to_owned(),
        format: ArchiveFormat::TarGz,
    };
    let err = installer
        .install_asset(&bad_asset)
        .await
        .expect_err("digest mismatch fails closed");
    assert!(err.to_string().contains("digest"));
    assert_eq!(installer.state().await.phase, InstallPhase::Failed);

    server.abort();
}

#[test]
fn registry_url_ignores_query_df_handles_spaces_and_active_record_rejects_traversal() {
    let reg = json!({
        "agents": [{
            "id": "antigravity",
            "version": "1.5.22",
            "distribution": {
                "binary": {
                    "linux_amd64": {
                        "archive": "https://cdn.example.invalid/agy.tar.gz?token=abc&sig=123",
                        "cmd": "./antigravity",
                        "sha256": "c".repeat(64)
                    }
                }
            }
        }]
    });
    let asset = parse_acp_registry_asset(&reg, "linux_amd64").expect("parsed with query");
    assert_eq!(asset.format, ArchiveFormat::TarGz);

    let df_out = "Filesystem 1024-blocks Used Available Capacity Mounted on\n//nas/My Share 100000 40000 60000 40% /Volumes/My Disk\n";
    assert_eq!(
        channel::parse_df_pk_available_bytes(df_out),
        Some(60_000 * 1024)
    );

    let managed = tempdir().expect("tempdir");
    let release_id = "d".repeat(64);
    let rel_dir = managed.path().join("releases").join(&release_id);
    fs::create_dir_all(&rel_dir).expect("mkdir");
    fs::write(managed.path().join("outside-bin"), b"evil").expect("outside");
    write_active_record(managed.path(), &release_id).expect("write active");
    write_install_record(
        &rel_dir,
        &InstalledReleaseRecord {
            release_id: release_id.clone(),
            version: "1.5.22".to_owned(),
            executable_rel: "../../outside-bin".to_owned(),
        },
    )
    .expect("write record");
    assert!(read_active_managed(managed.path()).is_none());
}
