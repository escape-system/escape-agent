

impl ObserverEngine {

    #[allow(clippy::too_many_lines)]
    async fn run(
        &self,
        root_id: &str,
        tree: Vec<TreeRow>,
        goal: Option<crate::goal::GoalSnapshot>,
        force: bool,
    ) -> Option<ObserverRun> {
        let cfg = self.config();
        if !cfg.enabled {
            return None;
        }
        let now = EngineNow::from_clock(self.clock.as_ref());
        let goal_changed = self.with_root(root_id, |state| {
            let current = goal.as_ref().map(|goal| (goal.status, goal.rounds));
            let changed = current != state.last_goal
                && goal.as_ref().is_some_and(|goal| !goal.status.is_terminal());
            state.last_goal = current;
            changed
        });
        if goal_changed {
            self.with_root(root_id, |state| state.pending_wake = true);
        }

        // A user stop is terminal until the root actually runs again. The
        // durable signal lives on the tree rows (`interrupted` + `user`); the
        // host flag covers the window before that row is read back.
        let root_active = tree.iter().any(|row| {
            row.sid == root_id && matches!(row.state.as_str(), "busy" | "waiting_permission")
        });
        if root_active {
            self.with_root(root_id, |state| state.user_stopped = false);
        }
        let user_stopped = self.user_stopped(root_id, &tree);
        if user_stopped {
            // Terminal for both timer ticks and manual checks: a forced check
            // must never re-raise a session the user stopped.
            return None;
        }

        let active_strips = self.registry.active(root_id);
        let busy = tree
            .iter()
            .any(|row| matches!(row.state.as_str(), "busy" | "waiting_permission"));
        // Waiting on human permission approval, scheduled transient retries, or
        // a blocked goal is healthy waiting — never a silent stall.
        let actively_executing = tree.iter().any(|row| row.state == "busy");
        let waiting_on_human_or_retry = tree
            .iter()
            .any(|row| matches!(row.state.as_str(), "waiting_permission" | "retrying"))
            || goal
                .as_ref()
                .is_some_and(|g| g.status == crate::goal::GoalStatus::Blocked);
        let stall = actively_executing
            && !waiting_on_human_or_retry
            && active_strips.is_empty()
            && self.with_root(root_id, |state| {
                state.last_activity_ms.is_some_and(|last| {
                    now.mono_ms.saturating_sub(last) >= cfg.stall_seconds * MS_PER_SECOND
                })
            });
        let overdue_ids: Vec<(String, u32)> = self.with_root(root_id, |state| {
            state
                .snoozed
                .retain(|id, _| active_strips.iter().any(|strip| &strip.tool_call_id == id));
            state
                .snooze_counts
                .retain(|id, _| active_strips.iter().any(|strip| &strip.tool_call_id == id));
            active_strips
                .iter()
                .filter(|strip| is_strip_overdue(strip, &tree, now))
                .filter(|strip| {
                    state
                        .snoozed
                        .get(&strip.tool_call_id)
                        .is_none_or(|until| *until <= now.mono_ms)
                })
                .map(|strip| (strip.tool_call_id.clone(), strip.intervene_s))
                .collect()
        });
        let overdue = !overdue_ids.is_empty();
        let pending = self.with_root(root_id, |state| {
            state.pending_wake || state.error_streak >= 3
        });

        if !force
            && !overdue
            && !stall
            && !busy
            && active_strips.is_empty()
            && goal.as_ref().is_some_and(|goal| goal.status.is_terminal())
        {
            self.with_root(root_id, |state| {
                state.pending_wake = false;
                state.error_streak = 0;
            });
            return None;
        }

        if !force && !overdue && !pending && !goal_changed && !stall {
            return None;
        }

        let gate = self.with_root(root_id, |state| {
            prune_all(state, now.mono_ms, &cfg);
            if state.escalated {
                let root_used = u32::try_from(state.repairs.len()).unwrap_or(u32::MAX);
                if root_used < cfg.max_repairs_per_10min {
                    // The repair window rolled over: escalation is a budget
                    // state, not a permanent latch.
                    state.escalated = false;
                } else {
                    // Consume the wake so an escalated root does not re-enter
                    // this branch on every tick.
                    state.pending_wake = false;
                    state.error_streak = 0;
                    return Gate::Escalated {
                        reason: "repair budget exhausted".to_owned(),
                        budget: budget_from(state, &cfg, now.mono_ms),
                    };
                }
            }
            let calls = state.calls.len();
            let rate_limited = u32::try_from(calls).unwrap_or(u32::MAX) >= cfg.max_calls_per_min
                || state
                    .last_call_ms
                    .is_some_and(|last| now.mono_ms.saturating_sub(last) < cfg.min_interval_ms);
            if rate_limited {
                let reason = if u32::try_from(calls).unwrap_or(u32::MAX) >= cfg.max_calls_per_min {
                    SkipReason::RateLimited
                } else {
                    SkipReason::Coalesced
                };
                return Gate::Skip(reason);
            }
            state.pending_wake = false;
            state.error_streak = 0;
            state.last_call_ms = Some(now.mono_ms);
            state.calls.push(now.mono_ms);
            Gate::Proceed
        });

        match gate {
            Gate::Skip(reason) => return Some(ObserverRun::Skipped { reason }),
            Gate::Escalated { reason, budget } => {
                // A timer tick against an escalated root is not an evaluation:
                // report it only to explicit checks so hosts do not log one
                // escalation row per tick.
                if !force {
                    return None;
                }
                return Some(ObserverRun::Escalated { reason, budget });
            }
            Gate::Proceed => {}
        }

        let input = self.build_input(root_id, &tree, goal.as_ref(), now);
        let prompt = input::render(&input, cfg.max_input_tokens);
        let judge_result = self.model.judge(&prompt, &cfg).await;
        // Stamp overdue snoozes AFTER `model.judge` finishes using the current
        // monotonic clock so judge latency never shortens the backoff window,
        // and apply exponential backoff (1st check: clamped 60..120s; subsequent:
        // up to 240s) so persistent long-running calls do not spam the judge.
        if !overdue_ids.is_empty() {
            let after_mono = self.clock.mono_ms().max(now.mono_ms);
            self.with_root(root_id, |state| {
                for (id, intervene_s) in &overdue_ids {
                    let count = state.snooze_counts.entry(id.clone()).or_insert(0);
                    *count = count.saturating_add(1);
                    let base = (i64::from(*intervene_s) * MS_PER_SECOND)
                        .clamp(MIN_OVERDUE_BACKOFF_MS, 120_000);
                    let backoff = if *count <= 1 {
                        base
                    } else {
                        base.saturating_mul(2).min(240_000)
                    };
                    state
                        .snoozed
                        .insert(id.clone(), after_mono.saturating_add(backoff));
                }
            });
        }
        let text = match judge_result {
            Ok(text) => text,
            Err(error) => {
                let reason = error.to_string();
                self.notify_unavailable(root_id, &reason);
                return Some(ObserverRun::Unavailable { reason });
            }
        };
        let verdict = match verdict::parse_verdict(&text, &cfg) {
            Ok(verdict) => verdict,
            Err(error) => {
                let reason = error.to_string();
                self.notify_unavailable(root_id, &reason);
                return Some(ObserverRun::Unavailable { reason });
            }
        };
        let apply_now = EngineNow::from_clock(self.clock.as_ref());
        Some(
            self.apply(root_id, &tree, goal.as_ref(), &verdict, apply_now)
                .await,
        )
    }

