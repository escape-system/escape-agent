

impl ObserverEngine {

    #[allow(clippy::too_many_lines)]
    fn validate_repair(
        &self,
        root_id: &str,
        tree: &[TreeRow],
        verdict: &ObserverVerdict,
        target: &str,
        now: i64,
    ) -> Result<RepairKind, String> {
        let kind = verdict
            .repair
            .as_ref()
            .and_then(|repair| repair.kind)
            .ok_or_else(|| "repair object has no kind".to_owned())?;
        if target.is_empty() {
            return Err("repair requires a target".to_owned());
        }
        if matches!(kind, RepairKind::RestartSubagent | RepairKind::Repost)
            && self.is_stopped_target(root_id, target, tree)
        {
            return Err("session stopped by the user".to_owned());
        }
        if kind == RepairKind::RestartSubagent {
            if target == root_id {
                return Err("restart_subagent cannot target the root session".to_owned());
            }
            match tree.iter().find(|row| row.sid == target) {
                Some(_) => {}
                None => {
                    return Err(format!(
                        "restart_subagent requires a known child session: {target}"
                    ));
                }
            }
        }
        match kind {
            RepairKind::RetryTool => {
                let strip =
                    self.registry
                        .strip(target)
                        .or_else(|| {
                            self.registry.recent(root_id, 32).into_iter().find(|strip| {
                                strip.session_id == target && strip.state.is_failure()
                            })
                        })
                        .ok_or_else(|| format!("unknown tool call target: {target}"))?;
                if !strip.state.is_failure() {
                    return Err("retry_tool requires a failed tool call".to_owned());
                }
                if !strip.retryable {
                    return Err("retry_tool refused: the tool call is not idempotent".to_owned());
                }
            }
            RepairKind::Notify | RepairKind::Steer => {
                // Re-check strip liveness after `model.judge`: if the target is
                // a tool call that already settled, drop cleanly instead of
                // sending a stale note or charging repair budget.
                if let Some(strip) = self.registry.strip(target)
                    && strip.tool_call_id == target
                    && strip.state != StripState::Running
                {
                    return Err(format!(
                        "[stale] {} skipped: tool call {target} already settled ({:?})",
                        kind.as_str(),
                        strip.state
                    ));
                }
                // Suppress repeated identical-stage `notify` or `steer` on the
                // same target within the current progress epoch (prevents
                // reworded LLM notes from burning 2/2 target budget).
                let budget_target = self.canonical_budget_target(root_id, target);
                let duplicate_stage = self.with_root(root_id, |state| {
                    state
                        .last_repair_kind
                        .get(&budget_target)
                        .is_some_and(|(prev, at)| {
                            *prev == kind
                                && now.saturating_sub(*at) < self.config().budget_window_ms
                        })
                });
                if duplicate_stage {
                    return Err(format!(
                        "duplicate {} suppressed for {target} in current progress epoch; wait or escalate to next ladder step",
                        kind.as_str()
                    ));
                }
            }
            RepairKind::Checkpoint | RepairKind::RestartSubagent => {}
            RepairKind::Repost => {
                if tree.iter().any(|row| {
                    row.sid == target
                        && matches!(
                            row.state.as_str(),
                            "busy" | "waiting_permission" | "retrying"
                        )
                }) {
                    return Err(format!(
                        "[stale] repost skipped: session {target} is not idle"
                    ));
                }
            }
            RepairKind::Requeue => {
                if let Some(strip) = self.registry.strip(target) {
                    if strip.tool_call_id == target && !strip.state.is_failure() {
                        return Err(format!(
                            "requeue requires a failed tool call: {target} is {:?}",
                            strip.state
                        ));
                    }
                    if !strip.retryable {
                        return Err("requeue refused: the tool call is not idempotent".to_owned());
                    }
                } else if target != root_id && !tree.iter().any(|row| row.sid == target) {
                    return Err(format!("unknown requeue target: {target}"));
                }
            }
            RepairKind::CancelTool => {
                let strip = self
                    .registry
                    .strip(target)
                    .or_else(|| {
                        self.registry
                            .active(root_id)
                            .into_iter()
                            .find(|strip| strip.session_id == target)
                    })
                    .ok_or_else(|| format!("unknown tool call target: {target}"))?;
                if strip.state != StripState::Running {
                    return Err("cancel_tool requires a running tool call".to_owned());
                }
                if strip.tool == "subagent" {
                    return Err(
                        "cancel_tool is not allowed on subagent; restart instead".to_owned()
                    );
                }
            }
            RepairKind::CompactContext => {
                let last = self.with_root(root_id, |state| state.compacts.get(target).copied());
                if last.is_some_and(|last| {
                    now.saturating_sub(last) < self.config().compact_cooldown_ms
                }) {
                    return Err("compact_context is cooling down for this target".to_owned());
                }
            }
            RepairKind::SwitchModel => {
                if self.config().escalation_model.is_none() {
                    return Err("switch_model requires observer.escalation_model".to_owned());
                }
            }
            RepairKind::RequestBudgetExtension => {
                // A budget request only makes sense for a session that is
                // currently executing work under this root. The repair
                // reservation above is the only rate limit: a grant is a
                // turn-loop decision, not a second independent budget.
                if !tree.iter().any(|row| {
                    row.sid == target && (row.state == "busy" || row.state == "waiting_permission")
                }) {
                    return Err(format!(
                        "budget extension requires a busy session: {target}"
                    ));
                }
            }
        }
        if kind.is_destructive() {
            self.validate_destructive(root_id, tree, target, kind, now)?;
        }
        Ok(kind)
    }

