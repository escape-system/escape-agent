//! Shared harness and scripted-model support for the server-runtime tests.

mod harness;
mod http;
mod inspect;
mod scripted;
mod scripts;
mod session;
mod wait;

pub(crate) use harness::{Harness, SESSION};
pub(crate) use http::{call, path};
pub(crate) use inspect::{assistants, execution_starts, requests_mention, tool_states, user_texts};
pub(crate) use scripted::{Gate, Script, ScriptedModel, ScriptedObserverModel};
pub(crate) use scripts::{expectation, text_script, tool_events, tool_script};
// Kept at the original module path even though callers only use them inside `scripts`.
#[allow(unused_imports)]
pub(crate) use scripts::{text_events, usage};
pub(crate) use wait::{wait_for_permission, wait_until_active};
