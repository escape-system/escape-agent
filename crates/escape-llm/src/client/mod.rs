//! Provider HTTP client: request construction, retries, timeouts, and SSE decoding.
//!
//! Retries happen before the response body is consumed. Once events have been
//! emitted a failed read cannot be replayed without duplicating output, so the
//! stream reports a typed [`LlmEvent::ProviderError`] instead. Dropping the
//! returned stream drops the HTTP body and cancels any in-flight read.

include!("client.rs");
include!("request_helpers.rs");
