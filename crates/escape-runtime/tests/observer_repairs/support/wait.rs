
pub(crate) async fn wait_for_observer_text(store: &Store, session: &str, expected: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(found) = observer_rows(store, session)
            .await
            .into_iter()
            .find(|row| observer_text(row) == Some(expected))
        {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for an observer synthetic row with {expected:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) async fn wait_for_model(store: &Store, session: &str, model: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let row = store
            .get_session(session)
            .await
            .expect("session")
            .expect("session exists");
        if row["model"]["id"].as_str() == Some(model) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {session} to switch to {model}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) async fn wait_until_running(runtime: &Runtime, session: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if runtime.active().iter().any(|id| id == session) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {session} to become active"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
