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

    /// Cancel the single running non-`subagent` tool call resolved for `target`
    /// (matching [`Self::resolve_tool_cancel_target`]). When `target` is a
    /// `session_id` with multiple parallel tool calls, only the single
    /// deterministically resolved call is cancelled rather than wiping every
    /// sibling tool in that session.
    pub(crate) fn cancel_tool_call(&self, target: &str) -> usize {
        let Some((call_id, _)) = self.resolve_tool_cancel_target(target) else {
            return 0;
        };
        let token = self
            .inner
            .tool_cancels
            .lock()
            .expect("tool cancels")
            .get(&call_id)
            .filter(|entry| entry.tool != "subagent")
            .map(|entry| entry.token.clone());
        match token {
            Some(token) => {
                token.cancel();
                1
            }
            None => 0,
        }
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

    pub(crate) fn enter_question_wait(&self, session_id: &str, request_id: &str) {
        self.inner
            .pending_questions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .entry(session_id.to_owned())
            .or_default()
            .insert(request_id.to_owned());
    }

    pub(crate) fn leave_question_wait(&self, session_id: &str, request_id: &str) {
        let mut map = self
            .inner
            .pending_questions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(set) = map.get_mut(session_id) {
            set.remove(request_id);
            if set.is_empty() {
                map.remove(session_id);
            }
        }
    }

    pub(crate) fn clear_question_waits(&self, session_id: &str) {
        self.inner
            .pending_questions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(session_id);
    }

    pub(crate) fn is_waiting_question(&self, session_id: &str) -> bool {
        self.inner
            .pending_questions
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(session_id)
            .is_some_and(|set| !set.is_empty())
    }

    pub(crate) fn is_waiting_user_input(&self, session_id: &str) -> bool {
        self.is_waiting_permission(session_id) || self.is_waiting_question(session_id)
    }
}
