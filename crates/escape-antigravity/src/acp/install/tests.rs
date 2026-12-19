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

#[derive(Debug)]
struct ChainError(&'static str, Option<Box<ChainError>>);

impl std::fmt::Display for ChainError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for ChainError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.1
            .as_deref()
            .map(|error| error as &(dyn std::error::Error + 'static))
    }
}

const TEST_PEM_CERT: &str = "\
-----BEGIN CERTIFICATE-----
MIIBlzCCAT2gAwIBAgIUXuRomGr2Ye/uq7KaKCjss6l6ReswCgYIKoZIzj0EAwIw
ITEfMB0GA1UEAwwWZXNjYXBlLWFnZW50LXRlc3Qtcm9vdDAeFw0yNjEyMTkwMDU1
NDFaFw0zNjEyMTYwMDU1NDFaMCExHzAdBgNVBAMMFmVzY2FwZS1hZ2VudC10ZXN0
LXJvb3QwWTATBgcqhkjOPQIBBggqhkjOPQMBBwNCAAQMg3sx/xssXMnLAfbhvVuP
K6xRWgzjFIRpukQegMfWKtaBjlrkpuytd//hoUsCyseBTZJ+S7iT9rTEbOupYqve
o1MwUTAdBgNVHQ4EFgQUQeYwNLqn1o7SbzZeJUixWwecST0wHwYDVR0jBBgwFoAU
QeYwNLqn1o7SbzZeJUixWwecST0wDwYDVR0TAQH/BAUwAwEB/zAKBggqhkjOPQQD
AgNIADBFAiEAq7mnq87qudu5nYVi6V7oMZExExrksyFen0l9iycZFp0CICFST0Pc
qOqZc5GoNlqEDcyIlmLZRJzmSqYcREJ76VHE
-----END CERTIFICATE-----
";

#[test]
fn registry_target_mapping_covers_all_platforms() {
    assert_eq!(
        registry_target("windows", "x86_64", false).as_deref(),
        Some("windows-x86_64")
    );
    assert_eq!(
        registry_target("win32", "amd64", false).as_deref(),
        Some("windows-x86_64")
    );
    assert_eq!(
        registry_target("windows", "aarch64", false).as_deref(),
        Some("windows-aarch64")
    );
    assert_eq!(
        registry_target("linux", "x86_64", false).as_deref(),
        Some("linux-x86_64")
    );
    assert_eq!(
        registry_target("linux", "x86_64", true).as_deref(),
        Some("linux-x86_64")
    );
    assert_eq!(
        registry_target("linux", "aarch64", true).as_deref(),
        Some("linux-aarch64")
    );
    assert_eq!(
        registry_target("macos", "x86_64", false).as_deref(),
        Some("darwin-x86_64")
    );
    assert_eq!(
        registry_target("darwin", "aarch64", false).as_deref(),
        Some("darwin-aarch64")
    );
    assert_eq!(registry_target("plan9", "x86_64", false), None);
    assert_eq!(registry_target("linux", "mips", false), None);
}

#[test]
fn windows_cli_manifest_validates_official_executable_url() {
    assert_eq!(
        cli_target("windows", "x86_64", false).as_deref(),
        Some("windows_amd64")
    );
    assert_eq!(
        cli_target("windows", "aarch64", false).as_deref(),
        Some("windows_arm64")
    );
    let manifest = json!({
        "version": "1.6.1",
        "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.6.1-5833254750781440/windows-x64/cli_windows_x64.exe",
        "sha512": "f".repeat(128)
    });
    let asset =
        parse_cli_manifest(&manifest, "windows", "x86_64", false).expect("windows manifest");
    assert_eq!(asset.version, "1.6.1");
    assert_eq!(asset.executable_name, "agy.exe");
    assert_eq!(asset.format, ArchiveFormat::Executable);

    let arm_manifest = json!({
        "version": "1.6.1",
        "url": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.6.1-5833254750781440/windows-arm/cli_windows_arm64.exe",
        "sha512": "f".repeat(128)
    });
    let arm = parse_cli_manifest(&arm_manifest, "windows", "aarch64", false)
        .expect("windows arm64 manifest");
    assert_eq!(arm.executable_name, "agy.exe");
    assert_eq!(arm.format, ArchiveFormat::Executable);
}

#[test]
fn acp_registry_parser_accepts_real_antigravity_acp_shape_and_prefers_current_id() {
    let reg = json!({
        "version": "1.0.0",
        "agents": [
            {
                "id": "antigravity",
                "version": "1.0.0",
                "distribution": {
                    "binary": {
                        "windows-x86_64": {
                            "archive": "https://legacy.example/legacy.exe",
                            "cmd": "./legacy.exe",
                            "sha256": "9".repeat(64)
                        }
                    }
                }
            },
            {
                "id": "antigravity-acp",
                "version": "1.5.32",
                "distribution": {
                    "binary": {
                        "windows-x86_64": {
                            "archive": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.32-6473668667244544/windows-x64/cli_windows_x64.exe",
                            "cmd": "./cli_windows_x64.exe",
                            "sha256": "b".repeat(64)
                        },
                        "windows-aarch64": {
                            "archive": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.32-6473668667244544/windows-arm/cli_windows_arm64.exe",
                            "cmd": "./cli_windows_arm64.exe",
                            "sha256": "c".repeat(64)
                        },
                        "linux-x86_64": {
                            "archive": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.32-6473668667244544/linux-x64/cli_linux_x64.tar.gz",
                            "cmd": "./antigravity",
                            "sha256": "d".repeat(64),
                            "args": ["acp", "--process-per-session"]
                        },
                        "darwin-aarch64": {
                            "archive": "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.32-6473668667244544/darwin-arm/cli_mac_arm64.tar.gz",
                            "cmd": "./antigravity",
                            "sha256": "e".repeat(64)
                        }
                    }
                }
            }
        ]
    });

    let win = parse_acp_registry_asset(&reg, "windows-x86_64").expect("windows-x86_64");
    assert_eq!(win.version, "1.5.32");
    assert_eq!(win.executable_name, "cli_windows_x64.exe");
    assert_eq!(win.format, ArchiveFormat::Executable);
    assert_eq!(win.sha256, Some("b".repeat(64)));
    assert!(win.url.ends_with("/windows-x64/cli_windows_x64.exe"));

    let arm = parse_acp_registry_asset(&reg, "windows-aarch64").expect("windows-aarch64");
    assert_eq!(arm.executable_name, "cli_windows_arm64.exe");
    assert_eq!(arm.format, ArchiveFormat::Executable);
    assert_eq!(arm.sha256, Some("c".repeat(64)));

    let linux = parse_acp_registry_asset(&reg, "linux-x86_64").expect("linux-x86_64");
    assert_eq!(linux.executable_name, "antigravity");
    assert_eq!(linux.format, ArchiveFormat::TarGz);
    assert_eq!(linux.sha256, Some("d".repeat(64)));

    let darwin = parse_acp_registry_asset(&reg, "darwin-aarch64").expect("darwin-aarch64");
    assert_eq!(darwin.format, ArchiveFormat::TarGz);
    assert_eq!(darwin.sha256, Some("e".repeat(64)));

    // Wrong target keys or non-loopback plain HTTP archives are rejected.
    assert!(parse_acp_registry_asset(&reg, "windows-x64").is_none());
    let http_reg = json!({
        "agents": [{
            "id": "antigravity-acp",
            "version": "1.5.32",
            "distribution": {"binary": {"linux-x86_64": {
                "archive": "http://evil.example/agy.tar.gz",
                "cmd": "./antigravity",
                "sha256": "a".repeat(64)
            }}}
        }]
    });
    assert!(parse_acp_registry_asset(&http_reg, "linux-x86_64").is_none());
    let loopback_reg = json!({
        "agents": [{
            "id": "antigravity-acp",
            "version": "1.5.32",
            "distribution": {"binary": {"linux-x86_64": {
                "archive": "http://127.0.0.1:1234/agy.tar.gz",
                "cmd": "./antigravity",
                "sha256": "a".repeat(64)
            }}}
        }]
    });
    assert_eq!(
        parse_acp_registry_asset(&loopback_reg, "linux-x86_64")
            .expect("loopback http allowed")
            .executable_name,
        "antigravity"
    );
}

#[test]
fn error_chain_and_transport_hint_formatting() {
    let error = ChainError(
        "error sending request for url",
        Some(Box::new(ChainError(
            "client error (Connect)",
            Some(Box::new(ChainError("dns failure", None))),
        ))),
    );
    assert_eq!(
        format_error_chain(&error),
        "error sending request for url: client error (Connect): dns failure"
    );
    let windows_message = format_transport_error(
        "failed to download",
        "https://example.invalid/cli_windows_x64.exe",
        &error,
        true,
    );
    assert!(windows_message.contains("https://example.invalid/cli_windows_x64.exe"));
    assert!(
        windows_message
            .contains("error sending request for url: client error (Connect): dns failure")
    );
    assert!(windows_message.contains("HTTPS_PROXY"));
    assert!(windows_message.contains("SSL_CERT_FILE"));
    let linux_message = format_transport_error(
        "failed to download",
        "https://example.invalid/cli_linux_x64.tar.gz",
        &error,
        false,
    );
    assert!(!linux_message.contains("HTTPS_PROXY"));
    assert!(linux_message.contains("proxy settings"));
}

#[test]
fn retry_policy_decisions_are_bounded() {
    assert_eq!(
        retry_backoff_after_failure(0),
        Some(std::time::Duration::from_millis(300))
    );
    assert_eq!(
        retry_backoff_after_failure(1),
        Some(std::time::Duration::from_secs(1))
    );
    assert_eq!(retry_backoff_after_failure(2), None);
    assert_eq!(retry_backoff_after_failure(99), None);
    assert_eq!(DOWNLOAD_MAX_ATTEMPTS, RETRY_BACKOFF_MS.len() + 1);
    for (code, expected) in [
        (408, true),
        (429, true),
        (500, true),
        (503, true),
        (599, true),
        (400, false),
        (401, false),
        (404, false),
        (302, false),
        (200, false),
    ] {
        let status = reqwest::StatusCode::from_u16(code).expect("status");
        assert_eq!(retryable_http_status(status), expected, "status {code}");
    }
}

#[test]
fn tree_operation_error_adds_windows_locking_hint() {
    let error = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "Access is denied");
    let windows_message = format_tree_operation_error(
        "move new Antigravity runtime release into place",
        Path::new("C:/managed/releases/abc"),
        &error,
        true,
    );
    assert!(windows_message.contains("Access is denied"));
    assert!(windows_message.contains("C:/managed/releases/abc"));
    assert!(windows_message.contains("close any running Antigravity/agy process"));
    let unix_message = format_tree_operation_error(
        "move new Antigravity runtime release into place",
        Path::new("/managed/releases/abc"),
        &error,
        false,
    );
    assert!(!unix_message.contains("close any running Antigravity/agy process"));
    assert!(unix_message.contains("Access is denied"));
}

