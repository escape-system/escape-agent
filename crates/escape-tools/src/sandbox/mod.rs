//! Kernel-level shell sandboxing (`bwrap` / Bubblewrap) and secret-env scrubbing.
//!
//! Uses Linux Bubblewrap (`bwrap`) when enabled or available so shell commands
//! see a read-only root filesystem (`--ro-bind / /`) with writes strictly
//! restricted to `workdir` and an isolated `/tmp` (`--tmpfs /tmp`), plus
//! optional network namespace isolation (`--unshare-net`) and automatic secret
//! environment variable scrubbing (`docs/30-tos-safe-harness.md`).

mod bubblewrap;
mod guard;
mod operands;
mod protection;
mod redact;
#[cfg(test)]
mod tests;

pub use bubblewrap::{
    DEFAULT_SECRET_SCRUB_ENV, ShellSandboxMode, build_sandboxed_shell_command, bwrap_available,
};
pub use guard::{pre_tool_use_secret_guard, pre_tool_use_secret_guard_denial};
#[cfg(test)]
pub(crate) use protection::expand_home_with;
pub use protection::{
    PROTECTED_ARTIFACT_MARKERS, is_protected_secret_path, matched_protected_marker,
};
pub(crate) use protection::{expand_home, strip_quotes_and_escapes};
pub use redact::redact_sensitive_output;
