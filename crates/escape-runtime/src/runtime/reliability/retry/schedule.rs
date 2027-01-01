

impl Runtime {

    /// Schedules a durable delayed `JobKind::Prompt` wakeup when a transient
    /// provider error (`503`/`429`/transport/empty stream) exhausts in-step retries.
    ///
    /// Durability: the job is enqueued with retry metadata (`attempt`, timing,
    /// error, model, idempotency key) via [`escape_jobs::JobService::enqueue_with_metadata`],
    /// its snapshot is persisted synchronously to the store so a kill -9 during
    /// backoff still restores it, and the per-failure idempotency key
    /// `retry:{session_id}:{attempt}:{assistant_message_id}` is claimed in
    /// `mission_delivery` before enqueueing so neither races nor restarts can
    /// schedule a duplicate job.
    #[allow(clippy::too_many_lines)]
    pub(crate) async fn maybe_schedule_transient_retry(
        &self,
        session_id: &str,
        directory: &str,
        error: &StructuredError,
    ) -> Option<PendingRetryView> {
        let jobs = self.jobs()?;
        if !is_recoverable_transient_error(error) {
            return None;
        }
        let (assistant_msg_id, assistant_model) = self.latest_assistant_message(session_id).await?;
        let now = now_millis();
        let attempt = {
            let state = self.inner.reliability.lock().expect("reliability state");
            state
                .retries
                .get(session_id)
                .map_or(1, |prev| prev.attempt.saturating_add(1))
        };
        if attempt > MAX_TURN_AUTO_RETRIES {
            return None;
        }

        let delay_ms = error.retry_after_ms.map_or_else(
            || {
                let idx = usize::try_from(attempt.saturating_sub(1))
                    .unwrap_or(0)
                    .min(AUTO_RETRY_BACKOFF_MS.len() - 1);
                AUTO_RETRY_BACKOFF_MS[idx]
            },
            |ms| {
                let max_wait = u64::try_from(MAX_AUTO_RETRY_AFTER_MS).unwrap_or(600_000);
                // Add a small 1s cushion for cooldown expiry so the resumed turn
                // does not wake up a millisecond before the key pool clears.
                let padded = if error.kind.eq_ignore_ascii_case("cooldownerror") {
                    ms.saturating_add(1_000)
                } else {
                    ms
                };
                u64::try_from(padded.clamp(2_000, i64::try_from(max_wait).unwrap_or(600_000)))
                    .unwrap_or(10_000)
            },
        );
        let at_ms = now.saturating_add(i64::try_from(delay_ms).unwrap_or(10_000));
        let short_err: String = error.message.trim().chars().take(160).collect();
        let idempotency_key = format!("retry:{session_id}:{attempt}:{}", assistant_msg_id.as_str());
        let mission_id = self.retry_mission_id(session_id).await;
        if let Some(claim_mission) = mission_id.as_deref() {
            let claim = self
                .inner
                .config
                .store
                .claim_delivery(
                    &idempotency_key,
                    claim_mission,
                    "out",
                    Some(session_id),
                    assistant_msg_id.as_str(),
                    now,
                )
                .await;
            match claim {
                Ok(true) => {}
                Ok(false) => {
                    if let Some(existing) = self.find_live_retry_job(&jobs, session_id).await {
                        let info = RetryJobInfo::from_job(&existing).unwrap_or(RetryJobInfo {
                            attempt,
                            at_ms,
                            message: error.message.clone(),
                        });
                        let pending = PendingRetry {
                            attempt: info.attempt,
                            job_id: Some(existing.id.clone()),
                            at_ms: info.at_ms,
                            message: info.message.clone(),
                            dispatched_at: None,
                        };
                        self.inner
                            .reliability
                            .lock()
                            .expect("reliability state")
                            .retries
                            .insert(session_id.to_owned(), pending);
                        return Some(PendingRetryView {
                            session_id: session_id.to_owned(),
                            attempt: info.attempt,
                            at_ms: info.at_ms,
                            message: info.message,
                        });
                    }
                    tracing::warn!(
                        session = %session_id,
                        attempt,
                        key = %idempotency_key,
                        "retry delivery already claimed with no live job; skipping duplicate schedule"
                    );
                    return None;
                }
                Err(error) => {
                    tracing::warn!(
                        session = %session_id,
                        %error,
                        "failed to claim retry delivery key; scheduling without durable claim"
                    );
                }
            }
        }

        // At most one pending retry job per session: cancel any stale live one
        // (for example a restored job the resumed turn raced past).
        let stale_jobs = self.live_retry_jobs(&jobs, session_id).await;
        for stale_job in stale_jobs {
            if let Err(error) = jobs.cancel(&stale_job.id).await {
                tracing::warn!(
                    session = %session_id,
                    job = %stale_job.id,
                    %error,
                    "failed to cancel stale auto_retry job"
                );
            } else {
                self.persist_retry_job(&jobs, &stale_job.id).await;
            }
        }

        let model_value = match assistant_model {
            Some(model) => Some(model),
            None => self.session_model_value(session_id).await,
        };
        let metadata = retry_job_metadata(&RetryMetadataInput {
            attempt,
            session_id,
            assistant_msg_id: &assistant_msg_id,
            now,
            at_ms,
            delay_ms,
            error,
            model: model_value.as_ref(),
            idempotency_key: &idempotency_key,
            mission_id: mission_id.as_deref(),
        });
        let result = jobs
            .enqueue_with_metadata(
                AUTO_RETRY_JOB_LANE.to_owned(),
                NewJob {
                    kind: JobKind::Prompt,
                    command: String::new(),
                    cwd: PathBuf::from(directory),
                    priority: 50,
                    owner_session: Some(session_id.to_owned()),
                    notify_session_id: Some(session_id.to_owned()),
                    notify_on_finish: false,
                    prompt: Some(format!(
                        "[Auto-Retry #{attempt}/{MAX_TURN_AUTO_RETRIES}] Transient provider failure ({short_err}) recovered. Continue from your exact current state and verify before finishing."
                    )),
                    reason: Some(format!("Auto-retry #{attempt} after {short_err}")),
                    label: Some(AUTO_RETRY_LABEL.to_owned()),
                    tree_rev: None,
                    depends_on: Vec::new(),
                    hold: false,
                    schedule: Some(JobScheduleSpec {
                        delay_ms: Some(delay_ms),
                        ..JobScheduleSpec::default()
                    }),
                },
                metadata,
            )
            .await;
        let job_id = match result {
            Ok(result) => result.id,
            Err(error) => {
                tracing::warn!(
                    session = %session_id,
                    attempt,
                    %error,
                    "failed to enqueue auto_retry job"
                );
                return None;
            }
        };
        self.persist_retry_job(&jobs, &job_id).await;

        self.record_and_emit_retry(
            session_id,
            directory,
            assistant_msg_id,
            job_id,
            attempt,
            now,
            at_ms,
            error,
        )
        .await;

        Some(PendingRetryView {
            session_id: session_id.to_owned(),
            attempt,
            at_ms,
            message: error.message.clone(),
        })
    }