#[test]
fn manifest_base_and_storage_mirror_rewrite_rules() {
    assert_eq!(
        resolve_manifest_base("https://default.example/manifests", None),
        "https://default.example/manifests"
    );
    assert_eq!(
        resolve_manifest_base("https://default.example/manifests", Some("   ")),
        "https://default.example/manifests"
    );
    assert_eq!(
        resolve_manifest_base(
            "https://default.example/manifests",
            Some(" https://mirror.example/manifests ")
        ),
        "https://mirror.example/manifests"
    );

    let official = "https://storage.googleapis.com/antigravity-public/antigravity-cli/1.5.22-1710000000/linux-x64/cli_linux_x64.tar.gz";
    assert_eq!(
        rewrite_storage_url(official, "https://mirror.example/antigravity/"),
        Some(
            "https://mirror.example/antigravity/1.5.22-1710000000/linux-x64/cli_linux_x64.tar.gz"
                .to_owned()
        )
    );
    assert_eq!(
        rewrite_storage_url(
            "https://evil.example/antigravity-cli/x",
            "https://mirror.example"
        ),
        None
    );
    assert_eq!(rewrite_storage_url(official, "ftp://mirror.example"), None);
    assert_eq!(rewrite_storage_url(official, "   "), None);

    let asset = ReleaseAsset {
        version: "1.5.22".to_owned(),
        url: official.to_owned(),
        sha512: Some("a".repeat(128)),
        sha256: None,
        executable_name: "antigravity".to_owned(),
        format: ArchiveFormat::TarGz,
    };
    let mirrored = apply_storage_mirror(asset.clone(), Some("http://127.0.0.1:9999/mirror"));
    assert!(
        mirrored
            .url
            .starts_with("http://127.0.0.1:9999/mirror/1.5.22-")
    );
    assert_eq!(mirrored.sha512, asset.sha512);
    let untouched = apply_storage_mirror(asset, None);
    assert!(untouched.url.starts_with("https://storage.googleapis.com/"));
}

