//! Persistent-PTY aliases over [`escape_pty::PtyManager`], bound to a session id.

mod aliases;
mod create;
mod state;
mod terminal;
mod types;
mod wire;

pub use aliases::{
    persistent_connect_token, persistent_get, persistent_remove, persistent_snapshot,
};
pub(crate) use aliases::{persistent_create, persistent_list, persistent_update};
pub use terminal::terminal_list;
pub(crate) use terminal::{terminal_create, terminal_read};
pub(crate) use types::{
    PersistentCreate, PersistentListParams, PersistentUpdate, PtySize, ReadParams,
};
