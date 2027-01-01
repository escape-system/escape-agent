
fn merge_notifications(
    state: &State,
    sources: &[&Job],
    first: &Job,
) -> (Vec<String>, HashSet<String>, bool, Option<String>) {
    let mut interested = Vec::new();
    let mut all_sessions = Vec::new();
    let mut suppressed_sessions = HashSet::new();
    for j in sources {
        let src_suppressed = state.jobs.get(&j.id).map(|e| &e.suppressed_sessions);
        for sid in j
            .subscribers
            .iter()
            .chain(j.notify_session_id.iter())
            .chain(j.owner_session.iter())
        {
            if !all_sessions.contains(sid) {
                all_sessions.push(sid.clone());
            }
            let src_muted =
                !j.notify_on_finish || src_suppressed.is_some_and(|set| set.contains(sid));
            if !src_muted && !interested.contains(sid) {
                interested.push(sid.clone());
            }
        }
        if let Some(set) = src_suppressed {
            suppressed_sessions.extend(set.iter().cloned());
        }
    }
    for sid in all_sessions {
        if !interested.contains(&sid) {
            suppressed_sessions.insert(sid);
        }
    }
    for sid in &interested {
        suppressed_sessions.remove(sid);
    }
    let notify_on_finish = !interested.is_empty();
    let notify_session_id = if notify_on_finish {
        sources
            .iter()
            .filter(|j| j.notify_on_finish)
            .find_map(|j| {
                j.notify_session_id
                    .as_ref()
                    .filter(|sid| interested.contains(*sid))
                    .cloned()
            })
            .or_else(|| interested.first().cloned())
    } else {
        first.notify_session_id.clone()
    };
    (
        interested,
        suppressed_sessions,
        notify_on_finish,
        notify_session_id,
    )
}

fn finalize_split_parent(
    state: &mut State,
    parent_id: &str,
    child_ids: &[String],
    reason: Option<String>,
    now: i64,
) -> (Job, Vec<Job>) {
    let p_entry = state.jobs.get_mut(parent_id).expect("parent exists");
    p_entry.job.state = JobState::Cancelled;
    p_entry.job.notify_on_finish = false;
    p_entry.job.finished_ms = Some(now);
    p_entry.job.reason =
        reason.or_else(|| Some(format!("Split into {} child jobs", child_ids.len())));
    p_entry.job.metadata = Some(json!({ "splitInto": child_ids }));
    let p_snap = p_entry.job.clone();
    p_entry.sender.send_replace(p_snap.clone());
    let retargeted = retarget_waiting_dependents(
        state,
        std::slice::from_ref(&parent_id.to_owned()),
        child_ids,
    );
    (p_snap, retargeted)
}

fn merge_creates_cycle(state: &State, source_set: &HashSet<&str>, initial_deps: &[String]) -> bool {
    let mut visited = HashSet::new();
    let mut stack: Vec<&str> = initial_deps.iter().map(String::as_str).collect();
    while let Some(id) = stack.pop() {
        if source_set.contains(id) {
            return true;
        }
        if !visited.insert(id) {
            continue;
        }
        if let Some(entry) = state.jobs.get(id) {
            for dep in &entry.job.depends_on {
                stack.push(dep.as_str());
            }
            if let JobState::WaitingDep { depends_on } = &entry.job.state {
                for dep in depends_on {
                    stack.push(dep.as_str());
                }
            }
        }
    }
    false
}

fn retarget_waiting_dependents(
    state: &mut State,
    old_ids: &[String],
    replacements: &[String],
) -> Vec<Job> {
    let mut updated = Vec::new();
    for entry in state.jobs.values_mut() {
        let state_has_dep = matches!(
            &entry.job.state,
            JobState::WaitingDep { depends_on }
                if depends_on.iter().any(|d| old_ids.contains(d))
        );
        let list_has_dep = matches!(
            entry.job.state,
            JobState::WaitingDep { .. } | JobState::Held
        ) && entry.job.depends_on.iter().any(|d| old_ids.contains(d));
        if !(state_has_dep || list_has_dep) || replacements.iter().any(|rep| rep == &entry.job.id) {
            continue;
        }
        if let JobState::WaitingDep { depends_on } = &mut entry.job.state {
            *depends_on = replace_dep_ids(depends_on, old_ids, replacements);
        }
        entry.job.depends_on = replace_dep_ids(&entry.job.depends_on, old_ids, replacements);
        let snap = entry.job.clone();
        entry.sender.send_replace(snap.clone());
        updated.push(snap);
    }
    updated
}

fn replace_dep_ids(list: &[String], old_ids: &[String], replacements: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for id in list {
        if old_ids.iter().any(|old| old == id) {
            out.extend(replacements.iter().cloned());
        } else {
            out.push(id.clone());
        }
    }
    dedupe_ids(&out)
}

fn mark_sources_merged(
    state: &mut State,
    source_ids: &[String],
    target_id: &str,
    now: i64,
) -> Vec<Job> {
    let mut out = Vec::with_capacity(source_ids.len());
    for id in source_ids {
        if let Some(entry) = state.jobs.get_mut(id) {
            entry.job.state = JobState::Merged {
                target_id: target_id.to_owned(),
            };
            entry.job.merged_into = Some(target_id.to_owned());
            entry.job.notify_on_finish = false;
            entry.job.finished_ms = Some(now);
            let snap = entry.job.clone();
            entry.sender.send_replace(snap.clone());
            out.push(snap);
        }
    }
    out
}

fn validate_split_source(parent: &Job) -> Result<(), JobError> {
    if parent.kind != JobKind::Command {
        return Err(JobError::SplitInvalid(format!(
            "job `{}` is not a command job",
            parent.id
        )));
    }
    if !matches!(
        parent.state,
        JobState::Queued
            | JobState::Held
            | JobState::Scheduled { .. }
            | JobState::WaitingDep { .. }
    ) {
        return Err(JobError::SplitInvalid(format!(
            "job `{}` in state `{}` cannot be split",
            parent.id,
            parent.state.label()
        )));
    }
    Ok(())
}
