//! Centralized schema-guided tool input repair pass.
//!
//! Normalizes common LLM tool-calling artifacts before authorization and tool
//! execution:
//! - Stringified primitives (`"true"`, `"42"`) and JSON-encoded arrays/objects
//!   (bounded to depth 6).
//! - Optional `null` or empty-string `""` properties emitted by strict/grammar
//!   decoders (e.g. Fireworks `DeepSeek` routers that populate every property in
//!   `schema.properties` with zero or schema-minimum values).
//! - Empty elements inside optional string arrays (`[""]` -> `[]`).
//! - Strict-schema all-keys filler neutralization (for example `subagent`
//!   receiving `"partitions": 2, "partition_index": 0, "partition_count": 2`
//!   together with `sessionID`, or `"role": "worker"` + `"spawn": {"allow": false}`
//!   when spawning `organizer`/`foreman`).

include!("part_01.rs");
include!("part_02.rs");
