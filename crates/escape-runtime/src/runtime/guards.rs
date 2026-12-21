use super::{PermissionWaitGuard, Runtime, ToolCancelEntry, ToolCancelGuard};

impl Runtime {
    pub(crate) fn register_tool_cancel(
        &self,
        call_id: &str,
        session_id: &str,
        tool: &str,
        token: tokio_util::sync::CancellationToken,
    ) -> ToolCancelGuard {
        self.inner
            .tool_cancels
            .lock()
            .expect("tool cancels")
            .insert(
                call_id.to_owned(),
                ToolCancelEntry {
                    call_id: call_id.to_owned(),
                    session_id: session_id.to_owned(),
                    tool: tool.to_owned(),
                    token,
                },
            );
        ToolCancelGuard {
            runtime: self.clone(),
            call_id: call_id.to_owned(),
        }
    }

    /// Cancel running tool call(s) matching `target` (either a `tool_call_id`
    /// or a `session_id` with a running non-`subagent` tool call).
    pub(crate) fn cancel_tool_call(&self, target: &str) -> usize {
        let tokens: Vec<tokio_util::sync::CancellationToken> = self
            .inner
            .tool_cancels
            .lock()
            .expect("tool cancels")
            .values()
            .filter(|entry| {
                entry.tool != "subagent" && (entry.call_id == target || entry.session_id == target)
            })
            .map(|entry| entry.token.clone())
            .collect();
        let count = tokens.len();
        for token in tokens {
            token.cancel();
        }
        count
    }

    /// Resolve the running non-`subagent` tool call a cancel would hit without
    /// cancelling it: `(call_id, session_id)` chosen deterministically.
    pub(crate) fn resolve_tool_cancel_target(&self, target: &str) -> Option<(String, String)> {
        let mut matched: Vec<(String, String)> = self
            .inner
            .tool_cancels
            .lock()
            .expect("tool cancels")
            .values()
            .filter(|entry| {
                entry.tool != "subagent" && (entry.call_id == target || entry.session_id == target)
            })
            .map(|entry| (entry.call_id.clone(), entry.session_id.clone()))
            .collect();
        matched.sort();
        matched.into_iter().next()
    }

    pub(crate) fn enter_permission_wait(&self, session_id: &str) -> PermissionWaitGuard {
        *self
            .inner
            .pending_permissions
            .lock()
            .expect("pending permissions")
            .entry(session_id.to_owned())
            .or_insert(0) += 1;
        PermissionWaitGuard {
            runtime: self.clone(),
            session_id: session_id.to_owned(),
        }
    }

    pub(crate) fn is_waiting_permission(&self, session_id: &str) -> bool {
        let local = self
            .inner
            .pending_permissions
            .lock()
            .expect("pending permissions")
            .get(session_id)
            .copied()
            .unwrap_or(0)
            > 0;
        local
            || self
                .inner
                .config
                .permissions
                .is_waiting_permission(session_id)
    }
}
