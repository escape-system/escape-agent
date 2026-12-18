//! Crash recovery for background children.

#[path = "recovery/background_child.rs"]
mod background_child;
#[path = "recovery/helpers.rs"]
mod helpers;
#[path = "recovery/idle_repair.rs"]
mod idle_repair;
#[path = "recovery/settled_child.rs"]
mod settled_child;
#[path = "recovery/terminal_repair.rs"]
mod terminal_repair;