#[test]
fn ssl_cert_file_extra_roots_loader_validates_and_parses() {
    let dir = tempdir().expect("tempdir");
    assert!(
        load_extra_root_certificates(None)
            .expect("no file configured")
            .is_empty()
    );

    let missing = dir.path().join("missing.pem");
    let err = load_extra_root_certificates(Some(&missing)).expect_err("missing file");
    assert!(err.contains("failed to read SSL_CERT_FILE"));

    let invalid = dir.path().join("invalid.pem");
    std::fs::write(&invalid, b"not a pem certificate").expect("write");
    let err = load_extra_root_certificates(Some(&invalid)).expect_err("invalid pem");
    assert!(err.contains("SSL_CERT_FILE"));
    assert!(err.contains("PEM"));

    let empty = dir.path().join("empty.pem");
    std::fs::write(&empty, b" \n\t").expect("write");
    let err = load_extra_root_certificates(Some(&empty)).expect_err("empty file");
    assert!(err.contains("is empty"));

    let valid = dir.path().join("valid.pem");
    std::fs::write(&valid, TEST_PEM_CERT).expect("write");
    let certs = load_extra_root_certificates(Some(&valid)).expect("valid pem");
    assert_eq!(certs.len(), 1);
}

enum Reply {
    Response {
        status: &'static str,
        content_type: &'static str,
        body: Vec<u8>,
    },
    Truncated {
        declared_len: usize,
        body: Vec<u8>,
    },
    Drop,
}

