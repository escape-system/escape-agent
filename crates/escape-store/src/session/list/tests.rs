use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde_json::json;

use super::*;
use crate::{NewMessage, NewSession, SessionQuery};

async fn seed(store: &Store, id: &str, at: i64) {
    store
        .create_session(NewSession {
            id: id.to_owned(),
            parent_id: None,
            project_id: "prj_1".to_owned(),
            directory: "/tmp/one".to_owned(),
            title: Some(id.to_owned()),
            agent: None,
            model: None,
            metadata: None,
            permissions: None,
            time_created: at,
        })
        .await
        .expect("create session");
}

/// Touches a session exactly like an appended message does (`touch_session`
/// raises `time_updated` to at least the message time).
async fn touch(store: &Store, session: &str, at: i64) {
    store
        .append_message(NewMessage {
            id: format!("msg_{session}_{at}"),
            session_id: session.to_owned(),
            kind: "user".to_owned(),
            data: json!({ "text": "bump" }),
            time_created: at,
        })
        .await
        .expect("append message");
}

fn ids(page: &SessionPage) -> Vec<String> {
    page.items
        .iter()
        .map(|item| item["id"].as_str().unwrap_or_default().to_owned())
        .collect()
}

fn decode(raw: &str) -> Value {
    let bytes = URL_SAFE_NO_PAD.decode(raw).expect("cursor is base64url");
    serde_json::from_slice(&bytes).expect("cursor is json")
}

/// FAILS BEFORE THE FIX: unbounded, the ascending second page also returns the
/// session created after page 1, so a walk reports a row that was not in the
/// list when it started.
#[tokio::test]
async fn ascending_walk_excludes_sessions_created_after_the_first_page() {
    let store = Store::open_memory().await.expect("store");
    seed(&store, "ses_a", 1_000).await;
    seed(&store, "ses_b", 2_000).await;
    seed(&store, "ses_c", 3_000).await;

    let first = store
        .list_sessions(SessionQuery {
            limit: 2,
            order: Order::Asc,
            ..Default::default()
        })
        .await
        .expect("first page");
    assert_eq!(ids(&first), vec!["ses_a", "ses_b"]);
    let next = first.cursor.next.expect("next cursor");
    let payload = decode(&next);
    assert_eq!(
        payload["snapshot"].as_i64(),
        Some(3_000),
        "the first page freezes max(time_updated) in the cursor"
    );

    // A session created after the walk started.
    seed(&store, "ses_d", 4_000).await;

    let second = store
        .list_sessions(SessionQuery {
            cursor: Some(next),
            limit: 2,
            ..Default::default()
        })
        .await
        .expect("second page");
    assert_eq!(
        ids(&second),
        vec!["ses_c"],
        "a walk is the list as of its first page"
    );
}

/// FAILS BEFORE THE FIX: unbounded, an already-visited session that is touched
/// past the cursor comes back a second time later in the same ascending walk.
#[tokio::test]
async fn ascending_walk_does_not_repeat_a_touched_session() {
    let store = Store::open_memory().await.expect("store");
    seed(&store, "ses_a", 1_000).await;
    seed(&store, "ses_b", 2_000).await;
    seed(&store, "ses_c", 3_000).await;

    let first = store
        .list_sessions(SessionQuery {
            limit: 2,
            order: Order::Asc,
            ..Default::default()
        })
        .await
        .expect("first page");
    assert_eq!(ids(&first), vec!["ses_a", "ses_b"]);
    let next = first.cursor.next.expect("next cursor");

    // ses_a was already emitted, then it becomes active again.
    touch(&store, "ses_a", 4_000).await;

    let second = store
        .list_sessions(SessionQuery {
            cursor: Some(next),
            limit: 2,
            ..Default::default()
        })
        .await
        .expect("second page");
    assert_eq!(
        ids(&second),
        vec!["ses_c"],
        "a visited row must not reappear in the same walk"
    );
    assert!(
        second.cursor.next.is_none(),
        "the walk ends at its frozen last row"
    );
}

/// A cursor written before the `snapshot` field existed must keep working and
/// must not silently acquire a bound.
#[tokio::test]
async fn legacy_cursor_without_snapshot_still_pages() {
    let store = Store::open_memory().await.expect("store");
    seed(&store, "ses_a", 1_000).await;
    seed(&store, "ses_b", 2_000).await;
    seed(&store, "ses_c", 3_000).await;

    let legacy = URL_SAFE_NO_PAD.encode(
        serde_json::to_vec(&json!({
            "id": "ses_b",
            "time": 2_000,
            "order": "asc",
            "direction": "next",
            "filters": {},
        }))
        .expect("encode legacy cursor"),
    );
    let page = store
        .list_sessions(SessionQuery {
            limit: 2,
            cursor: Some(legacy),
            ..Default::default()
        })
        .await
        .expect("legacy page");
    assert_eq!(ids(&page), vec!["ses_c"]);
    // A non-empty page reached through a cursor always offers a `previous`
    // cursor; it must stay legacy too, or the walk would silently acquire a
    // bound halfway through.
    let previous = page.cursor.previous.expect("previous cursor");
    assert!(
        decode(&previous).get("snapshot").is_none(),
        "a legacy walk keeps emitting legacy cursors"
    );
}

