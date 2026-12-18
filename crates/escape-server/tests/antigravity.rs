//! End-to-end HTTP scenario tests for Antigravity OAuth, account pool control plane,
//! dynamic model discovery, multi-account streaming failover, and `google_search`.

#[path = "antigravity/accounts.rs"]
mod accounts;
#[path = "antigravity/end_to_end.rs"]
mod end_to_end;
#[path = "antigravity/support.rs"]
mod support;