type TestHandler = std::sync::Arc<dyn Fn(&str, &str, usize) -> Reply + Send + Sync>;

struct TestServer {
    base: String,
    hits: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl TestServer {
    async fn start(handler: impl Fn(&str, &str, usize) -> Reply + Send + Sync + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("local addr");
        let base = format!("http://{addr}");
        let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let hits_for_task = std::sync::Arc::clone(&hits);
        let handler: TestHandler = std::sync::Arc::new(handler);
        let base_for_task = base.clone();
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    break;
                };
                let handler = std::sync::Arc::clone(&handler);
                let hits = std::sync::Arc::clone(&hits_for_task);
                let base = base_for_task.clone();
                tokio::spawn(async move {
                    let mut buf = [0_u8; 4096];
                    let n = sock.read(&mut buf).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let path = request
                        .lines()
                        .next()
                        .and_then(|line| line.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_owned();
                    let attempt = {
                        let mut hits = hits.lock().expect("hits");
                        hits.push(path.clone());
                        hits.iter().filter(|entry| **entry == path).count()
                    };
                    match handler(&path, &base, attempt) {
                        Reply::Drop => drop(sock),
                        Reply::Truncated { declared_len, body } => {
                            let header = format!(
                                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {declared_len}\r\nConnection: close\r\n\r\n"
                            );
                            let _ = sock.write_all(header.as_bytes()).await;
                            let _ = sock.write_all(&body).await;
                        }
                        Reply::Response {
                            status,
                            content_type,
                            body,
                        } => {
                            let header = format!(
                                "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = sock.write_all(header.as_bytes()).await;
                            let _ = sock.write_all(&body).await;
                        }
                    }
                });
            }
        });
        Self { base, hits, handle }
    }

    fn hit_count(&self, path: &str) -> usize {
        self.hits
            .lock()
            .expect("hits")
            .iter()
            .filter(|entry| entry.as_str() == path)
            .count()
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.handle.abort();
    }
}

