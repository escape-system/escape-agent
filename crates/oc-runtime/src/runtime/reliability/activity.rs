use std::collections::{BTreeSet, HashSet};

use serde_json::Value;

use super::{PendingRetryView, TreeRuntimeSnapshot};
use crate::Runtime;

impl Runtime {
    /// Returns true if any peer coordinator, child session, active watcher,
    /// permission prompt, or scheduled retry in the session's tree is active.
    pub async fn is_tree_busy(&self, session_id: &str) -> bool {
        let root_id = self.session_root_id(session_id).await;
        !self
            .tree_runtime_snapshot(&root_id)
            .await
            .busy_sessions
            .is_empty()
    }

    /// Returns whether another session in `root_id`'s tree besides `session_id`
    /// is currently running (actors or subagent watchers).
    pub(crate) async fn has_active_tree_delegates(&self, session_id: &str) -> bool {
        let root_id = self.session_root_id(session_id).await;
        let tree_ids = self.collect_tree_session_ids(&root_id).await;
        let running_watcher = {
            let sub = self.inner.subagents.lock().expect("subagent state");
            sub.active_watchers.keys().any(|(parent, child)| {
                parent == session_id || child != session_id && tree_ids.contains(child)
            })
        };
        if running_watcher {
            return true;
        }
        tree_ids
            .iter()
            .any(|id| id != session_id && self.is_actor_running(id))
    }

    /// Live runtime activity summary for `root_id` and its entire session tree.
    pub async fn tree_runtime_snapshot(&self, root_id: &str) -> TreeRuntimeSnapshot {
        let tree_ids = self.collect_tree_session_ids(root_id).await;
        let tree_set: HashSet<String> = tree_ids.iter().cloned().collect();
        let mut busy_set: BTreeSet<String> = BTreeSet::new();

        for id in &tree_ids {
            if self.is_actor_running(id) {
                busy_set.insert(id.clone());
            }
        }

        let mut retries = Vec::new();
        let mut stale_retry_sessions = Vec::new();
        {
            let candidates: Vec<(String, u32, Option<String>, i64, String)> = {
                let state = self.inner.reliability.lock().expect("reliability state");
                tree_ids
                    .iter()
                    .filter_map(|id| {
                        state.retries.get(id).and_then(|pending| {
                            pending.job_id.as_ref().map(|jid| {
                                (
                                    id.clone(),
                                    pending.attempt,
                                    Some(jid.clone()),
                                    pending.at_ms,
                                    pending.message.clone(),
                                )
                            })
                        })
                    })
                    .collect()
            };
            for (id, attempt, job_id, at_ms, message) in candidates {
                let mut still_waiting = true;
                if let (Some(jobs), Some(jid)) = (self.jobs(), job_id.as_deref())
                    && let Some(job) = jobs.job(jid).await
                    && job.state.is_terminal()
                {
                    still_waiting = false;
                }
                if still_waiting {
                    busy_set.insert(id.clone());
                    retries.push(PendingRetryView {
                        session_id: id,
                        attempt,
                        at_ms,
                        message,
                    });
                } else {
                    stale_retry_sessions.push(id);
                }
            }
        }
        if !stale_retry_sessions.is_empty() {
            let mut state = self.inner.reliability.lock().expect("reliability state");
            for id in stale_retry_sessions {
                state.retries.remove(&id);
            }
        }

        let waiting_perms = {
            let perms = self
                .inner
                .pending_permissions
                .lock()
                .expect("pending permissions");
            tree_ids
                .iter()
                .any(|id| perms.get(id).copied().unwrap_or(0) > 0)
        };
        let goal_blocked = self
            .inner
            .config
            .store
            .get_goal(root_id)
            .await
            .ok()
            .flatten()
            .is_some_and(|g| g.get("status").and_then(Value::as_str) == Some("blocked"));

        let (jobs, _) = self.collect_tree_goal_linkage(root_id).await;
        let _ = tree_set;

        TreeRuntimeSnapshot {
            busy_sessions: busy_set.into_iter().collect(),
            waiting_user: waiting_perms || goal_blocked,
            retries,
            jobs,
        }
    }
}
