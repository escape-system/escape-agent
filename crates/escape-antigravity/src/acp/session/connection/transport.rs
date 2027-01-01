
impl AcpConnection {
    /// Starts the reader/writer/stderr tasks on an already spawned process.
    ///
    /// The process handle itself stays with the caller (see [`super::AcpClient`]),
    /// which owns it for the lifetime of the connection.
    pub fn start(process: &mut RuntimeProcess, handler: Arc<dyn AcpClientHandler>) -> Result<Self> {
        Self::start_with_auth_urls(process, handler, None)
    }

    /// Starts reader/writer/stderr tasks, forwarding any OAuth links printed on
    /// stdout/stderr into `auth_url_tx`.
    pub fn start_with_auth_urls(
        process: &mut RuntimeProcess,
        handler: Arc<dyn AcpClientHandler>,
        auth_url_tx: Option<mpsc::UnboundedSender<String>>,
    ) -> Result<Self> {
        let stdin = process
            .take_stdin()
            .ok_or_else(|| AcpError::Transport("child stdin unavailable".to_owned()))?;
        let stdout = process
            .take_stdout()
            .ok_or_else(|| AcpError::Transport("child stdout unavailable".to_owned()))?;
        let stderr = process.take_stderr();
        let (tx, rx) = mpsc::channel(64);
        let (updates, _) = broadcast::channel(EVENT_CAPACITY);
        let shared = Arc::new(Shared {
            tx,
            pending: Mutex::new(HashMap::new()),
            next_id: AtomicI64::new(0),
            handler,
            updates,
            closed: AtomicBool::new(false),
            close_notified: AtomicBool::new(false),
            stderr: Mutex::new(Vec::new()),
            last_session_id: Mutex::new(None),
            auth_url_tx,
            dispatch_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_DISPATCH)),
            session_activity: Mutex::new(HashMap::new()),
            cancel_settle_notify: Notify::new(),
        });
        tokio::spawn(writer_loop(stdin, rx, Arc::clone(&shared)));
        if let Some(stderr) = stderr {
            let shared = Arc::clone(&shared);
            tokio::spawn(async move {
                let mut stderr = stderr;
                let mut buffer = [0_u8; 4096];
                let mut pending = String::new();
                while let Ok(read) = stderr.read(&mut buffer).await {
                    if read == 0 {
                        break;
                    }
                    shared.push_stderr(&buffer[..read]);
                    if shared.auth_url_tx.is_some() {
                        pending.push_str(&String::from_utf8_lossy(&buffer[..read]));
                        while let Some(idx) = pending.find('\n') {
                            let line = pending[..idx].trim_end_matches('\r').to_owned();
                            pending.drain(..=idx);
                            maybe_forward_auth_line(&shared, &line);
                        }
                        if pending.len() > 32 * 1024 {
                            pending.clear();
                        }
                    }
                }
                if shared.auth_url_tx.is_some() && !pending.trim().is_empty() {
                    maybe_forward_auth_line(&shared, pending.trim_end_matches('\r'));
                }
            });
        }
        tokio::spawn(reader_loop(Arc::clone(&shared), stdout));
        Ok(Self { shared })
    }

    /// Subscribes to `session/update` notifications.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<SessionUpdateEvent> {
        self.shared.updates.subscribe()
    }

    /// Sends a request and waits for its response.
    pub async fn request(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        self.request_with_cancel(method, params, None, timeout)
            .await
    }

    /// Sends a request and, on timeout, sends `session/cancel` (when
    /// `cancel_session_id` is provided) followed by `$/cancel_request`.
    pub async fn request_with_cancel(
        &self,
        method: &str,
        params: Option<Value>,
        cancel_session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value> {
        let (id, mut rx) = self
            .begin_request_for_session(method, params, cancel_session_id)
            .await?;
        let mut guard = PendingGuard {
            pending: &self.shared.pending,
            cancel_settle_notify: &self.shared.cancel_settle_notify,
            id: id.clone(),
            active: true,
        };
        match tokio::time::timeout(timeout, &mut rx).await {
            Ok(Ok(result)) => {
                guard.active = false;
                result
            }
            Ok(Err(_)) => {
                guard.active = false;
                Err(AcpError::Closed)
            }
            Err(_) => {
                drop(guard);
                self.send_timeout_cancel(&id, cancel_session_id);
                Err(AcpError::Timeout(timeout))
            }
        }
    }

    /// Sends a session-scoped request guarded by an idle timeout rather than a
    /// fixed wall-clock cap.
    ///
    /// Progress is tracked per `session_id` directly on incoming
    /// `session/update` notifications and agent-initiated requests (bypassing
    /// the broadcast channel so unrelated session floods or `Lagged` errors can
    /// never reset the deadline). When the deadline fires, `is_waiting` is
    /// polled so prompts parked on user permission/question replies do not time
    /// out prematurely.
    pub async fn request_with_idle_timeout<F, Fut>(
        &self,
        method: &str,
        params: Option<Value>,
        session_id: &str,
        idle_timeout: Duration,
        is_waiting: F,
    ) -> Result<Value>
    where
        F: Fn() -> Fut,
        Fut: std::future::Future<Output = bool>,
    {
        let (slot, _activity_guard) = self.shared.register_session_activity(session_id);
        let mut last_seq = slot.seq.load(Ordering::Acquire);
        let (id, mut rx) = self
            .begin_request_for_session(method, params, Some(session_id))
            .await?;
        let mut guard = PendingGuard {
            pending: &self.shared.pending,
            cancel_settle_notify: &self.shared.cancel_settle_notify,
            id: id.clone(),
            active: true,
        };
        let mut deadline = tokio::time::Instant::now() + idle_timeout;
        loop {
            let notified = slot.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let cur_seq = slot.seq.load(Ordering::Acquire);
            if cur_seq != last_seq {
                last_seq = cur_seq;
                deadline = tokio::time::Instant::now() + idle_timeout;
                continue;
            }
            let sleep = tokio::time::sleep_until(deadline);
            tokio::pin!(sleep);
            tokio::select! {
                biased;
                res = &mut rx => {
                    guard.active = false;
                    break match res {
                        Ok(result) => result,
                        Err(_) => Err(AcpError::Closed),
                    };
                }
                () = &mut notified => {
                    last_seq = slot.seq.load(Ordering::Acquire);
                    deadline = tokio::time::Instant::now() + idle_timeout;
                }
                () = &mut sleep => {
                    let cur_seq = slot.seq.load(Ordering::Acquire);
                    if cur_seq != last_seq {
                        last_seq = cur_seq;
                        deadline = tokio::time::Instant::now() + idle_timeout;
                        continue;
                    }
                    if is_waiting().await {
                        deadline = tokio::time::Instant::now() + idle_timeout;
                        continue;
                    }
                    drop(guard);
                    self.send_timeout_cancel(&id, Some(session_id));
                    break Err(AcpError::Timeout(idle_timeout));
                }
            }
        }
    }

    /// Waits up to `timeout` for any in-flight session-scoped request on
    /// `session_id` to receive its response (or for the connection to close).
    /// Returns `true` if settled, or `false` if `timeout` elapsed first.
    pub async fn wait_for_session_idle(&self, session_id: &str, timeout: Duration) -> bool {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let notified = self.shared.cancel_settle_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let in_flight = lock(&self.shared.pending)
                .values()
                .any(|req| req.session_id.as_deref() == Some(session_id));
            if !in_flight || self.is_closed() {
                return true;
            }
            if tokio::time::timeout_at(deadline, notified).await.is_err() {
                return false;
            }
        }
    }

    async fn begin_request_for_session(
        &self,
        method: &str,
        params: Option<Value>,
        session_id: Option<&str>,
    ) -> Result<(RequestId, oneshot::Receiver<Result<Value>>)> {
        let id = RequestId::Number(self.shared.next_id.fetch_add(1, Ordering::SeqCst) + 1);
        let (tx, rx) = oneshot::channel();
        lock(&self.shared.pending).insert(
            id.clone(),
            PendingRequest {
                tx,
                session_id: session_id.map(str::to_owned),
            },
        );
        let request = Incoming::Request(Request::new(id.clone(), method, params));
        if let Err(error) = self.shared.send(&request).await {
            if let Some(removed) = lock(&self.shared.pending).remove(&id)
                && removed.session_id.is_some()
            {
                self.shared.cancel_settle_notify.notify_waiters();
            }
            return Err(error);
        }
        Ok((id, rx))
    }

    fn send_timeout_cancel(&self, id: &RequestId, cancel_session_id: Option<&str>) {
        if let Some(session_id) = cancel_session_id {
            let session_cancel = Incoming::Notification(Notification::new(
                "session/cancel",
                Some(json!({"sessionId": session_id})),
            ));
            let _ = self.shared.try_send(&session_cancel);
        }
        let cancel = Incoming::Notification(Notification::new(
            "$/cancel_request",
            Some(json!({"requestId": id})),
        ));
        let _ = self.shared.try_send(&cancel);
    }

    /// Sends a notification.
    pub async fn notify(&self, method: &str, params: Option<Value>) -> Result<()> {
        self.shared
            .send(&Incoming::Notification(Notification::new(method, params)))
            .await
    }

    /// Whether the connection is closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.shared.closed.load(Ordering::SeqCst)
    }

    /// Lossy tail of the runtime's stderr, kept for exit diagnostics.
    #[must_use]
    pub fn stderr_tail(&self) -> String {
        self.shared.stderr_tail()
    }

    /// Closes the writer and fails every pending request.
    pub async fn close(&self) {
        if self.shared.closed.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = self.shared.tx.send(Outgoing::Close).await;
        self.shared.fail_pending(|| AcpError::Closed);
    }
}

