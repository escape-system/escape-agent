//! Production host job bridge end-to-end: a foreground conveyor `shell` job
//! detached through the real server router/runtime/wait manager is delivered to
//! the session as one durable `<job-completed>` inbox message through the real
//! `BusJobEvents` bridge (`docs/34-mission-runtime.md` §4.2).

// The shell snippets in this test use POSIX `while [ ! -f ... ]; do sleep ...; done`
// syntax and redirections that do not run under Windows shells.
#![cfg(unix)]

use std::time::{Duration, Instant};

use escape_testkit::{
    FakeProvider, Script, ServerHarness, TestConfig, create_session, events_after, json_request,
    prompt,
};
use reqwest::Method;
use serde_json::{Value, json};

const COMMAND: &str = "while [ ! -f release-detached-job ]; do sleep 0.05; done; cargo test --help >/dev/null 2>&1 || true";

async fn transcript(client: &reqwest::Client, base: &str, session: &str) -> Vec<Value> {
    let url = format!("{base}/api/session/{session}/message?order=asc");
    let (status, body) = json_request(client, Method::GET, &url, None)
        .await
        .expect("messages request");
    assert!(status.is_success(), "{status}: {body}");
    body.get("data")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default()
}

fn tool_parts(messages: &[Value]) -> Vec<Value> {
    messages
        .iter()
        .filter_map(|message| message.get("content").and_then(Value::as_array))
        .flatten()
        .filter(|part| part.get("type").and_then(Value::as_str) == Some("tool"))
        .cloned()
        .collect()
}

