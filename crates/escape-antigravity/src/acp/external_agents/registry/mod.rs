//! Declarative catalog and honest discovery probes for external
//! subscription-backed coding agent runtimes (official ACP & vendor CLIs).
//!
//! Every entry delegates authentication and execution strictly to the official
//! vendor CLI binary; this module never reads, scrapes, or replays vendor OAuth
//! tokens from user home directories.

include!("part_01.rs");
include!("part_02.rs");