async fn writer_loop(mut stdin: ChildStdin, mut rx: mpsc::Receiver<Outgoing>, shared: Arc<Shared>) {
    let mut write_failed = false;
    while let Some(item) = rx.recv().await {
        match item {
            Outgoing::Line(line) => {
                if stdin.write_all(&line).await.is_err()
                    || stdin.write_all(b"\n").await.is_err()
                    || stdin.flush().await.is_err()
                {
                    write_failed = true;
                    break;
                }
            }
            Outgoing::Close => break,
        }
    }
    drop(stdin);
    if write_failed && !shared.closed.swap(true, Ordering::SeqCst) {
        shared.fail_pending(|| AcpError::Transport("ACP stdin closed or write failed".to_owned()));
    }
}

async fn reader_loop(shared: Arc<Shared>, mut stdout: tokio::process::ChildStdout) {
    let mut decoder = NewlineDecoder::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = match stdout.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                shared
                    .handler
                    .on_error(&format!("ACP stdout read failed: {error}"));
                break;
            }
        };
        let (frames, capped) = decoder.feed(&buffer[..read]);
        if let Some(error) = capped {
            let msg = error.to_string();
            shared.handler.on_error(&msg);
            if let Some(session_id) = lock(&shared.last_session_id).clone() {
                let _ = shared.updates.send(SessionUpdateEvent {
                    session_id,
                    update: super::super::protocol::SessionUpdate::Notice(json!({
                        "sessionUpdate": "notice",
                        "level": "warning",
                        "message": format!("{msg}; oversized frame was skipped so the session remains active."),
                    })),
                });
            }
        }
        for frame in frames {
            let text = String::from_utf8_lossy(&frame);
            if maybe_forward_auth_line(&shared, &text) {
                continue;
            }
            match Incoming::parse(&text) {
                Ok(message) => dispatch(&shared, message),
                Err(error) => shared
                    .handler
                    .on_error(&format!("invalid ACP frame: {error}")),
            }
        }
    }
    if shared.closed.swap(true, Ordering::SeqCst) {
        return;
    }
    let reason = if shared.stderr_tail().is_empty() {
        "ACP agent process exited".to_owned()
    } else {
        format!("ACP agent process exited: {}", shared.stderr_tail())
    };
    shared.fail_pending(|| AcpError::Exited(reason.clone()));
    if !shared.close_notified.swap(true, Ordering::SeqCst) {
        shared.handler.on_error(&reason);
    }
}

