use std::fs;
use std::time::{Duration, Instant};

use serde_json::json;
use tempfile::TempDir;

use escape_tools::{GlobTool, GrepTool, ShellTool, Tool};

use super::common::ctx;
#[cfg(unix)]
use super::common::read;

#[tokio::test]
async fn glob_hidden_limit_and_gitignore() {
    let dir = TempDir::new().unwrap();
    fs::write(dir.path().join("a.rs"), "a").unwrap();
    fs::write(dir.path().join("b.rs"), "b").unwrap();
    fs::write(dir.path().join("c.txt"), "c").unwrap();
    fs::write(dir.path().join(".hidden.rs"), "h").unwrap();

    // Defaults include hidden and gitignored entries; explicit `false` filters them out.
    let output = GlobTool
        .execute(&ctx(dir.path()), json!({"pattern": "*.rs"}))
        .await
        .unwrap();
    let text = output.output.unwrap();
    assert!(text.contains("a.rs"));
    assert!(text.contains(".hidden.rs"));

    let output = GlobTool
        .execute(
            &ctx(dir.path()),
            json!({"pattern": "*.rs", "hidden": false}),
        )
        .await
        .unwrap();
    assert!(!output.output.unwrap().contains(".hidden.rs"));

    let output = GlobTool
        .execute(&ctx(dir.path()), json!({"pattern": "*", "limit": 1}))
        .await
        .unwrap();
    let metadata = output.metadata.unwrap();
    assert_eq!(metadata["count"].as_u64(), Some(1));
    assert_eq!(metadata["truncated"].as_bool(), Some(true));

    fs::create_dir(dir.path().join(".git")).unwrap();
    fs::write(dir.path().join(".gitignore"), "*.log\n").unwrap();
    fs::write(dir.path().join("ignored.log"), "no").unwrap();
    let output = GlobTool
        .execute(&ctx(dir.path()), json!({"pattern": "*.log"}))
        .await
        .unwrap();
    assert!(output.output.unwrap().contains("ignored.log"));

    let output = GlobTool
        .execute(
            &ctx(dir.path()),
            json!({"pattern": "*.log", "no_ignore": false}),
        )
        .await
        .unwrap();
    assert_eq!(output.output.unwrap(), "No files found");
}

#[tokio::test]
async fn grep_literal_case_and_limit() {
    let dir = TempDir::new().unwrap();
    let file = dir.path().join("a.txt");
    fs::write(&file, "a.b\naxb\n").unwrap();

    let output = GrepTool
        .execute(&ctx(dir.path()), json!({"pattern": "a.b", "literal": true}))
        .await
        .unwrap();
    let text = output.output.unwrap();
    assert!(text.contains("Found 1 matches"));
    assert!(text.contains("Line 1: a.b"));

    let file = dir.path().join("case.txt");
    fs::write(&file, "Foo\nfoo\n").unwrap();
    let output = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({"pattern": "foo", "path": "case.txt"}),
        )
        .await
        .unwrap();
    assert!(output.output.unwrap().contains("Found 1 matches"));

    let output = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({"pattern": "foo", "path": "case.txt", "caseSensitive": false}),
        )
        .await
        .unwrap();
    assert!(output.output.unwrap().contains("Found 2 matches"));

    let file = dir.path().join("many.txt");
    fs::write(&file, "needle\nneedle\nneedle\n").unwrap();
    let output = GrepTool
        .execute(
            &ctx(dir.path()),
            json!({"pattern": "needle", "path": "many.txt", "limit": 2}),
        )
        .await
        .unwrap();
    let metadata = output.metadata.unwrap();
    assert_eq!(metadata["matches"].as_u64(), Some(2));
    assert_eq!(metadata["truncated"].as_bool(), Some(true));
}

#[tokio::test]
async fn shell_reports_exit_code() {
    let dir = TempDir::new().unwrap();
    let result = ShellTool
        .execute(
            &ctx(dir.path()),
            json!({"command": "exit 3", "timeout": 30_000}),
        )
        .await
        .unwrap();
    let metadata = result.metadata.unwrap();
    assert_eq!(metadata["exit"].as_i64(), Some(3));
    assert!(result.output.unwrap().contains("Exited with code 3"));
    assert!(metadata["outputPath"].as_str().is_some());
}

#[tokio::test]
async fn shell_timeout_kills_the_command() {
    let dir = TempDir::new().unwrap();
    #[cfg(unix)]
    let command = "sleep 5";
    #[cfg(windows)]
    let command = "ping -n 6 127.0.0.1 > nul";

    let started = Instant::now();
    let result = ShellTool
        .execute(
            &ctx(dir.path()),
            json!({"command": command, "timeout": 200}),
        )
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(4));
    let metadata = result.metadata.unwrap();
    assert_eq!(metadata["timeout"].as_bool(), Some(true));
    assert!(
        result
            .output
            .unwrap()
            .contains("Command exceeded timeout of 200 ms")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn shell_exports_session_environment() {
    let dir = TempDir::new().unwrap();
    let result = ShellTool
        .execute(
            &ctx(dir.path()),
            json!({"command": "printf '%s' \"$ESCAPE_SESSION_ID\""}),
        )
        .await
        .unwrap();
    assert_eq!(result.output.unwrap().trim(), "ses_test");
}

#[cfg(unix)]
#[tokio::test]
async fn shell_reaps_background_children_in_process_group_on_exit() {
    let dir = TempDir::new().unwrap();
    let pid_file = dir.path().join("bg.pid");
    let cmd = format!(
        "sleep 60 >/dev/null 2>&1 & echo $! > {}; echo done",
        pid_file.display()
    );
    let result = ShellTool
        .execute(&ctx(dir.path()), json!({"command": cmd}))
        .await
        .unwrap();
    assert_eq!(result.output.unwrap().trim(), "done");
    let bg_pid: u32 = read(&pid_file).trim().parse().unwrap();
    // Process group cleanup should have terminated the background sleep process.
    // A killed child stays visible to `kill -0` until its parent of last resort
    // reaps it, so poll instead of sampling once: a single non-blocking check
    // races with that reaping and fails intermittently.
    let gone = |pid: u32| {
        !std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !gone(bg_pid) && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        gone(bg_pid),
        "background child pid {bg_pid} should be reaped when ShellTool completes"
    );
}
