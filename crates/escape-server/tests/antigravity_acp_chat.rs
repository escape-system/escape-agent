//! Offline end-to-end tests for ToS-safe Antigravity ACP chat catalog visibility,
//! model selection, and normal Chat session turn execution (`HarnessTurnHook`).

#![cfg(unix)]

#[path = "antigravity_acp_chat/chat.rs"]
mod chat;
#[path = "antigravity_acp_chat/complex.rs"]
mod complex;
#[path = "antigravity_acp_chat/complex_harness.rs"]
mod complex_harness;
#[path = "antigravity_acp_chat/complex_verify.rs"]
mod complex_verify;
#[path = "antigravity_acp_chat/fallback.rs"]
mod fallback;
#[path = "antigravity_acp_chat/scripts.rs"]
mod scripts;
#[path = "antigravity_acp_chat/support.rs"]
mod support;
