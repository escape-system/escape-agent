use escape_observer::RepairOutcome;
use escape_store::SessionPatch;
use escape_types::payload::SessionModelSelected;
use escape_types::{ModelRef, SessionId};
use serde_json::Value;

use crate::observer::repair::switch_model_target;
use crate::runtime::{Runtime, RuntimeError};

use super::{applied, refused};

/// Normalize a model variant for effective-selection comparison: absent, empty
/// and `"default"` all select the same model, while real variants stay distinct.
fn normalized_variant(variant: Option<&str>) -> Option<&str> {
    variant.filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("default"))
}

/// Whether switching from `previous` to `next` changes the effective selection.
/// A change only in spelling between absent/empty/"default" is not a switch.
fn is_model_switch(previous: &ModelRef, next: &ModelRef) -> bool {
    previous.provider_id != next.provider_id
        || previous.id != next.id
        || normalized_variant(previous.variant.as_deref())
            != normalized_variant(next.variant.as_deref())
}

impl Runtime {
    /// Apply a model switch.
    ///
    /// `Ok(Some(model))` is the model the session now uses; `Ok(None)` means the
    /// session already used it, so nothing was patched and no event was
    /// published (a caller must not report that as a switch). A catalog
    /// rejection is a [`RuntimeError::Config`]: the runtime decided, and
    /// [`Self::apply_switch_model`] turns that decision into a refusal receipt
    /// instead of an absent answer.
    async fn observer_switch_model(
        &self,
        session: &str,
        model: &str,
    ) -> Result<Option<String>, RuntimeError> {
        let value = self
            .inner
            .config
            .store
            .get_session(session)
            .await?
            .ok_or_else(|| RuntimeError::SessionNotFound(session.to_owned()))?;
        let info = Runtime::parse_session(&value)?;
        let model_ref = crate::prompt::model_ref(&Value::String(model.to_owned()))
            .ok_or_else(|| RuntimeError::Config(format!("invalid model reference {model:?}")))?;
        // A repair must never persist a model the catalog cannot run: every
        // later turn would fail at `resolve_turn` and the session would be
        // stuck until a human patches it.
        if let Err(error) = self
            .inner
            .config
            .client
            .resolve_model(&self.inner.config.catalog.current(), model)
        {
            return Err(RuntimeError::Config(format!(
                "repair model {model:?} is not in the catalog: {error}"
            )));
        }
        let previous = info.model.clone();
        // Catalog validation above is still required, but a variant spelling
        // change (absent/empty/"default") is not a real model switch: avoid a
        // redundant durable session patch and `session.model.selected` event.
        if previous
            .as_ref()
            .is_some_and(|prev| !is_model_switch(prev, &model_ref))
        {
            tracing::debug!(session = %session, model = %model, "observer switch model is a no-op; skipping patch and event");
            return Ok(None);
        }
        self.inner
            .config
            .store
            .patch_session(
                session,
                SessionPatch {
                    model: Some(
                        serde_json::to_value(&model_ref)
                            .map_err(|error| RuntimeError::Config(error.to_string()))?,
                    ),
                    ..SessionPatch::default()
                },
            )
            .await?;
        self.emit(
            session,
            &info.location.directory,
            SessionModelSelected {
                session_id: SessionId::from_wire(session.to_owned()),
                model: model_ref,
                previous,
            },
        )
        .await?;
        Ok(Some(model.to_owned()))
    }

    pub(super) async fn apply_switch_model(
        &self,
        session_id: &str,
        model: &str,
    ) -> Result<RepairOutcome, RuntimeError> {
        let requested = switch_model_target(
            model.to_owned(),
            self.configured_escalation_model(),
            session_id,
        )?;
        match self.observer_switch_model(session_id, &requested).await {
            Ok(Some(switched)) => Ok(applied(format!("switched {session_id} to {switched}"))),
            Ok(None) => Ok(refused(format!(
                "switch_model skipped: {session_id} already uses {requested}"
            ))),
            // The runtime reached a decision and refused it: a model the catalog
            // cannot run, a malformed reference or an unconfigured escalation
            // model. Reporting that as `applied: false` charges the observer's
            // repair budget, so a permanently impossible switch runs out of
            // attempts instead of being re-proposed on every tick.
            Err(error @ (RuntimeError::Config(_) | RuntimeError::SessionNotFound(_))) => {
                tracing::warn!(
                    session = %session_id,
                    error = %error,
                    "observer switch_model refused"
                );
                Ok(refused(format!("switch_model refused: {error}")))
            }
            // An infrastructure failure is not a verdict about the repair.
            Err(error) => Err(error),
        }
    }
}
