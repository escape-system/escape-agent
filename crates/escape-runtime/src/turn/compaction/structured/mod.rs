//! Lenient structured JSON compaction summary parser and markdown renderer.
//!
//! Models may emit either a raw JSON object or a fenced ```` ```json ```` block
//! (optionally preceded by a legacy `<analysis>...</analysis>` scratchpad).
//! Parsing is brace-balanced and never repairs truncated JSON, so parse failure
//! or truncation falls back losslessly to the raw response text.
//!
//! Durable `<mission-state>` is owned strictly by the mission ledger and is
//! never read from or overwritten by fields in a [`StructuredSummary`].

include!("part_01.rs");
include!("part_02.rs");