    /// Validate the destructive-repair ladder preconditions.
    #[allow(clippy::too_many_lines)]
    fn validate_destructive(
        &self,
        root_id: &str,
        tree: &[TreeRow],
        target: &str,
        kind: RepairKind,
        now: i64,
    ) -> Result<(), String> {
        let target_strip = self.running_strip_for_target(root_id, target);
        // (c) A parent/coordinator with active children must never be
        // cancelled or restarted; target the offending child instead.
        if matches!(kind, RepairKind::CancelTool | RepairKind::RestartSubagent) {
            let session_id = target_strip
                .as_ref()
                .map(|strip| strip.session_id.clone())
                .filter(|session| !session.is_empty())
                .or_else(|| {
                    self.registry
                        .strip(target)
                        .filter(|strip| strip.tool_call_id == target)
                        .map(|strip| strip.session_id)
                })
                .or_else(|| {
                    tree.iter()
                        .find(|row| row.sid == target)
                        .map(|row| row.sid.clone())
                })
                .unwrap_or_else(|| target.to_owned());
            if has_active_descendant(tree, &session_id) {
                return Err(format!(
                    "cannot cancel {target}: session {session_id} has active child/descendant sessions; only the offending child may be targeted"
                ));
            }
        }

        // Duplicate destructive repairs inside the budget window are suppressed
        // (idempotent per target/kind).
        let keys = self.target_keys(target);
        let duplicate = self.with_root(root_id, |state| {
            keys.iter().any(|key| {
                state
                    .destructive_attempts
                    .get(&(key.clone(), kind))
                    .is_some_and(|attempts| {
                        attempts
                            .iter()
                            .any(|at| now.saturating_sub(*at) < self.config().budget_window_ms)
                    })
            })
        });
        if duplicate {
            return Err(format!(
                "duplicate destructive repair suppressed: {} on {target}",
                kind.as_str()
            ));
        }

        // (a) No progress for a hard window strictly larger than intervene_s.
        let is_tool_target = target_strip
            .as_ref()
            .is_some_and(|strip| strip.tool_call_id == target);
        let session_target = target_strip
            .as_ref()
            .map(|strip| strip.session_id.clone())
            .or_else(|| {
                tree.iter()
                    .find(|row| row.sid == target)
                    .map(|row| row.sid.clone())
            })
            .or_else(|| self.registry.strip(target).map(|strip| strip.session_id))
            .unwrap_or_else(|| target.to_owned());
        let (silence_ms, intervene_s) = if kind == RepairKind::CancelTool || is_tool_target {
            match target_strip.as_ref() {
                Some(strip) => (strip.progress_elapsed_mono_ms(now), Some(strip.intervene_s)),
                None => (0, None),
            }
        } else {
            let intervene_s = target_strip.as_ref().map(|strip| strip.intervene_s);
            let progress_at = self.with_root(root_id, |state| {
                state
                    .progress_ms
                    .get(&session_target)
                    .copied()
                    .or_else(|| state.progress_ms.get(target).copied())
            });
            let silence = if let Some(at) = progress_at {
                now.saturating_sub(at).max(0)
            } else if let Some(strip) = target_strip.as_ref() {
                strip.progress_elapsed_mono_ms(now)
            } else {
                0
            };
            (silence, intervene_s)
        };
        let cfg = self.config();
        let hard_ms = cfg.hard_no_progress_ms(intervene_s);
        // `compact_context` is useful precisely while an active session nears
        // its context limit; requiring 120 s of silence defeats it.
        if kind != RepairKind::CompactContext && silence_ms < hard_ms {
            return Err(format!(
                "destructive repair {} rejected: target {target} progressed within the hard no-progress window ({silence_ms} ms < {hard_ms} ms)",
                kind.as_str()
            ));
        }

        // (b) A non-destructive ladder attempt must be recorded for the same
        // target/epoch, unless an explicitly configured hard deadline expired.
        // `compact_context` is exempt so active high-pressure sessions can
        // compact without wasting a fake prior `notify`.
        let deadline_expired = cfg
            .hard_deadline_ms()
            .is_some_and(|deadline| silence_ms >= deadline);
        let has_attempt = self.with_root(root_id, |state| {
            keys.iter().any(|key| {
                state.ladder_attempts.get(key).is_some_and(|attempts| {
                    attempts
                        .iter()
                        .any(|at| now.saturating_sub(*at) < cfg.budget_window_ms)
                })
            })
        });
        if kind != RepairKind::CompactContext && !deadline_expired && !has_attempt {
            return Err(format!(
                "destructive repair {} rejected: requires a prior non-destructive attempt (notify/steer/requeue/checkpoint) for {target} or an expired hard deadline",
                kind.as_str()
            ));
        }
        Ok(())
    }
}

