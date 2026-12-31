//! ACP client callback router (`fs/read_text_file`, permissions, elicitations)
//! and `SessionUpdate` serializer for the SSE/event bus.

mod client;
#[cfg(test)]
pub(super) mod permissions;
#[cfg(not(test))]
mod permissions;
mod state;
mod update;

pub(in crate::acp) use client::ManagerClientHandler;
#[cfg(test)]
pub(super) use state::ActiveTurnLookup;
pub(in crate::acp) use state::{
    PendingPermissionKind, PendingQuestionKind, SessionEntry, SharedRouterState,
};
pub(in crate::acp) use update::serialize_session_update;
