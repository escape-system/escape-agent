use tokio::sync::broadcast::error::RecvError;
use tokio::time::{Instant, timeout};

#[cfg(unix)]
use super::next_event;
use super::{
    POLL, WAIT, create_or_skip, one_shot, request, shell, shell_guard, wait_exit,
    wait_output_contains, wait_snapshot_contains,
};
use crate::{PtyConfig, PtyError, PtyEvent, PtyManager};

#[tokio::test]
async fn set_title_updates_info_and_publishes() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let mut events = manager.subscribe();
    let Some(info) = create_or_skip(&manager, request("title")) else {
        return;
    };
    assert_eq!(info.command, shell());
    assert!(info.cwd.is_absolute());
    let updated = manager.set_title("title", "renamed").expect("set title");
    assert_eq!(updated.title.as_deref(), Some("renamed"));
    assert_eq!(
        manager.info("title").expect("info").title.as_deref(),
        Some("renamed")
    );
    let title = timeout(WAIT, async {
        loop {
            match events.recv().await {
                Ok(PtyEvent::Title { id, title }) if id == "title" && title == "renamed" => {
                    return Some(title);
                }
                Ok(_) | Err(RecvError::Lagged(_)) => {}
                Err(RecvError::Closed) => return None,
            }
        }
    })
    .await
    .ok()
    .flatten();
    assert_eq!(title.as_deref(), Some("renamed"));
    manager.shutdown();
}

#[tokio::test]
async fn resize_updates_info() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let Some(_) = create_or_skip(&manager, request("resize")) else {
        return;
    };
    manager.resize("resize", 100, 40).expect("resize");
    let info = manager.info("resize").expect("info");
    assert_eq!((info.cols, info.rows), (100, 40));
    manager.shutdown();
}

#[tokio::test]
async fn snapshot_normalizes_shell_output() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let args = if cfg!(windows) {
        vec!["/c".into(), "echo hello".into()]
    } else {
        vec!["-c".into(), "printf 'hello\\r\\n'".into()]
    };
    let Some(_) = create_or_skip(&manager, one_shot("snap", args)) else {
        return;
    };
    let snapshot = wait_snapshot_contains(&manager, "snap", "hello").await;
    assert_eq!(snapshot, "hello");
    manager.shutdown();
}

#[cfg(unix)]
#[tokio::test]
async fn snapshot_strips_ansi_sequences() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let Some(_) = create_or_skip(
        &manager,
        one_shot(
            "ansi",
            vec![
                "-c".into(),
                "printf '\\033[31mred\\033[0m\\r\\nplain\\n'".into(),
            ],
        ),
    ) else {
        return;
    };
    let snapshot = wait_snapshot_contains(&manager, "ansi", "plain").await;
    assert_eq!(snapshot, "red\nplain");
    assert!(!snapshot.contains('\u{1b}'));
    assert!(!snapshot.contains('\r'));
    manager.shutdown();
}

#[tokio::test]
async fn read_rows_by_absolute_index() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let Some(_) = create_or_skip(&manager, request("rows")) else {
        return;
    };
    manager.write("rows", b"echo alpha\r").expect("write alpha");
    manager.write("rows", b"echo beta\r").expect("write beta");
    wait_snapshot_contains(&manager, "rows", "beta").await;

    let rows = manager.read_rows("rows", 0, 100).expect("rows");
    let alpha_row = rows.iter().position(|row| row.contains("alpha"));
    let beta_row = rows.iter().position(|row| row.contains("beta"));
    assert!(alpha_row.is_some(), "{rows:?}");
    assert!(beta_row.is_some(), "{rows:?}");
    assert!(alpha_row < beta_row, "{rows:?}");
    assert_eq!(manager.read_rows("rows", 0, 2).expect("two").len(), 2);
    assert!(manager.read_rows("rows", 0, 0).expect("zero").is_empty());
    manager.shutdown();
}

#[tokio::test]
async fn ring_wrap_reports_row_gap() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig {
        buffer_bytes: 64,
        ..PtyConfig::default()
    });
    let mut events = manager.subscribe();
    let args = if cfg!(windows) {
        vec!["/c".into(), "for /L %i in (1,1,200) do @echo %i".into()]
    } else {
        vec!["-c".into(), "seq 1 200".into()]
    };
    let Some(_) = create_or_skip(&manager, one_shot("wrap", args)) else {
        return;
    };
    wait_exit(&mut events, "wrap").await;

    let deadline = Instant::now() + WAIT;
    let gap = loop {
        match manager.read_rows("wrap", 0, 10) {
            Err(error @ PtyError::RowGap { .. }) => break error,
            Ok(_) => {}
            Err(error) => panic!("unexpected read_rows error: {error}"),
        }
        assert!(Instant::now() < deadline, "ring never wrapped");
        tokio::time::sleep(POLL).await;
    };
    let PtyError::RowGap { oldest, .. } = gap else {
        unreachable!();
    };
    assert!(oldest > 0);
    let rows = manager
        .read_rows("wrap", oldest, 5)
        .expect("rows from oldest");
    assert!(!rows.is_empty());
    assert!(rows.len() <= 5);
    let info = manager.info("wrap").expect("info");
    assert!(info.output_bytes > 64);
    manager.shutdown();
}

#[tokio::test]
async fn replay_returns_retained_bytes_and_cursor() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let mut events = manager.subscribe();
    let Some(_) = create_or_skip(&manager, request("replay")) else {
        return;
    };
    manager.write("replay", b"echo replay-me\r").expect("write");
    wait_output_contains(&mut events, "replay", "replay-me").await;

    let output = manager.replay("replay", Some(0)).expect("replay");
    assert!(output.cursor > 0);
    assert!(
        String::from_utf8_lossy(&output.bytes).contains("replay-me"),
        "{:?}",
        String::from_utf8_lossy(&output.bytes)
    );
    let tail = manager.replay("replay", Some(u64::MAX)).expect("tail");
    assert!(tail.bytes.is_empty());
    assert!(tail.cursor >= output.cursor);
    manager.shutdown();
}

#[cfg(unix)]
#[tokio::test]
async fn title_event_from_osc() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let mut events = manager.subscribe();
    let Some(_) = create_or_skip(
        &manager,
        one_shot(
            "title",
            vec!["-c".into(), "printf '\\033]0;Nice Title\\007'".into()],
        ),
    ) else {
        return;
    };
    loop {
        if let PtyEvent::Title { id, title } = next_event(&mut events).await {
            assert_eq!(id, "title");
            assert_eq!(title, "Nice Title");
            break;
        }
    }
    assert_eq!(
        manager.info("title").expect("info").title.as_deref(),
        Some("Nice Title")
    );
    manager.shutdown();
}
