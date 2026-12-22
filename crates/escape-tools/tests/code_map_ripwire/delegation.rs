use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use escape_tools::code_map::RIPWIRE_INSTALL_CMD;
use serde_json::json;
use tempfile::TempDir;

use super::harness::{run_child, script, seed_source};

// One linear narrative: each block reuses the same fixture scripts and the
// same re-exec harness, so splitting per scenario would duplicate that setup
// and make the measured-contract ordering harder to follow.
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn code_map_ripwire_delegation_contract() {
    let fixtures = TempDir::new().unwrap();
    let work = TempDir::new().unwrap();
    seed_source(work.path());

    let echo = script(
        fixtures.path(),
        "ripwire-argv-echo",
        "#!/bin/sh\nfor arg in \"$@\"; do printf '%s\\n' \"$arg\"; done\n",
    );
    let noisy = script(
        fixtures.path(),
        "ripwire-noisy",
        "#!/bin/sh\nprintf 'warning: deprecated flag\\n' >&2\nprintf '<ctx>ok</ctx>\\n'\n",
    );
    let failing = script(
        fixtures.path(),
        "ripwire-failing",
        "#!/bin/sh\nprintf 'ripwire: refused the flag\\n' >&2\nexit 2\n",
    );
    let slow = script(
        fixtures.path(),
        "ripwire-slow",
        "#!/bin/sh\n/bin/sleep 10\n",
    );

    // The child only needs the fixture dir; it seeds nothing itself.
    let base_env: &[(&str, Option<&Path>)] = &[("CM_WORKDIR", Some(work.path()))];

    // ---- empty query: default map mode --------------------------------
    let empty = run_child(
        &[base_env[0], ("RIPWIRE_PATH", Some(echo.as_path()))],
        None,
        None,
    );
    assert!(empty.ok, "empty-query run failed: {:?}", empty.error);
    assert_eq!(empty.metadata["engine"], "ripwire");
    assert!(
        empty.metadata.get("ripwire_install_command").is_none(),
        "an installed binary must not advertise its install command: {}",
        empty.metadata
    );
    assert!(
        !empty.output.contains("--for"),
        "empty query must not pass --for: {}",
        empty.output
    );
    assert!(
        empty.output.contains("--max-tokens=1200"),
        "default map mode must carry the token budget: {}",
        empty.output
    );
    assert!(
        empty.output.contains("--top-k=7"),
        "default map mode must carry --top-k from the tool limit: {}",
        empty.output
    );
    assert!(
        !empty.output.contains(RIPWIRE_INSTALL_CMD),
        "no install tip when the binary ran: {}",
        empty.output
    );

    // ---- query present: task lens mode --------------------------------
    let query = "server start";
    let with_query = run_child(
        &[base_env[0], ("RIPWIRE_PATH", Some(echo.as_path()))],
        Some(query),
        None,
    );
    assert!(with_query.ok, "query run failed: {:?}", with_query.error);
    let output = with_query.output;
    assert!(
        output.contains(&format!("--for={query}")),
        "query must reach --for: {output}"
    );
    assert!(
        output.contains("--token-budget=1200"),
        "task lens must use the budget flag it reads: {output}"
    );
    // Measured on ripwire 0.6.8: both of these are ignored under --for and warn.
    assert!(
        !output.contains("--max-tokens"),
        "--max-tokens is not read by --for; passing it only warns: {output}"
    );
    assert!(
        !output.contains("--top-k"),
        "--top-k is not read by --for; passing it only warns: {output}"
    );
    assert!(
        with_query.metadata.get("ripwire_install_command").is_none(),
        "no install metadata when ripwire ran: {}",
        with_query.metadata
    );

    // ---- stderr is surfaced, never swallowed --------------------------
    let noisy_run = run_child(
        &[base_env[0], ("RIPWIRE_PATH", Some(noisy.as_path()))],
        None,
        None,
    );
    assert!(noisy_run.ok, "noisy run failed: {:?}", noisy_run.error);
    assert_eq!(noisy_run.metadata["engine"], "ripwire");
    assert_eq!(
        noisy_run.metadata["ripwire_stderr"], "warning: deprecated flag",
        "stderr must reach metadata even on success: {}",
        noisy_run.metadata
    );

    // ---- a failing binary errors honestly without an install tip -------
    let failing_run = run_child(
        &[base_env[0], ("RIPWIRE_PATH", Some(failing.as_path()))],
        None,
        None,
    );
    assert!(
        !failing_run.ok,
        "failing run must surface an honest error, not a fake fallback"
    );
    assert_eq!(failing_run.metadata["engine"], "ripwire");
    assert!(
        failing_run
            .metadata
            .get("ripwire_install_command")
            .is_none(),
        "an installed-but-failing binary must not advertise installation: {}",
        failing_run.metadata
    );
    assert!(
        failing_run.metadata["ripwire_error"]
            .as_str()
            .is_some_and(|error| error.contains("status 2")),
        "the exit status must be reported: {}",
        failing_run.metadata
    );
    assert!(
        failing_run.metadata["ripwire_stderr"]
            .as_str()
            .is_some_and(|stderr| stderr.contains("refused the flag")),
        "the failing run's stderr must be reported: {}",
        failing_run.metadata
    );

    // ---- timeout: an error, not a hang, not a masked success -----------
    let started = Instant::now();
    let timed_out = run_child(
        &[base_env[0], ("RIPWIRE_PATH", Some(slow.as_path()))],
        Some("server"),
        Some("100"),
    );
    let elapsed = started.elapsed();
    assert!(!timed_out.ok, "a killed child must not report success");
    assert!(
        elapsed < Duration::from_secs(5),
        "the timeout must cut the run short, took {elapsed:?}"
    );
    let error = timed_out.error.unwrap();
    assert!(
        error.contains("did not finish within 100 ms"),
        "timeout error must name the budget: {error}"
    );
    assert_eq!(timed_out.metadata["engine"], "ripwire");

    // ---- no executable binary + auto-install disabled: honest error ----
    // RIPWIRE_PATH names a non-executable file, HOME/ESCAPE_DATA_DIR name an
    // empty dir, PATH is reduced to it, and ESCAPE_RIPWIRE_AUTO_INSTALL=0
    // disables downloading so no real install or network access can occur.
    let empty_dir = TempDir::new().unwrap();
    let not_executable = empty_dir.path().join("ripwire");
    fs::write(&not_executable, "#!/bin/sh\nexit 0\n").unwrap();
    let mut perms = fs::metadata(&not_executable).unwrap().permissions();
    perms.set_mode(0o644);
    fs::set_permissions(&not_executable, perms).unwrap();

    let missing = run_child(
        &[
            base_env[0],
            ("RIPWIRE_PATH", Some(not_executable.as_path())),
            ("ESCAPE_DATA_DIR", Some(empty_dir.path())),
            ("HOME", Some(empty_dir.path())),
            ("PATH", Some(empty_dir.path())),
            ("ESCAPE_RIPWIRE_AUTO_INSTALL", Some(Path::new("0"))),
        ],
        Some("server"),
        None,
    );
    assert!(
        !missing.ok,
        "missing binary with auto-install off must fail"
    );
    assert_eq!(
        missing.metadata["ripwire_install_command"],
        json!(RIPWIRE_INSTALL_CMD)
    );
    assert_eq!(
        missing.metadata["ripwire_install_error"],
        json!("auto_install_disabled")
    );
    assert!(
        RIPWIRE_INSTALL_CMD.contains("RIPWIRE_REPO=redhat-et/ripwire")
            && RIPWIRE_INSTALL_CMD.contains("scripts/install.sh"),
        "install command must point to redhat-et/ripwire scripts/install.sh: {RIPWIRE_INSTALL_CMD}"
    );
    let err = missing.error.unwrap();
    assert!(
        err.contains(RIPWIRE_INSTALL_CMD),
        "missing binary error must include install command: {err}"
    );
}
