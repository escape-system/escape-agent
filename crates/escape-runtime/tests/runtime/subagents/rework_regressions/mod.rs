//! Regressions for the 11-point overhaul:
//! - Default `key_health` full connected visibility + `query`/`curated_only`/`currentSession`
//! - `subagent_model` switching existing subagents & session-tree defaults
//! - Fireworks strict-schema all-keys filler neutralization (`subagent` continue & fresh spawn)
//! - `session_write(interrupt=true)` clean stop & `digest(raw=true)` without scribe
//! - `allow_peers` `group:<name>`, asymmetric `kind="answer"` replies, `<peer>` tags,
//!   multi-organizer isolation, dead-coordinator escalation, and `organizer` `automation` deny.

include!("part_01.rs");
include!("part_02.rs");
