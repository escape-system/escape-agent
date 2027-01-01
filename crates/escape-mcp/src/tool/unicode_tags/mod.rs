//! Unicode Tag (`U+E0000..=U+E007F`) sanitization for MCP tool definitions.
//!
//! Invisible Unicode Tag characters can carry hidden prompt-injection payloads.
//! Tools whose call contract (name, schema keywords, property/def names, `enum`,
//! `const`, `default`, `$ref`, `pattern`, or `output_schema` contract fields)
//! contains tag characters are dropped rather than mutated, because stripping
//! them would alter which tool or argument a call addresses. Descriptive text
//! fields (`description`, `title`, `$comment`, `examples`) are stripped in place.

include!("part_01.rs");
include!("part_02.rs");
