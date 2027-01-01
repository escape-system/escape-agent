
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