    /// Resolves (or lazily creates) the active mission that owns retry delivery
    /// claims for `session_id`'s root.
    async fn retry_mission_id(&self, session_id: &str) -> Option<String> {
        match self.active_mission(session_id).await {
            Ok(Some(mission)) => Some(mission.id),
            Ok(None) => match self.ensure_active_mission(session_id, None).await {
                Ok(mission) => Some(mission.id),
                Err(error) => {
                    tracing::warn!(
                        session = %session_id,
                        %error,
                        "failed to ensure mission for retry claim"
                    );
                    None
                }
            },
            Err(error) => {
                tracing::warn!(
                    session = %session_id,
                    %error,
                    "failed to resolve mission for retry claim"
                );
                None
            }
        }
    }

    async fn find_live_retry_job(
        &self,
        jobs: &escape_jobs::JobService,
        session_id: &str,
    ) -> Option<Job> {
        live_retry_jobs(jobs, session_id)
            .await
            .into_iter()
            .max_by_key(|job| RetryJobInfo::from_job(job).map_or(0, |info| info.attempt))
    }

    async fn live_retry_jobs(&self, jobs: &escape_jobs::JobService, session_id: &str) -> Vec<Job> {
        live_retry_jobs(jobs, session_id).await
    }

    /// Synchronously persists the current job snapshot so a kill -9 cannot lose
    /// the durable retry state to an asynchronous host event bridge.
    async fn persist_retry_job(&self, jobs: &escape_jobs::JobService, job_id: &str) {
        let Some(job) = jobs.job(job_id).await else {
            return;
        };
        let Ok(value) = serde_json::to_value(&job) else {
            return;
        };
        if let Err(error) = self.inner.config.store.save_job(&value).await {
            tracing::warn!(job = %job_id, %error, "failed to persist retry job snapshot");
        }
    }

