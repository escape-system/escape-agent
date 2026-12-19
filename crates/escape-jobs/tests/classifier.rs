use std::fs;

use escape_jobs::classify;
use tempfile::tempdir;

fn make_cargo_workspace() -> tempfile::TempDir {
    let dir = tempdir().expect("tempdir");
    fs::write(
        dir.path().join("Cargo.toml"),
        "[workspace]\nmembers = [\"crates/app\"]\n",
    )
    .expect("workspace Cargo.toml");
    fs::create_dir_all(dir.path().join("crates/app")).expect("crate dir");
    fs::write(
        dir.path().join("crates/app/Cargo.toml"),
        "[package]\nname = \"app\"\nversion = \"0.1.0\"\n",
    )
    .expect("crate Cargo.toml");
    dir
}

#[test]
fn classifies_command_substitutions_and_shell_wrappers() {
    let ws = make_cargo_workspace();
    let expected = format!(
        "cargo:{}",
        ws.path().canonicalize().expect("canon").display()
    );

    for cmd in [
        "out=$(cargo test -q -p app -- --exact 2>&1)",
        "set -e\nrun() { bin=$1; out=$(cargo test -p app --test \"$bin\"); echo \"$out\"; }\nrun spec",
        "set -e\nrun() { cargo check -p app; }\nrun",
        "if cargo check -p app; then echo ok; fi",
        "for t in a b; do cargo test -p app \"$t\"; done",
        "cat > /tmp/run_checks.sh <<'EOF'\n#!/bin/bash\ncargo check -p app\nEOF\nbash /tmp/run_checks.sh",
    ] {
        let req =
            classify(cmd, ws.path()).unwrap_or_else(|| panic!("expected cargo lane for: {cmd}"));
        assert_eq!(req.lane, expected, "cmd: {cmd}");
    }
}

#[test]
fn classifies_local_shell_build_script_but_ignores_non_build_script() {
    let ws = make_cargo_workspace();
    let expected = format!(
        "cargo:{}",
        ws.path().canonicalize().expect("canon").display()
    );
    let scripts = ws.path().join("scripts");
    fs::create_dir_all(&scripts).expect("scripts dir");
    fs::write(
        scripts.join("build.sh"),
        "#!/usr/bin/env bash\nROOT=\"$(cd \"$(dirname \"$0\")/..\" && pwd)\"\ncd \"$ROOT\"\ncargo build --release\n",
    )
    .expect("build.sh");
    fs::write(
        scripts.join("disk_guard.sh"),
        "#!/usr/bin/env bash\necho ok\n",
    )
    .expect("disk_guard.sh");

    let build = classify("bash scripts/build.sh", ws.path()).expect("build.sh must hit cargo lane");
    assert_eq!(build.lane, expected);
    assert!(classify("bash scripts/disk_guard.sh --check-target", ws.path()).is_none());
}

#[test]
fn readonly_cargo_fmt_check_skips_cargo_lane_while_write_and_chained_checks_stay() {
    let ws = make_cargo_workspace();
    let expected = format!(
        "cargo:{}",
        ws.path().canonicalize().expect("canon").display()
    );

    assert!(classify("cargo fmt --check", ws.path()).is_none());
    assert!(classify("cargo fmt -p app -- --check", ws.path()).is_none());
    assert_eq!(
        classify("cargo fmt", ws.path()).expect("write fmt").lane,
        expected
    );
    assert_eq!(
        classify("cargo fmt --check && cargo check -p app", ws.path())
            .expect("chained check")
            .lane,
        expected
    );
}

#[test]
fn ignores_cargo_mentions_in_literals_comments_and_data_heredocs() {
    let ws = make_cargo_workspace();

    for cmd in [
        "echo 'cargo test -p app'",
        "echo '$(cargo test -p app)'",
        "grep -n 'cargo check' Cargo.toml",
        "cat >> crates/app/src/lib.rs <<'EOF'\n// cargo test -p app\ncargo check -p app\nEOF",
        "python3 - <<'PY'\nprint('cargo test -p app')\nPY",
    ] {
        assert!(
            classify(cmd, ws.path()).is_none(),
            "unexpected classification for: {cmd}"
        );
    }
}
