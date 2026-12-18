use escape_types::payload::EventPayload;
use escape_types::{Durable, EventEnvelope, EventLocation, SessionId};
use serde_json::Value;

use super::{Runtime, RuntimeError};

impl Runtime {
    /// Publish one typed event. Durable payloads are appended to the store
    /// first, and the envelope carries the allocated sequence number.
    pub(crate) async fn emit<P: EventPayload>(
        &self,
        session: &str,
        directory: &str,
        payload: P,
    ) -> Result<(), RuntimeError> {
        if !P::DURABLE {
            self.publish_ephemeral(directory, &payload);
            return Ok(());
        }
        let data = payload.data();
        let mut envelope = EventEnvelope::now(P::TYPE, data.clone());
        envelope.location = Some(EventLocation {
            directory: directory.to_owned(),
        });
        let created = envelope.created.unwrap_or_else(escape_types::now_millis);
        let seq = self
            .inner
            .config
            .store
            .append_event(escape_store::NewEvent {
                id: envelope.id.as_str().to_owned(),
                aggregate_id: session.to_owned(),
                kind: P::TYPE.to_owned(),
                data,
                durable: true,
                version: P::VERSION,
                created,
            })
            .await?;
        envelope.durable = Some(Durable {
            aggregate_id: session.to_owned(),
            seq,
            version: P::VERSION,
        });
        self.inner.config.sink.publish(envelope);
        if P::TYPE.starts_with("session.") {
            self.inner.roster_wake.notify_waiters();
        }
        Ok(())
    }

    /// Synchronous publication for ephemeral payloads (the non-durable branch
    /// of [`Self::emit`]). Wait transitions use it so register/detach/settle
    /// events keep their transition order even from the sync
    /// `request_background` shim.
    pub(crate) fn publish_ephemeral<P: EventPayload>(&self, directory: &str, payload: &P) {
        let mut envelope = EventEnvelope::now(P::TYPE, payload.data());
        envelope.location = Some(EventLocation {
            directory: directory.to_owned(),
        });
        self.inner.config.sink.publish(envelope);
        if P::TYPE.starts_with("session.") {
            self.inner.roster_wake.notify_waiters();
        }
    }

    /// Enqueue an inbox item in SQLite and publish its durable
    /// `session.inbox.enqueued` event so live SSE clients see the message
    /// without refreshing.
    pub(crate) async fn enqueue_and_emit(
        &self,
        inbox: escape_store::NewInbox,
    ) -> Result<Value, RuntimeError> {
        let session_id = inbox.session_id.clone();
        let inbox_id = inbox.id.clone();
        let item = self.inner.config.store.enqueue(inbox).await?;
        self.emit_inbox_enqueued(&session_id, &inbox_id, &item)
            .await?;
        Ok(item)
    }

    /// Enqueue a peer inbox item and materialise its transcript row in one
    /// transaction, then publish `session.inbox.enqueued`.
    ///
    /// [`Self::enqueue_and_emit`] leaves the message invisible to every
    /// transcript reader until the runtime promotes it, so a queued-then-
    /// cancelled peer message never becomes history. This entry point commits
    /// the doorbell and the `synthetic` row together (see
    /// [`escape_store::Store::enqueue_materialized`]), so the message is readable
    /// immediately with `metadata.delivered = false` and a cancellation keeps
    /// it with a `metadata.cancelled` marker.
    pub(crate) async fn enqueue_materialized(
        &self,
        inbox: escape_store::NewInbox,
    ) -> Result<(escape_store::InboxRow, escape_types::MessageId), RuntimeError> {
        let session_id = inbox.session_id.clone();
        let inbox_id = inbox.id.clone();
        let (row, message_id) = self.inner.config.store.enqueue_materialized(&inbox).await?;
        let wire = row.to_wire();
        self.emit_inbox_enqueued(&session_id, &inbox_id, &wire)
            .await?;
        Ok((row, message_id))
    }

    async fn emit_inbox_enqueued(
        &self,
        session_id: &str,
        inbox_id: &str,
        item: &Value,
    ) -> Result<(), RuntimeError> {
        let directory = self
            .inner
            .config
            .store
            .get_session(session_id)
            .await?
            .and_then(|value| {
                value
                    .pointer("/location/directory")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
            .unwrap_or_default();
        if let Ok(parsed) = serde_json::from_value::<escape_types::InboxItem>(item.clone()) {
            self.emit(
                session_id,
                &directory,
                escape_types::payload::SessionInboxEnqueued {
                    session_id: SessionId::from_wire(session_id.to_owned()),
                    inbox_id: escape_types::MessageId::from_wire(inbox_id.to_owned()),
                    item: parsed,
                },
            )
            .await?;
        }
        Ok(())
    }

    pub(crate) fn session_id(session: &str) -> SessionId {
        SessionId::from_wire(session.to_owned())
    }
}