    /// Rehydrates in-memory `PendingRetry` state from durable `runtime:auto_retry`
    /// jobs restored by [`escape_jobs::JobService::restore`]. Runs after `JobService`
    /// restore on boot (`recover/boot.rs`).
    ///
    /// * Non-terminal retry jobs restore `attempt`, `job_id`, `at_ms` and
    ///   `message` from job metadata (with a legacy reason-parser fallback).
    /// * Jobs whose deterministic wakeup message (`msg_{job_id}_{run}`) already
    ///   exists in the transcript or inbox are treated as consumed: the stale
    ///   restored job is cancelled and no pending state is rehydrated.
    /// * Duplicate pending retry jobs for one session keep the highest attempt
    ///   and cancel the rest.
    pub(crate) async fn restore_pending_retries(&self) {
        let Some(jobs) = self.jobs() else {
            return;
        };
        let all = jobs.jobs(None, true).await;
        let mut restored: HashMap<String, PendingRetry> = HashMap::new();
        let mut cancel_jobs: Vec<(String, String, &'static str)> = Vec::new();
        for job in &all {
            if job.kind != JobKind::Prompt || job.label.as_deref() != Some(AUTO_RETRY_LABEL) {
                continue;
            }
            let Some(session) = job
                .notify_session_id
                .clone()
                .or_else(|| job.owner_session.clone())
            else {
                continue;
            };
            if job.state.is_terminal() {
                continue;
            }
            let Some(info) = RetryJobInfo::from_job(job) else {
                tracing::warn!(
                    job = %job.id,
                    "auto_retry job has unreadable metadata/reason; skipping restore"
                );
                continue;
            };
            if self.retry_job_consumed(job, &session).await {
                cancel_jobs.push((session, job.id.clone(), "already fired before restart"));
                continue;
            }
            let candidate = PendingRetry {
                attempt: info.attempt,
                job_id: Some(job.id.clone()),
                at_ms: info.at_ms,
                message: info.message,
                dispatched_at: None,
            };
            match restored.get(&session) {
                Some(existing)
                    if existing.attempt > candidate.attempt
                        || (existing.attempt == candidate.attempt
                            && existing.at_ms <= candidate.at_ms) =>
                {
                    cancel_jobs.push((session, job.id.clone(), "duplicate pending retry"));
                }
                Some(existing) => {
                    if let Some(old_id) = existing.job_id.clone() {
                        cancel_jobs.push((session.clone(), old_id, "superseded pending retry"));
                    }
                    restored.insert(session, candidate);
                }
                None => {
                    restored.insert(session, candidate);
                }
            }
        }
        let mut cancelled_ids = HashSet::new();
        for (session, job_id, reason) in cancel_jobs {
            tracing::warn!(
                session = %session,
                job = %job_id,
                reason,
                "cancelling restored auto_retry job"
            );
            cancelled_ids.insert(job_id.clone());
            if jobs.cancel(&job_id).await.is_ok() {
                self.persist_retry_job(&jobs, &job_id).await;
            }
        }
        let active_ids: HashSet<String> = all
            .iter()
            .filter(|job| !job.state.is_terminal() && !cancelled_ids.contains(&job.id))
            .map(|job| job.id.clone())
            .collect();
        let mut state = self.inner.reliability.lock().expect("reliability state");
        state.retries.retain(|_, pending| {
            pending
                .job_id
                .as_deref()
                .is_none_or(|id| active_ids.contains(id))
        });
        for (session, pending) in restored {
            let keep_executing = state.retries.get(&session).is_some_and(|existing| {
                existing.job_id.is_none() && existing.attempt >= pending.attempt
            });
            if !keep_executing {
                state.retries.insert(session, pending);
            }
        }
    }

    async fn retry_job_consumed(&self, job: &Job, session: &str) -> bool {
        let run = job.run_count.max(1);
        let synthetic_id = format!("msg_{}_{run}", job.id);
        if matches!(
            self.inner
                .config
                .store
                .get_message(session, &synthetic_id)
                .await,
            Ok(Some(_))
        ) {
            return true;
        }
        self.inner
            .config
            .store
            .list_inbox(session)
            .await
            .is_ok_and(|items| {
                items.iter().any(|item| {
                    item.get("id").and_then(Value::as_str) == Some(synthetic_id.as_str())
                })
            })
    }
}
