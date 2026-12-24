use serde_json::Value;

use crate::runtime::{Runtime, RuntimeError};

impl Runtime {
    /// Recent-context budget preserved across a compaction (`compaction.keep.tokens`).
    pub(super) fn compaction_keep_tokens(&self) -> u64 {
        self.compaction_config().keep_tokens
    }

    /// `compaction` settings from the merged config document.
    ///
    /// `auto` is honored by the turn loop; the default is `false`, so
    /// threshold compaction runs only when the document opts in.
    pub(in crate::turn) fn compaction_config(&self) -> crate::compaction::CompactionConfig {
        crate::compaction::CompactionConfig::from_merged(&self.inner.config.config.merged())
    }

    /// The compacting session plus idle non-peer descendant sessions.
    ///
    /// Active, retrying, waiting-permission, and peer sessions keep their own
    /// live temporary context boxes intact so a parent compaction never wipes
    /// scratch state out from under concurrent work.
    pub(super) async fn compaction_owner_sessions(&self, session: &str) -> Vec<String> {
        let mut owners = vec![session.to_owned()];
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut queue = std::collections::VecDeque::new();
        seen.insert(session.to_owned());
        queue.push_back(session.to_owned());
        while let Some(parent) = queue.pop_front() {
            let children = match self.inner.config.store.children(&parent).await {
                Ok(children) => children,
                Err(error) => {
                    tracing::warn!(
                        session = %session,
                        parent = %parent,
                        error = %error,
                        "could not list child sessions while scoping box expiry"
                    );
                    continue;
                }
            };
            for child in children {
                if !seen.insert(child.id.clone()) {
                    continue;
                }
                if self.is_actor_running(&child.id)
                    || self.is_waiting_permission(&child.id)
                    || self.has_pending_retry(&child.id).await
                {
                    continue;
                }
                queue.push_back(child.id.clone());
                owners.push(child.id);
            }
        }
        owners
    }

    /// Oldest stored message to keep verbatim after a compaction.
    ///
    /// The summary replaces older history; the tail keeps the active turn (or
    /// the most recent `keep_tokens` budget) so the next request does not lose
    /// the prompt that triggered compaction. `None` means "summary only".
    pub(super) async fn compaction_keep_id(
        &self,
        session: &str,
        keep_tokens: u64,
    ) -> Result<Option<String>, RuntimeError> {
        if keep_tokens == 0 {
            return Ok(None);
        }
        let messages = self.list_all_messages(session).await?;
        let boundary = messages.iter().rposition(|message| {
            message.get("type").and_then(Value::as_str) == Some("compaction")
                && message.get("status").and_then(Value::as_str) == Some("completed")
                && message
                    .get("summary")
                    .and_then(Value::as_str)
                    .is_some_and(|summary| !summary.trim().is_empty())
        });
        let start = boundary.map_or(0, |index| index + 1);
        let candidates: Vec<&Value> = messages[start..]
            .iter()
            .filter(|message| {
                let is_undelivered_or_cancelled = message.get("metadata").is_some_and(|meta| {
                    meta.get("delivered").and_then(Value::as_bool) == Some(false)
                        || meta.get("cancelled").and_then(Value::as_bool) == Some(true)
                });
                !is_undelivered_or_cancelled
                    && matches!(
                        message.get("type").and_then(Value::as_str),
                        Some(
                            "user"
                                | "synthetic"
                                | "system"
                                | "skill"
                                | "peer"
                                | "observer"
                                | "assistant"
                        )
                    )
            })
            .collect();
        if candidates.is_empty() {
            return Ok(None);
        }
        let costs: Vec<u64> = candidates
            .iter()
            .map(|message| {
                let converted = crate::prompt::messages_from_store(std::slice::from_ref(*message));
                escape_llm::estimate_messages_tokens(&converted)
            })
            .collect();
        let total: u64 = costs.iter().sum();
        let mut keep_start = candidates.len();
        if total <= keep_tokens {
            // Keep the active turn: the last user/peer message and everything
            // after it. Keeping the entire small history would duplicate the
            // summary without reducing the prompt.
            keep_start = candidates
                .iter()
                .rposition(|message| {
                    matches!(
                        message.get("type").and_then(Value::as_str),
                        Some("user" | "synthetic" | "peer" | "observer")
                    )
                })
                .unwrap_or(candidates.len().saturating_sub(1));
        } else {
            let mut accumulated = 0_u64;
            for index in (0..candidates.len()).rev() {
                let next = accumulated.saturating_add(costs[index]);
                if next > keep_tokens {
                    // Only a fresh user/peer/synthetic/observer prompt at the very end of
                    // the transcript may exceed `keep_tokens` on its own; an
                    // oversized assistant/tool message must be summarized rather
                    // than replayed verbatim into the post-compaction context.
                    let is_trigger_prompt = accumulated == 0
                        && matches!(
                            candidates[index].get("type").and_then(Value::as_str),
                            Some("user" | "synthetic" | "peer" | "observer")
                        );
                    if !is_trigger_prompt {
                        break;
                    }
                }
                accumulated = next;
                keep_start = index;
                if accumulated >= keep_tokens {
                    break;
                }
            }
        }
        Ok(candidates
            .get(keep_start)
            .and_then(|message| message.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned))
    }
}
