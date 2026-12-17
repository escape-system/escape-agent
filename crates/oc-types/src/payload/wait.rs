//! Wait Manager event payloads (`docs/34-mission-runtime.md` §8.2).

use serde::{Deserialize, Serialize};

use crate::wait::WaitInfo;

use super::EventPayload;

/// `session.wait.updated` (ephemeral v1).
///
/// Emitted whenever a wait is registered, detached or settled. Clients resync
/// with `GET /api/session/{sid}/waits` after a reconnect.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionWaitUpdated {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    pub wait: WaitInfo,
}

impl_event_payload!(SessionWaitUpdated, "session.wait.updated", false, 1);
