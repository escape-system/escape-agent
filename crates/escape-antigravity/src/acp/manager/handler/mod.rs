//! ACP client callback router (`fs/read_text_file`, permissions, elicitations)
//! and `SessionUpdate` serializer for the SSE/event bus.

mod client;
mod permissions;
mod state;
mod update;

pub(super) use client::ManagerClientHandler;
#[cfg(test)]
pub(super) use state::ActiveTurnLookup;
pub(super) use state::{
    PendingPermissionKind, PendingQuestionKind, SessionEntry, SharedRouterState,
};
pub(super) use update::serialize_session_update;