fn dispatch(shared: &Arc<Shared>, message: Incoming) {
    match message {
        Incoming::Response(response) => {
            let Some(pending) = lock(&shared.pending).remove(&response.id) else {
                tracing::debug!(id = %response.id, "unmatched ACP response");
                return;
            };
            let result = match (response.result, response.error) {
                (_, Some(error)) => Err(AcpError::from_rpc(error.code, error.message, error.data)),
                (Some(result), None) => Ok(result),
                (None, None) => Err(AcpError::Protocol(
                    "response has neither result nor error".to_owned(),
                )),
            };
            let _ = pending.tx.send(result);
            if pending.session_id.is_some() {
                shared.cancel_settle_notify.notify_waiters();
            }
        }
        Incoming::Notification(notification) => {
            if notification.method == "session/update" {
                match notification.params {
                    Some(params) => {
                        match serde_json::from_value::<SessionUpdateNotification>(params) {
                            Ok(parsed) => {
                                *lock(&shared.last_session_id) = Some(parsed.session_id.clone());
                                shared.note_session_activity(&parsed.session_id);
                                let _ = shared.updates.send(SessionUpdateEvent {
                                    session_id: parsed.session_id,
                                    update: parsed.update,
                                });
                            }
                            Err(error) => shared
                                .handler
                                .on_error(&format!("invalid session/update: {error}")),
                        }
                    }
                    None => shared.handler.on_error("session/update without params"),
                }
                return;
            }
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                let Ok(_permit) = Arc::clone(&shared.dispatch_permits).acquire_owned().await else {
                    return;
                };
                let params = notification.params.unwrap_or(Value::Null);
                shared
                    .handler
                    .notification(&notification.method, params)
                    .await;
            });
        }
        Incoming::Request(request) => {
            if let Some(session_id) = request
                .params
                .as_ref()
                .and_then(|p| p.get("sessionId"))
                .and_then(Value::as_str)
            {
                shared.note_session_activity(session_id);
            } else {
                shared.note_unscoped_request_activity();
            }
            let shared = Arc::clone(shared);
            tokio::spawn(async move {
                let Ok(_permit) = Arc::clone(&shared.dispatch_permits).acquire_owned().await else {
                    return;
                };
                let response = handle_agent_request(&shared, &request).await;
                let _ = shared.send(&Incoming::Response(response)).await;
            });
        }
    }
}
