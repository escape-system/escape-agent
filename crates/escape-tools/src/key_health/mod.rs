//! `key_health`: the model-facing view of provider credentials and cooldowns.
//!
//! Rotation itself is silent by design (`docs/27-key-pool.md`): a key that ran
//! out of quota is skipped on the *same* model without an event, so without
//! this tool an agent cannot say which key served a request or why the next one
//! was tried. The tool is read-only and reports no key material: neither
//! [`KeyHealthKey`] nor [`KeyHealthProvider`] has a field for a secret.
//!
//! The tool owns no state. The host binds a [`KeyHealthSource`] in task-local
//! storage for the duration of one tool call ([`with_key_health_source`]); when
//! nothing is bound the tool returns a typed [`ToolError`] instead of inventing
//! a healthy pool.

include!("part_01.rs");
include!("part_02.rs");
