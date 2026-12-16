//! Offline tests for the observer repair commands that resolve their own
//! defaults: `repost` (last user prompt), `restart_subagent` (replay the child
//! prompt) and `switch_model` (`observer.escalation_model` fallback).

#[path = "observer_repairs/defaults.rs"]
mod defaults;
#[path = "observer_repairs/receipts.rs"]
mod receipts;
#[path = "observer_repairs/support.rs"]
mod support;
