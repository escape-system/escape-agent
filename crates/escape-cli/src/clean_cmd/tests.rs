
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn categorizes_artifacts_and_parses_crate_versions() {
        assert_eq!(
            categorize_artifact(Path::new("debug/deps/libdemo.rlib")),
            "deps"
        );
        assert_eq!(
            categorize_artifact(Path::new("x86_64-unknown-linux-gnu/debug/incremental/a")),
            "incremental"
        );
        assert_eq!(
            categorize_artifact(Path::new("debug/build/foo-123/out/bar.rs")),
            "build"
        );
        assert_eq!(categorize_artifact(Path::new("doc/foo/index.html")), "doc");
        assert_eq!(
            categorize_artifact(Path::new("release/escape-agent")),
            "top_level"
        );
        assert_eq!(
            categorize_artifact(Path::new("debug/escape-agent.d")),
            "other"
        );
        assert_eq!(
            categorize_artifact(Path::new("debug/CACHEDIR.TAG")),
            "other"
        );
        assert_eq!(
            package_name_version("demo-util-1.2.3-alpha.1+build.7"),
            Some(("demo-util".to_owned(), "1.2.3-alpha.1+build.7".to_owned()))
        );
        assert_eq!(package_name_version("not-a-version-1.2"), None);
    }

    #[test]
    fn analyze_target_breaks_down_sizes_and_detects_stale_crates() {
        let dir = tempfile::tempdir().unwrap();
        let deps = dir.path().join("target/debug/deps");
        let inc = dir.path().join("target/debug/incremental");
        fs::create_dir_all(&deps).unwrap();
        fs::create_dir_all(&inc).unwrap();
        fs::write(deps.join("liba.rlib"), vec![0_u8; 100]).unwrap();
        fs::write(inc.join("cache.bin"), vec![0_u8; 50]).unwrap();
        fs::write(
            deps.join("app.d"),
            "app: /root/.cargo/registry/src/index.crates.io-abc/serde-1.0.200/src/lib.rs \
             /root/.cargo/registry/src/index.crates.io-abc/old-crate-0.1.0/src/lib.rs\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("Cargo.lock"),
            "version = 4\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.210\"\n",
        )
        .unwrap();

        let report = analyze_target(dir.path(), 2).unwrap();
        assert!(report.target_exists);
        assert!(report.cargo_lock_present);
        assert_eq!(
            report.categories["deps"],
            100 + fs::metadata(deps.join("app.d")).unwrap().len()
        );
        assert_eq!(report.categories["incremental"], 50);
        assert_eq!(report.top_artifacts.len(), 2);
        assert_eq!(report.stale_crates.len(), 2);
        assert_eq!(report.stale_crates[0].name, "old-crate");
        assert_eq!(report.stale_crates[0].version, "0.1.0");
        assert_eq!(report.stale_crates[1].name, "serde");
        assert_eq!(report.stale_crates[1].version, "1.0.200");
        assert_eq!(report.stale_crates[1].active_versions, vec!["1.0.210"]);
    }

    #[test]
    fn analyze_target_without_cargo_lock_skips_stale_false_positives() {
        let dir = tempfile::tempdir().unwrap();
        let deps = dir.path().join("target/debug/deps");
        fs::create_dir_all(&deps).unwrap();
        fs::write(
            deps.join("app.d"),
            "app: /cargo/registry/src/hash/serde-1.0.200/src/lib.rs\n",
        )
        .unwrap();
        let report = analyze_target(dir.path(), 10).unwrap();
        assert!(!report.cargo_lock_present);
        assert!(report.stale_crates.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn analyze_target_refuses_symlinked_target_and_skips_symlink_entries() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), dir.path().join("target")).unwrap();
        let err = analyze_target(dir.path(), 10).unwrap_err();
        assert!(err.to_string().contains("symlink"), "{err}");

        let dir2 = tempfile::tempdir().unwrap();
        let deps = dir2.path().join("target/debug/deps");
        fs::create_dir_all(&deps).unwrap();
        let secret = outside.path().join("secret.bin");
        fs::write(&secret, vec![1_u8; 999]).unwrap();
        symlink(&secret, deps.join("link.rlib")).unwrap();
        fs::write(deps.join("real.rlib"), vec![1_u8; 10]).unwrap();
        let report = analyze_target(dir2.path(), 10).unwrap();
        assert_eq!(report.total_bytes, 10);
    }
}