#[tokio::test]
async fn manifest_fetch_retries_transient_503_and_succeeds() {
    let target =
        cli_target(std::env::consts::OS, std::env::consts::ARCH, host_is_musl()).expect("target");
    let manifest_path = format!("/manifests/{target}.json");
    let manifest = json!({
        "version": "1.5.22",
        "url": "placeholder",
        "sha512": "a".repeat(128),
        "executable_name": "antigravity",
        "format": "tar.gz"
    });
    let body = serde_json::to_vec(&manifest).expect("json");
    let manifest_path_for_handler = manifest_path.clone();
    let server = TestServer::start(move |path, _base, attempt| {
        if path == manifest_path_for_handler {
            if attempt < 3 {
                Reply::Response {
                    status: "503 Service Unavailable",
                    content_type: "text/plain",
                    body: b"busy".to_vec(),
                }
            } else {
                Reply::Response {
                    status: "200 OK",
                    content_type: "application/json",
                    body: body.clone(),
                }
            }
        } else {
            Reply::Response {
                status: "404 Not Found",
                content_type: "text/plain",
                body: b"not found".to_vec(),
            }
        }
    })
    .await;

    let managed = tempdir().expect("tempdir");
    let mut cfg = InstallerConfig::new(managed.path().to_path_buf());
    cfg.manifest_base_url = format!("{}/manifests", server.base);
    cfg.min_free_bytes = 1024;
    cfg.skip_official_url_check = true;
    let installer = AntigravityInstaller::new(cfg);

    let asset = installer
        .check_latest_manifest()
        .await
        .expect("third attempt succeeds");
    assert_eq!(asset.version, "1.5.22");
    assert_eq!(server.hit_count(&manifest_path), 3);
}

#[tokio::test]
async fn manifest_fetch_does_not_retry_not_found() {
    let target =
        cli_target(std::env::consts::OS, std::env::consts::ARCH, host_is_musl()).expect("target");
    let manifest_path = format!("/manifests/{target}.json");
    let server = TestServer::start(|_path, _base, _attempt| Reply::Response {
        status: "404 Not Found",
        content_type: "text/plain",
        body: b"not found".to_vec(),
    })
    .await;
    let managed = tempdir().expect("tempdir");
    let mut cfg = InstallerConfig::new(managed.path().to_path_buf());
    cfg.manifest_base_url = format!("{}/manifests", server.base);
    cfg.min_free_bytes = 1024;
    cfg.skip_official_url_check = true;
    let installer = AntigravityInstaller::new(cfg);

    let err = installer
        .check_latest_manifest()
        .await
        .expect_err("404 is not retried");
    assert!(err.to_string().contains("404"));
    assert_eq!(server.hit_count(&manifest_path), 1);
}

#[tokio::test]
async fn download_retries_dropped_and_truncated_streams() {
    let payload = b"antigravity-artifact-payload-bytes".to_vec();
    let payload_for_handler = payload.clone();
    let server = TestServer::start(move |path, _base, attempt| {
        if path != "/artifact" {
            return Reply::Response {
                status: "404 Not Found",
                content_type: "text/plain",
                body: b"not found".to_vec(),
            };
        }
        match attempt {
            1 => Reply::Drop,
            2 => Reply::Truncated {
                declared_len: payload_for_handler.len(),
                body: payload_for_handler[..10].to_vec(),
            },
            _ => Reply::Response {
                status: "200 OK",
                content_type: "application/octet-stream",
                body: payload_for_handler.clone(),
            },
        }
    })
    .await;

    let managed = tempdir().expect("tempdir");
    let cfg = InstallerConfig::new(managed.path().to_path_buf());
    let installer = AntigravityInstaller::new(cfg);
    let dest = managed.path().join("download.artifact");
    installer
        .download_to_file(&format!("{}/artifact", server.base), &dest)
        .await
        .expect("third attempt succeeds");
    assert_eq!(std::fs::read(&dest).expect("read"), payload);
    assert_eq!(server.hit_count("/artifact"), 3);
}

