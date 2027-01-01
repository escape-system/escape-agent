

impl Runtime {

    #[allow(clippy::too_many_arguments)]
    async fn record_and_emit_retry(
        &self,
        session_id: &str,
        directory: &str,
        assistant_msg_id: MessageId,
        job_id: String,
        attempt: u32,
        now: i64,
        at_ms: i64,
        error: &StructuredError,
    ) {
        {
            let mut state = self.inner.reliability.lock().expect("reliability state");
            state.retries.insert(
                session_id.to_owned(),
                PendingRetry {
                    attempt,
                    job_id: Some(job_id),
                    at_ms,
                    message: error.message.clone(),
                    dispatched_at: None,
                },
            );
        }

        let _ = self
            .inner
            .config
            .store
            .mark_session_idle_with_reason(session_id, now, "interrupted", Some("retry"))
            .await;

        let _ = self
            .emit(
                session_id,
                directory,
                SessionRetryScheduled {
                    session_id: Runtime::session_id(session_id),
                    assistant_message_id: assistant_msg_id,
                    attempt,
                    at: at_ms,
                    error: error.clone(),
                },
            )
            .await;
        let _ = self
            .emit(
                session_id,
                directory,
                SessionStatusUpdated {
                    session_id: Runtime::session_id(session_id),
                    status: SessionStatus::Retry {
                        attempt,
                        message: error.message.clone(),
                        action: None,
                        next: at_ms,
                    },
                },
            )
            .await;
    }

    async fn latest_assistant_message(
        &self,
        session_id: &str,
    ) -> Option<(MessageId, Option<Value>)> {
        let page = self
            .inner
            .config
            .store
            .list_messages(escape_store::MessageQuery {
                session_id: session_id.to_owned(),
                limit: 10,
                order: escape_store::Order::Desc,
                cursor: None,
                kind: None,
            })
            .await
            .ok()?;
        page.items.into_iter().find_map(|msg| {
            if msg.get("type").and_then(Value::as_str) != Some("assistant") {
                return None;
            }
            let id = msg
                .get("id")
                .and_then(Value::as_str)
                .map(MessageId::from_wire)?;
            let model = msg.get("model").cloned().filter(|value| !value.is_null());
            Some((id, model))
        })
    }

    async fn session_model_value(&self, session_id: &str) -> Option<Value> {
        self.inner
            .config
            .store
            .get_session(session_id)
            .await
            .ok()
            .flatten()
            .and_then(|row| row.get("model").cloned())
            .filter(|value| !value.is_null())
    }
}


#[derive(Debug, Clone)]
struct RetryJobInfo {
    attempt: u32,
    at_ms: i64,
    message: String,
}

impl RetryJobInfo {
    fn from_job(job: &Job) -> Option<Self> {
        if let Some(meta) = job.metadata.as_ref().and_then(|value| value.get("retry")) {
            let attempt = meta
                .get("attempt")
                .and_then(Value::as_u64)
                .and_then(|value| u32::try_from(value).ok())
                .filter(|attempt| *attempt >= 1)?;
            let at_ms = meta
                .get("atMs")
                .and_then(Value::as_i64)
                .or(match job.state {
                    JobState::Scheduled { run_at_ms } => Some(run_at_ms),
                    _ => None,
                })
                .unwrap_or(job.queued_ms);
            let message = meta
                .get("message")
                .and_then(Value::as_str)
                .or_else(|| {
                    meta.get("error")
                        .and_then(|error| error.get("message"))
                        .and_then(Value::as_str)
                })
                .unwrap_or_default()
                .to_owned();
            return Some(Self {
                attempt,
                at_ms,
                message,
            });
        }
        let reason = job.reason.as_deref()?;
        let rest = reason.strip_prefix("Auto-retry #")?;
        let (attempt_str, remainder) = rest.split_once(' ').unwrap_or((rest, ""));
        let attempt: u32 = attempt_str.parse().ok().filter(|attempt| *attempt >= 1)?;
        let message = remainder
            .strip_prefix("after ")
            .unwrap_or(remainder)
            .trim()
            .to_owned();
        let at_ms = match job.state {
            JobState::Scheduled { run_at_ms } => run_at_ms,
            _ => job.queued_ms,
        };
        Some(Self {
            attempt,
            at_ms,
            message,
        })
    }
}

#[derive(Clone, Copy)]
struct RetryMetadataInput<'a> {
    attempt: u32,
    session_id: &'a str,
    assistant_msg_id: &'a MessageId,
    now: i64,
    at_ms: i64,
    delay_ms: u64,
    error: &'a StructuredError,
    model: Option<&'a Value>,
    idempotency_key: &'a str,
    mission_id: Option<&'a str>,
}

fn retry_job_metadata(input: &RetryMetadataInput<'_>) -> Value {
    let RetryMetadataInput {
        attempt,
        session_id,
        assistant_msg_id,
        now,
        at_ms,
        delay_ms,
        error,
        model,
        idempotency_key,
        mission_id,
    } = *input;
    let mut retry = Map::new();
    retry.insert("attempt".to_owned(), json!(attempt));
    retry.insert("maxAttempts".to_owned(), json!(MAX_TURN_AUTO_RETRIES));
    retry.insert("scheduledAt".to_owned(), json!(now));
    retry.insert("atMs".to_owned(), json!(at_ms));
    retry.insert("delayMs".to_owned(), json!(delay_ms));
    retry.insert("sessionID".to_owned(), json!(session_id));
    retry.insert(
        "assistantMessageID".to_owned(),
        json!(assistant_msg_id.as_str()),
    );
    retry.insert("message".to_owned(), json!(error.message));
    retry.insert(
        "error".to_owned(),
        serde_json::to_value(error)
            .unwrap_or_else(|_| json!({ "type": error.kind, "message": error.message })),
    );
    retry.insert("idempotencyKey".to_owned(), json!(idempotency_key));
    if let Some(model) = model {
        retry.insert("model".to_owned(), model.clone());
    }
    if let Some(mission_id) = mission_id {
        retry.insert("missionID".to_owned(), json!(mission_id));
    }
    json!({ "retry": Value::Object(retry) })
}

