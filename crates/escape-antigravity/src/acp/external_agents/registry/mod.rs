//! Declarative catalog and honest discovery probes for external
//! subscription-backed coding agent runtimes (official ACP & vendor CLIs).
//!
//! Every entry delegates authentication and execution strictly to the official
//! vendor CLI binary; this module never reads, scrapes, or replays vendor OAuth
//! tokens from user home directories.

include!("catalog.rs");
include!("probe.rs");
