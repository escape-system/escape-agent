//! Model discovery end-to-end: a newly published upstream model becomes
//! visible in `GET /api/model` without a manual overlay or a `models.chain`
//! entry, and a failed upstream poll leaves the catalog untouched.
//!
//! Offline: the upstream discovery endpoint is a fake axum server bound to
//! port 0, the store is in-memory, and every request goes through the real
//! router.

include!("catalog_visibility.rs");
include!("credential_triggers.rs");
