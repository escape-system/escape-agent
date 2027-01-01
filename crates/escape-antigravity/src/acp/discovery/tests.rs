
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_versions_from_cli_banners() {
        assert_eq!(
            RuntimeVersion::parse("agy 1.5.22"),
            Some(RuntimeVersion::new(1, 5, 22))
        );
        assert_eq!(
            RuntimeVersion::parse("1.5.0"),
            Some(RuntimeVersion::new(1, 5, 0))
        );
        assert_eq!(RuntimeVersion::parse("v2"), None);
        assert_eq!(RuntimeVersion::parse("no version here"), None);
    }

    #[test]
    fn minimum_gate_is_inclusive() {
        assert!(RuntimeVersion::new(1, 5, 1).at_least(MIN_RUNTIME));
        assert!(!RuntimeVersion::new(1, 5, 0).at_least(MIN_RUNTIME));
        assert!(RuntimeVersion::new(2, 0, 0).at_least(MIN_RUNTIME));
    }

    #[test]
    fn managed_env_keeps_existing_no_proxy_entries() {
        let env = managed_child_env(Some("internal.example.com,127.0.0.1"));
        let no_proxy = env
            .iter()
            .find(|(name, _)| name == "NO_PROXY")
            .map(|(_, value)| value.clone())
            .expect("NO_PROXY");
        assert_eq!(no_proxy, "internal.example.com,127.0.0.1,localhost,::1");
        assert!(
            env.iter()
                .any(|(name, value)| name == "AGY_CLI_DISABLE_AUTO_UPDATE" && value == "true")
        );
    }

    #[test]
    fn client_info_is_honest() {
        let info = client_info();
        assert_eq!(info["name"], CLIENT_NAME);
        assert_eq!(info["title"], CLIENT_TITLE);
        assert_eq!(info["version"], CLIENT_VERSION);
    }

    #[test]
    fn which_finds_a_known_executable() {
        // `sh` is guaranteed on the Unix hosts the test suite targets.
        if cfg!(unix) {
            assert!(which("sh").is_some());
        }
    }

    #[test]
    fn which_extensions_normalize_pathext() {
        assert_eq!(
            executable_extensions(Some(".EXE"), false),
            vec![String::new()]
        );
        assert_eq!(
            executable_extensions(None, true),
            vec![
                String::new(),
                ".EXE".to_owned(),
                ".CMD".to_owned(),
                ".BAT".to_owned(),
                ".COM".to_owned()
            ]
        );
        assert_eq!(
            executable_extensions(Some("EXE;.cmd;;.exe;.BAT"), true),
            vec![
                String::new(),
                ".EXE".to_owned(),
                ".cmd".to_owned(),
                ".BAT".to_owned()
            ]
        );
        assert_eq!(executable_extensions(Some(";;"), true), vec![String::new()]);
    }

    #[test]
    fn strip_removed_env_matches_keys_case_insensitively() {
        let mut cmd = tokio::process::Command::new("env");
        strip_removed_env(&mut cmd, &["DISPLAY", "WAYLAND_DISPLAY"]);
        let removed: Vec<&std::ffi::OsStr> = cmd
            .as_std()
            .get_envs()
            .filter_map(|(k, v)| v.is_none().then_some(k))
            .collect();
        for (existing_key, _) in std::env::vars_os() {
            if let Some(upper) = existing_key.to_str().map(str::to_ascii_uppercase)
                && (REMOVED_ENVIRONMENT_KEYS.contains(&upper.as_str())
                    || matches!(upper.as_str(), "DISPLAY" | "WAYLAND_DISPLAY"))
            {
                assert!(removed.contains(&existing_key.as_os_str()));
            }
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn probe_version_strips_removed_environment_keys() {
        use std::os::unix::fs::PermissionsExt;
        // Verify via a helper script that `GEMINI_API_KEY` is never leaked even if present in parent env.
        let dir = tempfile::tempdir().expect("tempdir");
        let script = dir.path().join("fake-agy");
        std::fs::write(
            &script,
            "#!/bin/sh\nif [ -n \"${GEMINI_API_KEY:-}\" ]; then exit 99; fi\necho 'agy 1.5.22'\n",
        )
        .expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
            .expect("chmod script");
        let ver = probe_version(&script).await.expect("probe version");
        assert_eq!(ver, RuntimeVersion::new(1, 5, 22));
    }
}
