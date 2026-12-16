//! Job conveyor configuration, SSE/SQLite bridge, completion notifications,
//! and self-restart coordinator.

mod config;
mod delivery;
mod events;
mod restart;
mod source;

#[cfg(test)]
mod tests;

pub(crate) use config::job_config;
pub(crate) use events::BusJobEvents;
pub(crate) use restart::{RestartCoordinator, deliver_restart_wakeups};
pub(crate) use source::StoreJobSource;
