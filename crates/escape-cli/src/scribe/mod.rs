//! LLM-backed digest scribe for the served CLI.
//!
//! The runtime owns the `digest` tool lifecycle: the host adapts its provider
//! client to [`escape_runtime::ScribeModel`] and hands it over with
//! [`escape_runtime::Runtime::with_scribe`].

mod attach;
mod credentials;
mod model;

#[cfg(test)]
mod tests;

pub use attach::attach;
pub use model::LlmScribe;
