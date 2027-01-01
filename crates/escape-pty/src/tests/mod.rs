//! Cross-platform tests against a real shell.
//!
//! Windows uses `cmd.exe`, other platforms use `sh`. If the PTY or shell cannot
//! be spawned the test reports a skip instead of pretending to pass.

mod lifecycle;
mod output;

use std::collections::BTreeMap;
use std::time::Duration;

use tokio::sync::broadcast::Receiver;
use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, timeout};

use crate::{CreatePty, PtyError, PtyEvent, PtyInfo, PtyManager};

const WAIT: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(10);

/// Windows `ConPTY` shells contend for console resources when many are started
/// at once; the manager itself supports 32 live terminals, but the test suite
/// serialises real-shell tests so a loaded CI box does not blow the 5s budget.
static SHELL_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn shell_guard() -> tokio::sync::MutexGuard<'static, ()> {
    SHELL_LOCK.lock().await
}

fn shell() -> &'static str {
    if cfg!(windows) { "cmd.exe" } else { "sh" }
}

fn request(id: &str) -> CreatePty {
    CreatePty {
        id: Some(id.to_string()),
        shell: Some(shell().to_string()),
        args: Vec::new(),
        cwd: std::env::current_dir().expect("cwd"),
        location: None,
        env: BTreeMap::new(),
        env_remove: Vec::new(),
        cols: 80,
        rows: 24,
        title: None,
    }
}

fn one_shot(id: &str, args: Vec<String>) -> CreatePty {
    let mut req = request(id);
    req.args = args;
    req
}

fn exit_request(id: &str) -> CreatePty {
    if cfg!(windows) {
        one_shot(id, vec!["/c".into(), "exit 0".into()])
    } else {
        one_shot(id, vec!["-c".into(), "exit 0".into()])
    }
}

fn create_or_skip(manager: &PtyManager, req: CreatePty) -> Option<PtyInfo> {
    match manager.create(req) {
        Ok(info) => Some(info),
        Err(error @ PtyError::Operation { .. }) => {
            eprintln!("skipping PTY test: {error}");
            None
        }
        Err(error) => panic!("create failed: {error}"),
    }
}

async fn next_event(rx: &mut Receiver<PtyEvent>) -> PtyEvent {
    loop {
        match timeout(WAIT, rx.recv()).await {
            Ok(Ok(event)) => return event,
            Ok(Err(RecvError::Lagged(_))) => {}
            Ok(Err(RecvError::Closed)) => panic!("event channel closed"),
            Err(error) => panic!("timed out waiting for a terminal event: {error}"),
        }
    }
}

async fn wait_exit(rx: &mut Receiver<PtyEvent>, id: &str) -> Option<i32> {
    loop {
        if let PtyEvent::Exited { id: event_id, exit } = next_event(rx).await
            && event_id == id
        {
            return exit;
        }
    }
}

async fn wait_output_contains(rx: &mut Receiver<PtyEvent>, id: &str, needle: &str) -> String {
    let mut output = Vec::new();
    loop {
        if let PtyEvent::Output {
            id: event_id,
            bytes,
        } = next_event(rx).await
            && event_id == id
        {
            output.extend_from_slice(&bytes);
            let text = String::from_utf8_lossy(&output);
            if text.contains(needle) {
                return text.into_owned();
            }
        }
    }
}

async fn wait_snapshot_contains(manager: &PtyManager, id: &str, needle: &str) -> String {
    let deadline = Instant::now() + WAIT;
    loop {
        let snapshot = manager.snapshot(id, 100).expect("terminal exists");
        if snapshot.contains(needle) {
            return snapshot;
        }
        assert!(
            Instant::now() < deadline,
            "snapshot never contained {needle:?}: {snapshot:?}"
        );
        tokio::time::sleep(POLL).await;
    }
}
