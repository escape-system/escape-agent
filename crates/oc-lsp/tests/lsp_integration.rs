//! End-to-end tests against the `fake-lsp` helper binary.
//!
//! No network, no installed language servers: every client is the helper built
//! by Cargo (`CARGO_BIN_EXE_fake-lsp`).

#[path = "lsp_integration/core.rs"]
mod core;
#[path = "lsp_integration/helpers.rs"]
mod helpers;
#[path = "lsp_integration/lifecycle.rs"]
mod lifecycle;
