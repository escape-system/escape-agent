//! Credential rotation inside one turn step: one model candidate, many keys.
//!
//! Every test seeds stored credentials only. `std::env::set_var` is deliberately
//! unused: the tests of this binary run in parallel, so a process-global
//! environment mutation would race the provider environment fallback.

#[path = "key_pool/exhaustion.rs"]
mod exhaustion;
#[path = "key_pool/health.rs"]
mod health;
#[path = "key_pool/helpers.rs"]
mod helpers;
#[path = "key_pool/recovery.rs"]
mod recovery;
#[path = "key_pool/rotation.rs"]
mod rotation;
