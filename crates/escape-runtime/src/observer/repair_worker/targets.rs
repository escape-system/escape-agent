use escape_store::{MessageQuery, Order, SessionQuery};
use serde_json::Value;

use crate::runtime::{Runtime, RuntimeError};

/// A repair target resolved to the owning session and optional tool call.
#[derive(Debug, Clone)]
pub(super) struct ResolvedTarget {
    pub(super) session_id: String,
    pub(super) root_id: String,
    pub(super) call_id: Option<String>,
    pub(super) keys: Vec<String>,
}

impl ResolvedTarget {
    fn new(
        target: &str,
        session_id: String,
        root_id: String,
        call_id: Option<String>,
        extra_keys: &[String],
    ) -> Self {
        let keys = Runtime::ladder_keys(target, &session_id, call_id.as_deref(), extra_keys);
        Self {
            session_id,
            root_id,
            call_id,
            keys,
        }
    }
}

/// A failed tool call found in a durable assistant transcript row.
#[derive(Debug, Clone)]
pub(super) struct FailedToolCall {
    pub(super) call_id: String,
    pub(super) tool: String,
    pub(super) session_id: String,
}

impl Runtime {
    /// Keys used for ladder attempts and duplicate destructive suppression.
    pub(super) fn ladder_keys(
        target: &str,
        session_id: &str,
        call_id: Option<&str>,
        extra: &[String],
    ) -> Vec<String> {
        let mut keys = vec![target.to_owned()];
        for candidate in [Some(session_id), call_id] {
            if let Some(value) = candidate
                && !value.is_empty()
                && !keys.iter().any(|existing| existing == value)
            {
                keys.push(value.to_owned());
            }
        }
        for value in extra {
            if !value.is_empty() && !keys.iter().any(|existing| existing == value) {
                keys.push(value.clone());
            }
        }
        keys
    }

    /// Resolve a verdict target (session id, tool-call id, or job id) to its
    /// owning session and root.
    pub(super) async fn resolve_repair_target(
        &self,
        target: &str,
    ) -> Result<Option<ResolvedTarget>, RuntimeError> {
        if target.is_empty() {
            return Ok(None);
        }
        if self.inner.config.store.get_session(target).await?.is_some() {
            let root = self.session_root(target).await?;
            return Ok(Some(ResolvedTarget::new(
                target,
                target.to_owned(),
                root,
                None,
                &[],
            )));
        }
        if let Some(engine) = self.observer()
            && let Some(strip) = engine.registry().strip(target)
            && !strip.session_id.is_empty()
        {
            let root = if strip.root_id.is_empty() {
                self.session_root(&strip.session_id).await?
            } else {
                strip.root_id.clone()
            };
            let call_id = if strip.tool_call_id.is_empty() {
                None
            } else {
                Some(strip.tool_call_id.clone())
            };
            return Ok(Some(ResolvedTarget::new(
                target,
                strip.session_id.clone(),
                root,
                call_id,
                &[],
            )));
        }
        if let Some(jobs) = self.jobs()
            && let Some(job) = jobs.job(target).await
            && let Some(session) = job.owner_session.or(job.notify_session_id)
        {
            let root = self.session_root(&session).await?;
            return Ok(Some(ResolvedTarget::new(target, session, root, None, &[])));
        }
        Ok(None)
    }

    /// Find the newest failed tool call in one session (optionally matching a
    /// specific tool-call id).
    pub(super) async fn failed_tool_in_session(
        &self,
        session: &str,
        call_id: Option<&str>,
    ) -> Result<Option<FailedToolCall>, RuntimeError> {
        let page = self
            .inner
            .config
            .store
            .list_messages(MessageQuery {
                session_id: session.to_owned(),
                limit: 100,
                order: Order::Desc,
                cursor: None,
                kind: Some("assistant".to_owned()),
            })
            .await?;
        for message in page.items {
            let Some(content) = message.get("content").and_then(Value::as_array) else {
                continue;
            };
            for part in content.iter().rev() {
                if part.get("type").and_then(Value::as_str) != Some("tool") {
                    continue;
                }
                if part.pointer("/state/status").and_then(Value::as_str) != Some("error") {
                    continue;
                }
                let id = part.get("id").and_then(Value::as_str).unwrap_or_default();
                let tool = part.get("name").and_then(Value::as_str).unwrap_or_default();
                if id.is_empty() || tool.is_empty() {
                    continue;
                }
                if call_id.is_some_and(|wanted| wanted != id) {
                    continue;
                }
                return Ok(Some(FailedToolCall {
                    call_id: id.to_owned(),
                    tool: tool.to_owned(),
                    session_id: session.to_owned(),
                }));
            }
        }
        Ok(None)
    }

    /// Search recent sessions for a failed tool call matching `call_id`.
    pub(super) async fn find_failed_tool_call(
        &self,
        session: Option<&str>,
        call_id: Option<&str>,
    ) -> Result<Option<FailedToolCall>, RuntimeError> {
        if let Some(session) = session
            && let Some(found) = self.failed_tool_in_session(session, call_id).await?
        {
            return Ok(Some(found));
        }
        if call_id.is_none() {
            return Ok(None);
        }
        let page = self
            .inner
            .config
            .store
            .list_sessions(SessionQuery {
                limit: 50,
                order: Order::Desc,
                cursor: None,
                ..SessionQuery::default()
            })
            .await?;
        for item in page.items {
            let Some(id) = item.get("id").and_then(Value::as_str) else {
                continue;
            };
            if let Some(found) = self.failed_tool_in_session(id, call_id).await? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
}
