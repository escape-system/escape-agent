//! Foreground/background subagent lifecycle, timeouts, permission cleanup, and limits.

#[path = "lifecycle/background.rs"]
mod background;
#[path = "lifecycle/foreground.rs"]
mod foreground;
#[path = "lifecycle/limits_permission.rs"]
mod limits_permission;