/// Both directions and the backward walk keep their ordering and cursors.
#[tokio::test]
async fn ascending_previous_and_descending_walks_still_work() {
    let store = Store::open_memory().await.expect("store");
    seed(&store, "ses_a", 1_000).await;
    seed(&store, "ses_b", 2_000).await;
    seed(&store, "ses_c", 3_000).await;

    let first = store
        .list_sessions(SessionQuery {
            limit: 2,
            order: Order::Asc,
            ..Default::default()
        })
        .await
        .expect("asc page");
    assert_eq!(ids(&first), vec!["ses_a", "ses_b"]);
    assert!(first.cursor.previous.is_none());
    let second = store
        .list_sessions(SessionQuery {
            cursor: first.cursor.next,
            ..Default::default()
        })
        .await
        .expect("next page");
    assert_eq!(ids(&second), vec!["ses_c"]);
    let back = store
        .list_sessions(SessionQuery {
            cursor: second.cursor.previous,
            ..Default::default()
        })
        .await
        .expect("previous page");
    assert_eq!(ids(&back), vec!["ses_a", "ses_b"]);

    let desc = store
        .list_sessions(SessionQuery {
            limit: 2,
            ..Default::default()
        })
        .await
        .expect("desc page");
    assert_eq!(ids(&desc), vec!["ses_c", "ses_b"]);
    let tail = store
        .list_sessions(SessionQuery {
            cursor: desc.cursor.next,
            ..Default::default()
        })
        .await
        .expect("desc tail");
    assert_eq!(ids(&tail), vec!["ses_a"]);
}

/// Pins the documented residual hazard: the bound freezes the walk but does NOT
/// restore a row that was touched to a time still inside the snapshot. Moving a
/// row home needs an immutable sort key, which is a schema/UX decision.
#[tokio::test]
async fn row_touched_inside_the_snapshot_can_still_move_across_the_cursor() {
    let store = Store::open_memory().await.expect("store");
    seed(&store, "ses_a", 1_000).await;
    seed(&store, "ses_b", 2_000).await;
    seed(&store, "ses_c", 3_000).await;

    let first = store
        .list_sessions(SessionQuery {
            limit: 2,
            ..Default::default()
        })
        .await
        .expect("first page");
    assert_eq!(ids(&first), vec!["ses_c", "ses_b"]);
    let next = first.cursor.next.expect("next cursor");

    // 2_500 is <= the frozen snapshot (3_000), so the bound does not cover it.
    touch(&store, "ses_a", 2_500).await;

    let second = store
        .list_sessions(SessionQuery {
            cursor: Some(next),
            limit: 2,
            ..Default::default()
        })
        .await
        .expect("second page");
    assert!(
        ids(&second).is_empty(),
        "documented residual: the bound cannot un-skip a row that moved inside it"
    );
    let fresh = store
        .list_sessions(SessionQuery {
            limit: 5,
            ..Default::default()
        })
        .await
        .expect("fresh walk");
    assert_eq!(
        ids(&fresh),
        vec!["ses_c", "ses_a", "ses_b"],
        "a new walk sees the current order"
    );
}

#[tokio::test]
async fn search_escapes_sql_like_wildcards() {
    let store = Store::open_memory().await.expect("store");
    for (id, title, at) in [
        ("ses_pct", "save 100% now", 1_000),
        ("ses_nonpct", "save 100x now", 2_000),
        ("ses_under", "foo_bar item", 3_000),
        ("ses_nonunder", "fooxbar item", 4_000),
    ] {
        store
            .create_session(NewSession {
                id: id.to_owned(),
                parent_id: None,
                project_id: "prj_1".to_owned(),
                directory: "/tmp/one".to_owned(),
                title: Some(title.to_owned()),
                agent: None,
                model: None,
                metadata: None,
                permissions: None,
                time_created: at,
            })
            .await
            .expect("create session");
    }

    let pct = store
        .list_sessions(SessionQuery {
            search: Some("100%".to_owned()),
            ..Default::default()
        })
        .await
        .expect("pct query");
    assert_eq!(ids(&pct), vec!["ses_pct"]);

    let under = store
        .list_sessions(SessionQuery {
            search: Some("foo_bar".to_owned()),
            ..Default::default()
        })
        .await
        .expect("underscore query");
    assert_eq!(ids(&under), vec!["ses_under"]);
}