    /// True when the root is stopped by the user.
    ///
    /// A root `interrupted` row with `idle_reason=user` counts (not child
    /// timeouts or sibling interruptions), and the in-memory host flag is
    /// OR-ed in so a stop is honored even before the durable row is visible to
    /// this tick.
    pub(super) fn user_stopped(&self, root_id: &str, tree: &[TreeRow]) -> bool {
        let durable = tree
            .iter()
            .any(|row| row.sid == root_id && is_user_stopped_row(row));
        durable || self.with_root(root_id, |state| state.user_stopped)
    }

    /// True when `target` (or any ancestor of `target` in `tree`) is a
    /// user-stopped session (`docs/08` §5).
    pub(super) fn is_stopped_target(&self, root_id: &str, target: &str, tree: &[TreeRow]) -> bool {
        if target.is_empty() {
            return false;
        }
        let mut cursor = Some(target);
        for _ in 0..128 {
            let Some(sid) = cursor else {
                break;
            };
            if let Some(row) = tree.iter().find(|row| row.sid == sid) {
                if is_user_stopped_row(row) {
                    return true;
                }
                cursor = row.parent.as_deref();
                continue;
            }
            if sid == root_id && self.with_root(root_id, |state| state.user_stopped) {
                return true;
            }
            break;
        }
        false
    }

    pub(super) fn notify_unavailable(&self, root_id: &str, reason: &str) {
        let now = self.clock.mono_ms();
        let cfg = self.config();
        let allowed = self.with_root(root_id, |state| {
            if state
                .last_unavailable_notice_ms
                .is_some_and(|last| now.saturating_sub(last) < cfg.unavailable_notice_interval_ms)
            {
                return false;
            }
            state.last_unavailable_notice_ms = Some(now);
            true
        });
        if allowed {
            self.notifier.notify(super::ObserverNotice::Unavailable {
                root_id: root_id.to_owned(),
                reason: reason.to_owned(),
            });
        }
    }

    pub(super) fn with_root<T>(
        &self,
        root_id: &str,
        f: impl FnOnce(&mut super::state::RootState) -> T,
    ) -> T {
        let mut map = self.state.lock();
        f(map.entry(root_id.to_owned()).or_default())
    }
}

