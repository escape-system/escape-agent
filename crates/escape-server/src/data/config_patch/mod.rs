//! Escape Agent v2 live configuration control plane.
//!
//! All mutating endpoints validate input, save a rolling backup snapshot, write
//! atomically to the highest-precedence global config file (`escape.jsonc`
//! preferred), and immediately hot-reload `ConfigService` with zero restart.

include!("handlers.rs");
include!("file_io.rs");
