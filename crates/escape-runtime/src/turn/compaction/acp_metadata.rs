use escape_store::SessionPatch;
use serde_json::Value;

use crate::runtime::Runtime;

impl Runtime {
    /// Clears any upstream external harness session metadata (`acpSessionID`
    /// and `acpPolicySignature`) after a successful summary, returning the
    /// prior metadata when it was actually patched so the caller can restore
    /// it if the completed compaction row commit fails.
    ///
    /// Best-effort: a session read miss is ignored and a patch error is logged
    /// without failing the compaction; both return `None`. A session whose
    /// metadata already lacks both keys is left untouched.
    ///
    /// Callers must invoke this before committing the completed compaction row
    /// so a durable completed row implies stale upstream ACP state was already
    /// cleared.
    pub(super) async fn clear_acp_session_metadata(&self, session: &str) -> Option<Value> {
        let Ok(Some(value)) = self.inner.config.store.get_session(session).await else {
            return None;
        };
        let mut meta = value.get("metadata").and_then(Value::as_object).cloned()?;
        let previous_metadata = Value::Object(meta.clone());
        let removed_session = meta
            .remove(escape_types::ACP_SESSION_ID_METADATA_KEY)
            .is_some();
        let removed_signature = meta
            .remove(escape_types::ACP_POLICY_SIGNATURE_METADATA_KEY)
            .is_some();
        if !removed_session && !removed_signature {
            return None;
        }
        let metadata = if meta.is_empty() {
            Value::Null
        } else {
            Value::Object(meta)
        };
        if let Err(error) = self
            .inner
            .config
            .store
            .patch_session(
                session,
                SessionPatch {
                    metadata: Some(metadata),
                    ..SessionPatch::default()
                },
            )
            .await
        {
            tracing::warn!(
                session = %session,
                error = %error,
                "could not clear acpSessionID metadata after compaction"
            );
            None
        } else {
            Some(previous_metadata)
        }
    }

    /// Best-effort restore of the prior session metadata when the completed
    /// compaction row commit fails after
    /// [`Runtime::clear_acp_session_metadata`] patched it away. A restore
    /// failure is logged and swallowed so the original commit error still
    /// propagates from the caller.
    pub(super) async fn restore_acp_session_metadata(
        &self,
        session: &str,
        previous_metadata: Option<Value>,
    ) {
        let Some(previous_metadata) = previous_metadata else {
            return;
        };
        if let Err(error) = self
            .inner
            .config
            .store
            .patch_session(
                session,
                SessionPatch {
                    metadata: Some(previous_metadata),
                    ..SessionPatch::default()
                },
            )
            .await
        {
            tracing::warn!(
                session = %session,
                error = %error,
                "could not restore acpSessionID metadata after a failed compaction commit"
            );
        }
    }
}
