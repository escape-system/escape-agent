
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
