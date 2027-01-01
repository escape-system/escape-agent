//! Public GitHub Releases self-updater, background auto-update loop, and
//! verbatim exact resume orchestrator (`docs/36-self-update.md`).

include!("service.rs");
include!("poll.rs");
include!("apply.rs");
include!("cli.rs");