fn notice_messages(messages: &[Value]) -> Vec<&Value> {
    messages
        .iter()
        .filter(|message| {
            message
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| text.contains("<job-completed"))
        })
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn foreground_shell_detach_delivers_durable_job_completed_notice_once() {
    let fake = FakeProvider::start(Script::ToolThenText {
        tool: "shell".to_owned(),
        arguments: json!({"command": COMMAND, "timeout": 60_000}),
        text: "started background build".to_owned(),
    })
    .await
    .unwrap();
    let mut harness = ServerHarness::start(
        env!("CARGO_BIN_EXE_escape-agent"),
        TestConfig::new()
            .with_provider(fake.base_url())
            .with_permission("shell", "*", "allow"),
    )
    .await
    .unwrap();
    let client = harness.client().clone();
    let base = harness.base_url().to_owned();
    let session = create_session(&client, &base).await.unwrap();
    prompt(&client, &base, &session, "start the detached build")
        .await
        .unwrap();

    // 1. Foreground conveyor shell registers a running wait + durable metadata.
    let deadline = Instant::now() + Duration::from_secs(60);
    let (wait_id, job_id) = loop {
        let messages = transcript(&client, &base, &session).await;
        if let Some(part) = tool_parts(&messages).into_iter().find(|part| {
            part.pointer("/state/status").and_then(Value::as_str) == Some("running")
                && part
                    .pointer("/state/metadata/job")
                    .and_then(Value::as_str)
                    .is_some()
                && part
                    .pointer("/state/metadata/waitID")
                    .and_then(Value::as_str)
                    .is_some()
        }) {
            let metadata = part.pointer("/state/metadata").expect("running metadata");
            assert_eq!(metadata["status"], "running");
            assert_eq!(metadata["subscribed"], true);
            let wait_id = metadata["waitID"].as_str().unwrap().to_owned();
            let job_id = metadata["job"].as_str().unwrap().to_owned();
            assert!(wait_id.starts_with("wait_"), "{wait_id}");
            assert!(job_id.starts_with("job_"), "{job_id}");
            break (wait_id, job_id);
        }
        assert!(
            Instant::now() < deadline,
            "foreground shell never reported running metadata; stderr:\n{}",
            harness.stderr_tail()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    // 2. Detach returns promptly and the turn continues while the job is gated.
    let started = Instant::now();
    let (status, body) = json_request(
        &client,
        Method::POST,
        &format!("{base}/api/session/{session}/background"),
        None,
    )
    .await
    .unwrap();
    assert_eq!(status.as_u16(), 204, "{status}: {body:?}");
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "detach request blocked for {:?}",
        started.elapsed()
    );

    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let messages = transcript(&client, &base, &session).await;
        let completed = tool_parts(&messages).into_iter().any(|part| {
            part.pointer("/state/metadata/waitID")
                .and_then(Value::as_str)
                == Some(wait_id.as_str())
                && part.pointer("/state/status").and_then(Value::as_str) == Some("completed")
                && part
                    .pointer("/state/metadata/background")
                    .and_then(Value::as_bool)
                    == Some(true)
        });
        let text_seen = messages.iter().any(|message| {
            message.get("type").and_then(Value::as_str) == Some("assistant")
                && message
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|parts| {
                        parts.iter().any(|part| {
                            part.get("text")
                                .and_then(Value::as_str)
                                .is_some_and(|text| text.contains("started background build"))
                        })
                    })
        });
        if completed && text_seen {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "detached shell blocked the turn; stderr:\n{}",
            harness.stderr_tail()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let messages = transcript(&client, &base, &session).await;
    let detached_part = tool_parts(&messages)
        .into_iter()
        .find(|part| {
            part.pointer("/state/metadata/waitID")
                .and_then(Value::as_str)
                == Some(wait_id.as_str())
        })
        .expect("completed detached tool part");
    let metadata = detached_part
        .pointer("/state/metadata")
        .expect("detached metadata");
    assert_eq!(metadata["job"], job_id.as_str());
    assert_eq!(metadata["status"], "running");
    assert_eq!(metadata["notify"], true);
    assert_eq!(metadata["subscribed"], true);
    assert!(
        notice_messages(&messages).is_empty(),
        "job is still gated by the release file; no completion notice yet"
    );

    // 3. Release the job; the real host bridge must deliver one durable notice.
    std::fs::write(harness.directory().join("release-detached-job"), b"go").expect("release file");
    let deadline = Instant::now() + Duration::from_secs(60);
    let notice_id = loop {
        let messages = transcript(&client, &base, &session).await;
        let notices = notice_messages(&messages);
        assert!(
            notices.len() <= 1,
            "duplicate job-completed notices: {notices:?}"
        );
        if let Some(notice) = notices.first() {
            let text = notice
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default();
            assert!(text.contains(&format!("id=\"{job_id}\"")), "{text}");
            assert!(text.contains("status=\"succeeded\""), "{text}");
            assert!(text.contains(COMMAND), "{text}");
            let id = notice
                .get("id")
                .and_then(Value::as_str)
                .expect("notice message id")
                .to_owned();
            assert_eq!(
                id,
                format!("msg_job_{job_id}_{session}"),
                "deterministic durable inbox/message id"
            );
            break id;
        }
        assert!(
            Instant::now() < deadline,
            "job-completed notice never arrived; stderr:\n{}",
            harness.stderr_tail()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    };

    // 4. The notice is its own queued turn, delivered and promoted exactly once.
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let messages = transcript(&client, &base, &session).await;
        let notices = notice_messages(&messages).len();
        let (_, active) = json_request(
            &client,
            Method::GET,
            &format!("{base}/api/session/active"),
            None,
        )
        .await
        .unwrap();
        let running = active
            .pointer("/data")
            .and_then(Value::as_object)
            .is_some_and(|sessions| sessions.contains_key(session.as_str()));
        let assistants = messages
            .iter()
            .filter(|message| message.get("type").and_then(Value::as_str) == Some("assistant"))
            .count();
        if notices == 1 && !running && assistants >= 2 {
            break;
        }
        assert!(notices <= 1, "duplicate notices while settling");
        assert!(
            Instant::now() < deadline,
            "notice turn did not settle: notices={notices} running={running} assistants={assistants} stderr:\n{}",
            harness.stderr_tail()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    let messages = transcript(&client, &base, &session).await;
    assert_eq!(
        notice_messages(&messages).len(),
        1,
        "exactly one durable job-completed notice"
    );
    let events = events_after(&client, &base, &session).await.unwrap();
    let count_event = |kind: &str| {
        events
            .iter()
            .filter(|event| {
                event.get("type").and_then(Value::as_str) == Some(kind)
                    && event.pointer("/data/inboxID").and_then(Value::as_str)
                        == Some(notice_id.as_str())
            })
            .count()
    };
    assert_eq!(count_event("session.inbox.enqueued"), 1, "{events:?}");
    assert_eq!(count_event("session.inbox.delivered"), 1, "{events:?}");
    harness.stop().await;
}

#[tokio::test]
async fn foreground_shell_normal_completion_skips_job_completed_notice() {
    let fake = FakeProvider::start(Script::ToolThenText {
        tool: "shell".to_owned(),
        arguments: json!({
            "command": "cargo test --help >/dev/null 2>&1 || true",
            "timeout": 60_000,
        }),
        text: "foreground build done".to_owned(),
    })
    .await
    .unwrap();
    let mut harness = ServerHarness::start(
        env!("CARGO_BIN_EXE_escape-agent"),
        TestConfig::new()
            .with_provider(fake.base_url())
            .with_permission("shell", "*", "allow"),
    )
    .await
    .unwrap();
    let client = harness.client().clone();
    let base = harness.base_url().to_owned();
    let session = create_session(&client, &base).await.unwrap();
    prompt(&client, &base, &session, "run the foreground build")
        .await
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let messages = transcript(&client, &base, &session).await;
        let completed = tool_parts(&messages).into_iter().any(|part| {
            part.pointer("/state/status").and_then(Value::as_str) == Some("completed")
                && part.pointer("/state/metadata/background").is_none()
        });
        let text_seen = messages.iter().any(|message| {
            message.get("type").and_then(Value::as_str) == Some("assistant")
                && message
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|parts| {
                        parts.iter().any(|part| {
                            part.get("text")
                                .and_then(Value::as_str)
                                .is_some_and(|text| text.contains("foreground build done"))
                        })
                    })
        });
        if completed && text_seen {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "foreground shell turn did not finish; stderr:\n{}",
            harness.stderr_tail()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    // Give any mistaken notification turn time to start and settle.
    tokio::time::sleep(Duration::from_millis(600)).await;
    let messages = transcript(&client, &base, &session).await;
    assert!(
        notice_messages(&messages).is_empty(),
        "normal foreground completion must not enqueue <job-completed>: {messages:?}"
    );
    let assistants = messages
        .iter()
        .filter(|message| message.get("type").and_then(Value::as_str) == Some("assistant"))
        .count();
    assert_eq!(assistants, 2, "tool step + final answer only");
    let events = events_after(&client, &base, &session).await.unwrap();
    assert!(
        events.iter().all(|event| {
            !(event.get("type").and_then(Value::as_str) == Some("session.inbox.enqueued")
                && event
                    .pointer("/data/inboxID")
                    .and_then(Value::as_str)
                    .is_some_and(|id| id.starts_with("msg_job_")))
        }),
        "no job-completed inbox item were enqueued: {events:?}"
    );
    harness.stop().await;
}
