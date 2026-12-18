use escape_config::ConfigService;

use super::*;

#[test]
fn data_heredoc_bodies_are_stripped_and_pure_cat_writes_become_tee() {
    let cmd = "cat > /tmp/replay.mjs <<'EOF'\nconst x = 1; ls /\nhead -n 3 secrets\nEOF\nnode /tmp/replay.mjs";
    assert_eq!(
        strip_inert_heredocs(cmd),
        "tee /tmp/replay.mjs\nnode /tmp/replay.mjs"
    );
    let segments = split_shell_segments(cmd);
    assert_eq!(
        segments.iter().map(|s| s.trim()).collect::<Vec<_>>(),
        vec!["tee /tmp/replay.mjs", "node /tmp/replay.mjs"]
    );
    assert_eq!(
        strip_inert_heredocs("cat >> notes.txt <<-EOF\n\tbody\n\tEOF"),
        "tee -a notes.txt"
    );
    // Reading files or piping into a filter is not a pure write: keep `cat`.
    assert_eq!(
        strip_inert_heredocs("cat file.txt <<'EOF'\nbody\nEOF"),
        "cat file.txt <<'EOF'"
    );
}

#[test]
fn executable_or_unterminated_heredocs_keep_their_bodies() {
    for cmd in [
        "bash <<'EOF'\nrm -rf build\nEOF",
        "cat <<'EOF' | sh\nrm -rf build\nEOF",
        "cat > x.sh <<EOF\n$(rm -rf build)\nEOF",
        "cat > x.sh <<EOF\n`rm -rf build`\nEOF",
        "cat > x.txt <<'EOF'\nbody without terminator",
        "cat > a <<'ONE' && cat > b <<'TWO'\nx\nONE\ny\nTWO",
    ] {
        assert_eq!(strip_inert_heredocs(cmd), cmd, "{cmd}");
    }
}

#[test]
fn grep_is_a_stream_shaper_only_without_file_operands_or_recursion() {
    for ok in [
        "grep -Ev 'KEY|SECRET|TOKEN'",
        "grep -E 'a|b'",
        "grep -n -m 5 foo",
        "egrep -i foo",
        "grep -e foo",
        "grep -A 2 foo",
    ] {
        assert!(is_piped_stream_shaper(ok), "{ok}");
    }
    for bad in [
        "grep foo Cargo.toml",
        "grep -r foo",
        "grep -rn foo",
        "grep --recursive foo",
        "grep -d recurse foo",
        "grep --directories=recurse foo",
        "grep -f patterns.txt",
        "grep --file=patterns.txt",
        "grep foo bar",
        "grep -e foo bar",
        "grep foo > out.txt",
    ] {
        assert!(!is_piped_stream_shaper(bad), "{bad}");
    }
}

#[test]
fn classifies_code_files_accurately() {
    assert!(is_code_file("src/main.rs"));
    assert!(is_code_file("crates/escape-runtime/src/turn.rs"));
    assert!(is_code_file("package.json"));
    assert!(is_code_file("Cargo.toml"));
    assert!(is_code_file("app.py"));
    assert!(is_code_file("index.ts"));

    assert!(!is_code_file("README.md"));
    assert!(!is_code_file("docs/06-memory.md"));
    assert!(!is_code_file("LICENSE"));
    assert!(!is_code_file("test.log"));
    assert!(!is_code_file("data.csv"));
    assert!(!is_code_file("Cargo.lock"));
}

#[test]
fn recognizes_verification_commands() {
    assert!(is_verification_command("cargo test --workspace"));
    assert!(is_verification_command("cargo check -p escape-runtime"));
    assert!(is_verification_command(
        "cd sub && RUST_BACKTRACE=1 timeout 30 cargo clippy --all-targets"
    ));
    assert!(is_verification_command("npm test"));
    assert!(is_verification_command("npm run test:unit"));
    assert!(is_verification_command("bun test src/foo.test.ts"));
    assert!(is_verification_command("pytest tests/"));
    assert!(is_verification_command("python -m unittest discover"));
    assert!(is_verification_command("go test ./..."));
    assert!(is_verification_command("sh -c 'cargo test --help'"));

    assert!(!is_verification_command("ls -la"));
    assert!(!is_verification_command("git status"));
    assert!(!is_verification_command("echo hello"));
    assert!(!is_verification_command("echo cargo test ok"));
    assert!(!is_verification_command("grep 'cargo test' README.md"));
    assert!(!is_verification_command("git commit -m \"fix cargo test\""));
    assert!(!is_verification_command("# cargo test"));
}

