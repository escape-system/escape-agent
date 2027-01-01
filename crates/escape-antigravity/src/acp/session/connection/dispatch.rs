
async fn handle_agent_request(shared: &Arc<Shared>, request: &Request) -> Response {
    let params = request.params.clone().unwrap_or(Value::Null);
    let handler = &shared.handler;
    let result = match request.method.as_str() {
        "session/request_permission" => {
            match serde_json::from_value::<RequestPermissionParams>(params) {
                Ok(params) => handler
                    .request_permission(params)
                    .await
                    .and_then(|result| Ok(serde_json::to_value(result)?)),
                Err(error) => Err(AcpError::InvalidParams(error.to_string())),
            }
        }
        "fs/read_text_file" => {
            let Some(path) = params.get("path").and_then(Value::as_str) else {
                return Response::failure(
                    request.id.clone(),
                    RpcErrorObject {
                        code: codes::INVALID_PARAMS,
                        message: "missing or non-string 'path' in fs/read_text_file".to_owned(),
                        data: None,
                    },
                );
            };
            let line = params
                .get("line")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok());
            let limit = params
                .get("limit")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok());
            let session_id = params.get("sessionId").and_then(Value::as_str);
            handler
                .read_text_file_for_session(session_id, path, line, limit)
                .await
                .map(|content| json!({ "content": content }))
        }
        "fs/write_text_file" => {
            let Some(path) = params.get("path").and_then(Value::as_str) else {
                return Response::failure(
                    request.id.clone(),
                    RpcErrorObject {
                        code: codes::INVALID_PARAMS,
                        message: "missing or non-string 'path' in fs/write_text_file".to_owned(),
                        data: None,
                    },
                );
            };
            let Some(content) = params.get("content").and_then(Value::as_str) else {
                return Response::failure(
                    request.id.clone(),
                    RpcErrorObject {
                        code: codes::INVALID_PARAMS,
                        message: "missing or non-string 'content' in fs/write_text_file".to_owned(),
                        data: None,
                    },
                );
            };
            handler
                .write_text_file(path, content)
                .await
                .map(|()| json!({}))
        }
        "elicitation/create" => {
            let session_id = params
                .get("sessionId")
                .and_then(Value::as_str)
                .map(str::to_owned);
            handler
                .elicit_for_session(session_id.as_deref(), params)
                .await
        }
        other => Err(AcpError::MethodNotFound(other.to_owned())),
    };
    match result {
        Ok(value) => Response::success(request.id.clone(), value),
        Err(error) => {
            let (code, message) = match &error {
                AcpError::Unsupported(_) | AcpError::InvalidParams(_) => {
                    (codes::INVALID_PARAMS, error.to_string())
                }
                AcpError::MethodNotFound(_) => (codes::METHOD_NOT_FOUND, error.to_string()),
                _ => (codes::INTERNAL_ERROR, error.to_string()),
            };
            Response::failure(
                request.id.clone(),
                RpcErrorObject {
                    code,
                    message,
                    data: None,
                },
            )
        }
    }
}

fn maybe_forward_auth_line(shared: &Shared, line: &str) -> bool {
    let trimmed = line.trim_end_matches('\r');
    let extracted = if let Some(rest) = trimmed.strip_prefix(AUTH_STDOUT_PREFIX) {
        Some(rest.trim().to_owned())
    } else if let Some(rest) = trimmed.strip_prefix(AUTH_BROWSER_MARKER) {
        serde_json::from_str::<String>(rest.trim()).ok()
    } else {
        None
    };
    let Some(url) = extracted else {
        return false;
    };
    if let Some(tx) = &shared.auth_url_tx {
        let _ = tx.send(url);
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::client::DenyAllClient;

    fn test_connection() -> AcpConnection {
        let (tx, _rx) = mpsc::channel(8);
        let (updates, _) = broadcast::channel(8);
        let shared = Arc::new(Shared {
            tx,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(0),
            handler: Arc::new(DenyAllClient),
            updates,
            closed: AtomicBool::new(false),
            close_notified: AtomicBool::new(false),
            stderr: Mutex::new(Vec::new()),
            last_session_id: Mutex::new(None),
            auth_url_tx: None,
            dispatch_permits: Arc::new(Semaphore::new(1)),
            session_activity: Mutex::new(HashMap::new()),
            cancel_settle_notify: Notify::new(),
        });
        AcpConnection { shared }
    }

    #[test]
    fn session_activity_isolates_sessions_and_unscoped_requests() {
        let conn = test_connection();
        let (slot_a, guard_a) = conn.shared.register_session_activity("ses_a");

        // Single active waiter receives unscoped request activity.
        conn.shared.note_unscoped_request_activity();
        assert_eq!(slot_a.seq.load(Ordering::Acquire), 1);

        // Register a second overlapping waiter.
        let (slot_b, guard_b) = conn.shared.register_session_activity("ses_b");

        // Activity for ses_b must never advance ses_a.
        conn.shared.note_session_activity("ses_b");
        assert_eq!(slot_a.seq.load(Ordering::Acquire), 1);
        assert_eq!(slot_b.seq.load(Ordering::Acquire), 1);

        // Unscoped requests with multiple active waiters must not reset either session.
        conn.shared.note_unscoped_request_activity();
        assert_eq!(slot_a.seq.load(Ordering::Acquire), 1);
        assert_eq!(slot_b.seq.load(Ordering::Acquire), 1);

        // Dropping guard_b leaves guard_a alone; unscoped activity flows to ses_a again.
        drop(guard_b);
        conn.shared.note_unscoped_request_activity();
        assert_eq!(slot_a.seq.load(Ordering::Acquire), 2);
        drop(guard_a);
        assert!(lock(&conn.shared.session_activity).is_empty());
    }

    #[tokio::test]
    async fn wait_for_session_idle_settles_on_removal_and_times_out_when_stuck() {
        let conn = test_connection();
        assert!(
            conn.wait_for_session_idle("ses_a", Duration::from_millis(50))
                .await
        );

        let id = RequestId::Number(1);
        let (tx, _rx) = oneshot::channel();
        lock(&conn.shared.pending).insert(
            id.clone(),
            PendingRequest {
                tx,
                session_id: Some("ses_a".to_owned()),
            },
        );

        // Different session is idle immediately.
        assert!(
            conn.wait_for_session_idle("ses_b", Duration::from_millis(50))
                .await
        );
        // Stuck request times out cleanly.
        assert!(
            !conn
                .wait_for_session_idle("ses_a", Duration::from_millis(30))
                .await
        );

        let conn_clone = conn.clone();
        let waiter = tokio::spawn(async move {
            conn_clone
                .wait_for_session_idle("ses_a", Duration::from_secs(2))
                .await
        });
        tokio::task::yield_now().await;
        if let Some(removed) = lock(&conn.shared.pending).remove(&id) {
            let _ = removed.tx.send(Ok(json!({ "stopReason": "cancelled" })));
            conn.shared.cancel_settle_notify.notify_waiters();
        }
        assert!(waiter.await.expect("waiter join"));
    }
}
