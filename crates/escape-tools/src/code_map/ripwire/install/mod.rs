//! Cross-platform, SHA-256-verified, resumable auto-installer for `redhat-et/ripwire`.
//!
//! All network calls use HTTPS by default (pinned to GitHub release hosts).
//! Loopback `http://` (`127.0.0.1`, `::1`, `localhost`) is permitted only when
//! [`RIPWIRE_RELEASE_BASE_ENV`] is explicitly set or when calling
//! [`install_ripwire_from_base`] directly (mirrors / offline tests).

include!("installer.rs");
include!("download.rs");
include!("stage.rs");
