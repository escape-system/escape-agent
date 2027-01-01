

impl Runtime {

    /// Replay a captured [`RuntimeUpdateSnapshot`] after the new server passes
    /// its health gate. Safe to invoke once per `update_id` (inbox message IDs
    /// are deterministic).
    #[allow(clippy::too_many_lines)]
    pub async fn resume_from_update_snapshot(
        &self,
        ctx: &UpdateResumeContext<'_>,
        snapshot: &RuntimeUpdateSnapshot,
    ) -> Result<UpdateResumeSummary, RuntimeError> {
        let update_id = ctx.update_id;
        let from_version = ctx.from_version;
        let to_version = ctx.to_version;
        let downtime_ms = ctx.downtime_ms;
        let restored_permissions = ctx.restored_permissions;
        let rolled_back = ctx.rolled_back;
        let rollback_reason = ctx.rollback_reason;
        let mut summary = UpdateResumeSummary::default();
        let mut non_idempotent_by_session: std::collections::HashMap<
            String,
            Vec<&UpdateJobSnapshot>,
        > = std::collections::HashMap::new();

        if let Some(jobs) = self.jobs() {
            for job in &snapshot.interrupted_jobs {
                if job.idempotent {
                    let owner = job
                        .owner_session
                        .clone()
                        .or_else(|| job.subscribers.first().cloned());
                    let notify_sid = job.notify_session_id.clone().or_else(|| owner.clone());
                    let extra_subs: Vec<String> = job
                        .subscribers
                        .iter()
                        .filter(|sub| {
                            owner.as_deref() != Some(sub.as_str())
                                && notify_sid.as_deref() != Some(sub.as_str())
                        })
                        .cloned()
                        .collect();
                    let coalesce_rev = (!extra_subs.is_empty())
                        .then(|| format!("update_resume:{update_id}:{}", job.id));
                    let res = jobs
                        .enqueue_detailed(
                            job.lane.clone(),
                            NewJob {
                                kind: JobKind::Command,
                                command: job.command.clone(),
                                cwd: PathBuf::from(&job.cwd),
                                priority: 50,
                                owner_session: owner,
                                notify_session_id: notify_sid,
                                notify_on_finish: job.notify_on_finish,
                                prompt: None,
                                reason: Some(format!("Re-queued after self-update {update_id}")),
                                label: job.label.clone(),
                                tree_rev: coalesce_rev.clone(),
                                depends_on: job.depends_on.clone(),
                                hold: false,
                                schedule: if extra_subs.is_empty() {
                                    Some(JobScheduleSpec::default())
                                } else {
                                    None
                                },
                            },
                        )
                        .await;
                    match res {
                        Ok(enqueued) => {
                            if let Some(rev) = coalesce_rev {
                                for sub in extra_subs {
                                    let active = jobs.job(&enqueued.id).await.is_some_and(|j| {
                                        matches!(j.state, JobState::Queued | JobState::Running)
                                    });
                                    if !active {
                                        tracing::warn!(
                                            job = %enqueued.id,
                                            subscriber = %sub,
                                            "re-queued job settled before restoring subscriber"
                                        );
                                        continue;
                                    }
                                    match jobs
                                        .enqueue_detailed(
                                            job.lane.clone(),
                                            NewJob {
                                                kind: JobKind::Command,
                                                command: job.command.clone(),
                                                cwd: PathBuf::from(&job.cwd),
                                                priority: 50,
                                                owner_session: Some(sub.clone()),
                                                notify_session_id: Some(sub.clone()),
                                                notify_on_finish: job.notify_on_finish,
                                                prompt: None,
                                                reason: Some(format!(
                                                    "Re-subscribe after self-update {update_id}"
                                                )),
                                                label: job.label.clone(),
                                                tree_rev: Some(rev.clone()),
                                                depends_on: Vec::new(),
                                                hold: false,
                                                schedule: None,
                                            },
                                        )
                                        .await
                                    {
                                        Ok(sub_res) if !sub_res.subscribed => {
                                            let _ = jobs.cancel(&sub_res.id).await;
                                            tracing::warn!(
                                                job = %enqueued.id,
                                                cancelled_dup = %sub_res.id,
                                                subscriber = %sub,
                                                "cancelled duplicate job created while restoring subscriber"
                                            );
                                        }
                                        Ok(_) => {}
                                        Err(error) => {
                                            tracing::warn!(
                                                job = %enqueued.id,
                                                subscriber = %sub,
                                                %error,
                                                "failed to restore subscriber on re-queued job"
                                            );
                                        }
                                    }
                                }
                            }
                            summary.requeued_jobs += 1;
                            continue;
                        }
                        Err(error) => {
                            tracing::warn!(
                                update_id = %update_id,
                                job = %job.id,
                                %error,
                                "failed to re-queue idempotent job after update; surfacing to session"
                            );
                        }
                    }
                }
                summary.surfaced_jobs += 1;
                if let Some(owner) = job
                    .notify_session_id
                    .as_deref()
                    .or(job.owner_session.as_deref())
                {
                    non_idempotent_by_session
                        .entry(owner.to_owned())
                        .or_default()
                        .push(job);
                }
            }
        }

        // Release admission pause before waking resumed sessions.
        self.resume_admission_after_update();

        let store = &self.inner.config.store;
        for sess in &snapshot.sessions {
            // Skip waking a session solely blocked on an unanswered human permission prompt:
            // the prompt itself was restored onto `PermissionBroker`.
            if sess.waiting_permission {
                continue;
            }
            if store.get_session(&sess.session_id).await?.is_none() {
                continue;
            }
            let msg_id = format!("msg_upd_resume_{update_id}_{}", sess.session_id);
            if store
                .get_message(&sess.session_id, &msg_id)
                .await?
                .is_some()
            {
                continue;
            }
            let already_in_inbox = store
                .list_inbox(&sess.session_id)
                .await?
                .iter()
                .any(|item| item.get("id").and_then(Value::as_str) == Some(msg_id.as_str()));
            if already_in_inbox {
                continue;
            }
            let mut body = String::new();
            if rolled_back {
                let reason = rollback_reason.unwrap_or("health gate failed");
                let _ = writeln!(
                    body,
                    "<update-rolled-back id=\"{update_id}\" attempted=\"{to_version}\" restored=\"{from_version}\" reason=\"{reason}\" downtime_ms=\"{downtime_ms}\">"
                );
                body.push_str(
                    "Self-update failed its health gate and rolled back cleanly to the previous version. Continue immediately from where you left off without redoing completed work.\n",
                );
            } else {
                let _ = writeln!(
                    body,
                    "<update-resume id=\"{update_id}\" from=\"{from_version}\" to=\"{to_version}\" downtime_ms=\"{downtime_ms}\">"
                );
                body.push_str(
                    "Server updated cleanly and resumed exact prior state. Continue immediately from where you left off without redoing completed work.\n",
                );
            }
            if let Some(step) = sess.step {
                let _ = writeln!(body, "Previous step: {step}");
            }
            if !sess.open_tool_calls.is_empty() {
                let _ = writeln!(
                    body,
                    "In-flight tool calls at restart: {}",
                    sess.open_tool_calls.join(", ")
                );
            }
            if restored_permissions > 0 {
                let _ = writeln!(
                    body,
                    "Restored pending permission prompts awaiting human reply: {restored_permissions}"
                );
            }
            if let Some(jobs) = non_idempotent_by_session.remove(&sess.session_id) {
                body.push_str(
                    "Non-idempotent running shell jobs interrupted by update (NOT auto-re-run; inspect state before retrying):\n",
                );
                for job in jobs {
                    let _ = writeln!(
                        body,
                        "- `{}` in `{}` (id `{}`)",
                        job.command, job.cwd, job.id
                    );
                }
            }
            body.push_str(if rolled_back {
                "</update-rolled-back>"
            } else {
                "</update-resume>"
            });

            let item = NewInbox {
                id: MessageId::from_wire(msg_id).into_inner(),
                session_id: sess.session_id.clone(),
                kind: "synthetic".to_owned(),
                payload: json!({
                    "text": body,
                    "metadata": {
                        "source": "update_resume",
                        "updateID": update_id,
                        "fromVersion": from_version,
                        "toVersion": to_version,
                        "rolledBack": rolled_back,
                    }
                }),
                delivery: Delivery::Steer,
            };
            match self.enqueue_and_emit(item).await {
                Ok(_) => {
                    summary.resumed_sessions += 1;
                    if let Err(error) = self.notify(&sess.session_id).await {
                        tracing::warn!(
                            session = %sess.session_id,
                            update_id = %update_id,
                            %error,
                            "failed to wake session after enqueueing update resume"
                        );
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        session = %sess.session_id,
                        update_id = %update_id,
                        %error,
                        "failed to enqueue update resume prompt"
                    );
                }
            }
        }
        self.wake_pending_sessions().await;
        Ok(summary)
    }
}