#[tokio::test]
async fn install_from_manifest_falls_back_to_acp_registry_when_manifest_fails() {
    let registry_target_key =
        registry_target(std::env::consts::OS, std::env::consts::ARCH, host_is_musl())
            .expect("registry target");
    let server = TestServer::start(move |path, base, _attempt| {
        if path == "/registry.json" {
            let registry = json!({
                "version": "1.0.0",
                "agents": [{
                    "id": "antigravity-acp",
                    "version": "1.5.22",
                    "distribution": {
                        "binary": {
                            (registry_target_key.clone()): {
                                "archive": format!("{base}/registry-release.tar.gz"),
                                "cmd": "./antigravity",
                                "sha256": "b".repeat(64)
                            }
                        }
                    }
                }]
            });
            Reply::Response {
                status: "200 OK",
                content_type: "application/json",
                body: serde_json::to_vec(&registry).expect("json"),
            }
        } else if path == "/registry-release.tar.gz" {
            Reply::Response {
                status: "404 Not Found",
                content_type: "text/plain",
                body: b"missing".to_vec(),
            }
        } else {
            Reply::Response {
                status: "404 Not Found",
                content_type: "text/plain",
                body: b"missing manifest".to_vec(),
            }
        }
    })
    .await;

    let managed = tempdir().expect("tempdir");
    let mut cfg = InstallerConfig::new(managed.path().to_path_buf());
    cfg.manifest_base_url = format!("{}/manifests", server.base);
    cfg.registry_url = format!("{}/registry.json", server.base);
    cfg.min_free_bytes = 1024;
    cfg.skip_official_url_check = true;
    let installer = AntigravityInstaller::new(cfg);

    let err = installer
        .install_from_manifest()
        .await
        .expect_err("both paths fail");
    let message = err.to_string();
    assert!(message.contains("official Antigravity manifest path failed"));
    assert!(message.contains("ACP Registry fallback failed"));
    assert_eq!(server.hit_count("/registry.json"), 1);
    assert_eq!(server.hit_count("/registry-release.tar.gz"), 1);
    let state = installer.state().await;
    assert_eq!(state.phase, InstallPhase::Failed);
    assert!(
        state
            .error
            .as_deref()
            .unwrap_or_default()
            .contains("ACP Registry fallback failed")
    );
}

#[tokio::test]
async fn install_from_manifest_tries_distinct_registry_asset_after_download_failure() {
    let manifest_target = cli_target(std::env::consts::OS, std::env::consts::ARCH, host_is_musl())
        .expect("manifest target");
    let registry_target_key =
        registry_target(std::env::consts::OS, std::env::consts::ARCH, host_is_musl())
            .expect("registry target");
    let manifest_path = format!("/manifests/{manifest_target}.json");
    let server = TestServer::start(move |path, base, _attempt| {
        if path == manifest_path.as_str() {
            let manifest = json!({
                "version": "1.5.22",
                "url": format!("{base}/manifest-release.bin"),
                "sha512": "a".repeat(128),
                "executable_name": "antigravity",
                "format": "tar.gz"
            });
            Reply::Response {
                status: "200 OK",
                content_type: "application/json",
                body: serde_json::to_vec(&manifest).expect("json"),
            }
        } else if path == "/registry.json" {
            let registry = json!({
                "version": "1.0.0",
                "agents": [{
                    "id": "antigravity-acp",
                    "version": "1.5.22",
                    "distribution": {
                        "binary": {
                            (registry_target_key.clone()): {
                                "archive": format!("{base}/registry-release.tar.gz"),
                                "cmd": "./antigravity",
                                "sha256": "b".repeat(64)
                            }
                        }
                    }
                }]
            });
            Reply::Response {
                status: "200 OK",
                content_type: "application/json",
                body: serde_json::to_vec(&registry).expect("json"),
            }
        } else {
            Reply::Response {
                status: "404 Not Found",
                content_type: "text/plain",
                body: b"missing asset".to_vec(),
            }
        }
    })
    .await;

    let managed = tempdir().expect("tempdir");
    let mut cfg = InstallerConfig::new(managed.path().to_path_buf());
    cfg.manifest_base_url = format!("{}/manifests", server.base);
    cfg.registry_url = format!("{}/registry.json", server.base);
    cfg.min_free_bytes = 1024;
    cfg.skip_official_url_check = true;
    let installer = AntigravityInstaller::new(cfg);

    let err = installer
        .install_from_manifest()
        .await
        .expect_err("both downloads fail");
    let message = err.to_string();
    assert!(message.contains("official Antigravity manifest path failed"));
    assert!(message.contains("ACP Registry fallback failed"));
    assert_eq!(server.hit_count("/manifest-release.bin"), 1);
    assert_eq!(server.hit_count("/registry.json"), 1);
    assert_eq!(server.hit_count("/registry-release.tar.gz"), 1);
}