async fn live_retry_jobs(jobs: &escape_jobs::JobService, session_id: &str) -> Vec<Job> {
    jobs.jobs(None, true)
        .await
        .into_iter()
        .filter(|job| {
            job.kind == JobKind::Prompt
                && job.label.as_deref() == Some(AUTO_RETRY_LABEL)
                && !job.state.is_terminal()
                && (job.notify_session_id.as_deref() == Some(session_id)
                    || job.owner_session.as_deref() == Some(session_id))
        })
        .collect()
}

fn is_recoverable_transient_error(error: &StructuredError) -> bool {
    let kind = error.kind.to_ascii_lowercase();
    if kind == "cooldownerror" {
        return error
            .retry_after_ms
            .is_none_or(|ms| ms <= MAX_AUTO_RETRY_AFTER_MS);
    }
    if matches!(
        kind.as_str(),
        "autherror"
            | "quotaerror"
            | "policyblockederror"
            | "invalidrequesterror"
            | "contextlengtherror"
            | "messageabortederror"
            | "configerror"
            | "agentnotfounderror"
            | "modelnotfounderror"
            | "notfounderror"
    ) {
        return false;
    }
    let msg = error.message.to_ascii_lowercase();
    if msg.contains("quota")
        || msg.contains("insufficient_quota")
        || msg.contains("gousagelimiterror")
        || msg.contains("usage limit reached")
        || msg.contains("invalid api key")
        || msg.contains("unauthorized")
        || msg.contains("context length")
    {
        return false;
    }
    if error
        .retry_after_ms
        .is_some_and(|ms| ms > MAX_AUTO_RETRY_AFTER_MS)
    {
        return false;
    }
    if matches!(error.status, Some(408 | 425 | 429 | 500 | 502 | 503 | 504)) {
        return true;
    }
    if error
        .status
        .is_some_and(|s| matches!(s, 400..=404 | 413 | 422))
    {
        return false;
    }
    kind.contains("transport")
        || kind.contains("ratelimit")
        || msg.contains("http 503")
        || msg.contains("http 502")
        || msg.contains("http 504")
        || msg.contains("http 429")
        || msg.contains("503 service")
        || (msg.contains("unavailable")
            && !msg.contains("modelunavailable")
            && error.status.is_none_or(|s| s >= 500 || s == 429))
        || msg.contains("overloaded")
        || msg.contains("rate limit")
        || msg.contains("rate_limit")
        || msg.contains("stream closed")
        || msg.contains("routed stream failed")
        || msg.contains("stream failed")
        || msg.contains("upstream stream")
        || msg.contains("upstream error")
        || msg.contains("upstream request failed")
        || msg.contains("connection reset")
        || msg.contains("timed out")
        || msg.contains("empty response")
}

#[cfg(test)]
mod tests {
    use super::is_recoverable_transient_error;
    use escape_types::StructuredError;

    #[test]
    fn monthly_usage_limit_429_is_not_auto_retried() {
        let err = StructuredError {
            kind: "ProviderError".to_owned(),
            message: r#"provider returned HTTP 429: {"error":{"type":"GoUsageLimitError","message":"OpenCode Go usage limit reached (monthly, resets in 2d 23h)."}}"#.to_owned(),
            status: Some(429),
            retry_after_ms: Some(257_525_000),
            response: None,
        };
        assert!(!is_recoverable_transient_error(&err));
    }

    #[test]
    fn long_retry_after_429_is_not_clamped_into_futile_retry() {
        let err = StructuredError {
            kind: "ProviderError".to_owned(),
            message: "rate limited".to_owned(),
            status: Some(429),
            retry_after_ms: Some(3_600_000),
            response: None,
        };
        assert!(!is_recoverable_transient_error(&err));
    }

    #[test]
    fn short_rate_limit_429_remains_recoverable() {
        let err = StructuredError {
            kind: "ProviderError".to_owned(),
            message: "rate limited".to_owned(),
            status: Some(429),
            retry_after_ms: Some(120_000),
            response: None,
        };
        assert!(is_recoverable_transient_error(&err));
    }

    #[test]
    fn quota_429_is_not_auto_retried() {
        let err = StructuredError {
            kind: "ProviderError".to_owned(),
            message: "HTTP 429 insufficient_quota".to_owned(),
            status: Some(429),
            retry_after_ms: None,
            response: None,
        };
        assert!(!is_recoverable_transient_error(&err));
    }

    #[test]
    fn cooldown_and_routed_stream_errors_are_auto_retried_within_cap() {
        let cooling = StructuredError {
            kind: "CooldownError".to_owned(),
            message: "all configured credentials for `malibu` are currently cooling down (quota; retry in 277s)".to_owned(),
            status: None,
            response: None,
            retry_after_ms: Some(277_000),
        };
        assert!(is_recoverable_transient_error(&cooling));

        let too_long = StructuredError {
            retry_after_ms: Some(900_000),
            ..cooling
        };
        assert!(!is_recoverable_transient_error(&too_long));

        let routed = StructuredError {
            kind: "ProviderError".to_owned(),
            message: "api_error: Routed stream failed".to_owned(),
            status: None,
            response: None,
            retry_after_ms: None,
        };
        assert!(is_recoverable_transient_error(&routed));
    }
}