#[test]
fn enabled_by_default_and_can_be_disabled() {
    let load = |body: &str| {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("home");
        std::fs::create_dir_all(&home).unwrap();
        std::fs::write(dir.path().join("escape.json"), body).unwrap();
        ConfigService::load(
            escape_config::LoadOptions::new(dir.path())
                .with_env("HOME", home.to_string_lossy())
                .with_env("XDG_CONFIG_HOME", home.join(".config").to_string_lossy()),
        )
        .unwrap()
    };

    assert!(verify_on_stop_enabled(&load("{}")));
    assert!(!verify_on_stop_enabled(&load(
        r#"{"verify_on_stop": false}"#
    )));
    assert!(!verify_on_stop_enabled(&load(
        r#"{"experimental": {"verify_on_stop": false}}"#
    )));
}

#[test]
fn formats_nudge_with_paths() {
    let paths = vec!["src/main.rs".to_owned(), "src/lib.rs".to_owned()];
    let nudge = build_verification_nudge_with_radar(&paths, None);
    assert!(nudge.contains("`src/main.rs`"));
    assert!(nudge.contains("`src/lib.rs`"));
    assert!(nudge.contains("verification evidence"));
    assert!(!nudge.contains("Target tests to run:"));
}

#[test]
fn formats_nudge_with_radar_findings() {
    let paths = vec!["src/auth.rs".to_owned()];
    let radar = escape_tools::code_map::EditRadarReport {
        suggested_tests: vec!["tests/auth_test.rs".to_owned()],
        forgotten_partners: vec!["src/session.rs".to_owned()],
        contract_warnings: vec!["trait SessionStore signature changed".to_owned()],
        blast_radius_files: vec!["src/session.rs".to_owned()],
        regressions: vec!["complexity: `login` (src/auth.rs:10)".to_owned()],
    };
    let nudge = build_verification_nudge_with_radar(&paths, Some(&radar));
    assert!(nudge.contains("tests/auth_test.rs"));
    assert!(nudge.contains("src/session.rs"));
    assert!(nudge.contains("trait SessionStore signature changed"));
    assert!(nudge.contains("complexity: `login`"));
}

#[test]
fn split_segments_preserves_fd_redirections_and_extracts_nested_substitutions() {
    let segs1: Vec<String> =
        split_shell_pipeline_segments("cargo test 2>&1 | tee log.txt && echo done &> /tmp/out")
            .into_iter()
            .map(|s| s.text.trim().to_owned())
            .collect();
    assert_eq!(
        segs1,
        vec!["cargo test 2>&1", "tee log.txt", "echo done &> /tmp/out"]
    );
    let segs2: Vec<String> = split_shell_pipeline_segments("cat <&0 |& grep ok")
        .into_iter()
        .map(|s| s.text.trim().to_owned())
        .collect();
    assert_eq!(segs2, vec!["cat <&0", "grep ok"]);

    let nested = nested_shell_commands(
        r"echo $(cat /etc/passwd) `id` <(curl https://x.invalid) && sh -c 'cargo test'",
    );
    assert!(nested.iter().any(|s| s == "cat /etc/passwd"), "{nested:?}");
    assert!(nested.iter().any(|s| s == "id"), "{nested:?}");
    assert!(
        nested.iter().any(|s| s == "curl https://x.invalid"),
        "{nested:?}"
    );

    let sh_nested = nested_shell_commands("env FOO=1 sh -c 'rm -rf /tmp/x'");
    assert_eq!(sh_nested, vec!["rm -rf /tmp/x"]);

    let eval_nested = nested_shell_commands(r#"eval "cat .env""#);
    assert_eq!(eval_nested, vec!["cat .env"]);

    let xargs_nested = nested_shell_commands("xargs -I {} -n 1 sh -c 'echo {}'");
    assert_eq!(xargs_nested, vec!["sh -c echo {}"]);
}

#[test]
fn queued_background_shell_metadata_counts_as_pending_verification() {
    assert!(shell_verification_pending(
        serde_json::json!({ "status": "queued" }).as_object()
    ));
    assert!(shell_verification_pending(
        serde_json::json!({ "status": "running" }).as_object()
    ));
    assert!(shell_verification_pending(
        serde_json::json!({ "queued": true }).as_object()
    ));
    assert!(!shell_verification_pending(
        serde_json::json!({ "exitCode": 0, "status": "succeeded" }).as_object()
    ));
}
