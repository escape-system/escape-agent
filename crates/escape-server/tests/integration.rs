//! Integration and credential routes through the real router.
//!
//! Every assertion is a documented status or shape: credentials persist in
//! `escape-store`, the integration registry is derived from configured providers and
//! remote MCP servers, and the OAuth/command/well-known routes report their
//! missing engines truthfully instead of faking success.

#[path = "integration/credentials.rs"]
mod credentials;
#[path = "integration/integrations.rs"]
mod integrations;
#[path = "integration/support.rs"]
mod support;
