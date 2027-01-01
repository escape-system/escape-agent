
#[test]
fn runtime_detection_is_path_based() {
    let root = std::env::temp_dir().join(format!(
        "escape-plugin-runtime-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    let empty = root.join("empty");
    let populated = root.join("populated");
    std::fs::create_dir_all(&empty).unwrap();
    std::fs::create_dir_all(&populated).unwrap();

    assert!(detect_runtime_in(empty.as_os_str()).is_none());

    #[cfg(windows)]
    let bun = "bun.exe";
    #[cfg(not(windows))]
    let bun = "bun";
    std::fs::write(populated.join(bun), b"").unwrap();
    assert_eq!(
        detect_runtime_in(populated.as_os_str()),
        Some(populated.join(bun))
    );

    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn config_reads_plugin_host_command() {
    let cwd = std::env::temp_dir().join("host");
    let config = SidecarConfig::from_config(&json!({
        "plugin_host": {"command": ["bun", "--smol"], "cwd": cwd.to_string_lossy()}
    }));
    assert_eq!(config.command.as_deref(), Some("bun"));
    assert_eq!(config.args, vec!["--smol".to_string()]);
    assert_eq!(config.cwd.as_deref(), Some(cwd.as_path()));
    assert_eq!(config.startup_timeout, Duration::from_secs(5));
    assert_eq!(config.request_timeout, Duration::from_secs(5));

    let string_form = SidecarConfig::from_config(&json!({
        "plugin_host": {"command": "node", "args": ["shim.js"]}
    }));
    assert_eq!(string_form.command.as_deref(), Some("node"));
    assert_eq!(string_form.args, vec!["shim.js".to_string()]);

    let absent = SidecarConfig::from_config(&json!({}));
    assert!(absent.command.is_none());
}

#[cfg(windows)]
#[test]
fn runtime_detection_finds_cmd_shims() {
    let root = std::env::temp_dir().join(format!(
        "escape-plugin-runtime-cmd-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let shim = root.join("bun.cmd");
    std::fs::write(&shim, b"@echo off\r\n").unwrap();
    assert_eq!(detect_runtime_in(root.as_os_str()), Some(shim));
    std::fs::remove_dir_all(&root).unwrap();
}
