//! Non-destructive hybrid session handoff (`/handoff`).
//!
//! Summarizes an existing session using strictly its own model, thinking
//! variant, and active credential (never walking fallback chains and never
//! mutating or emitting compaction events on the source session).
//!
//! Density levels:
//! - `low`: concise inline checkpoint (zero extra box round-trip).
//! - `mid`: compact core summary inline + 2–3 structured `tree` context boxes.
//! - `max`: compact executive summary inline + 5–6 modular `tree` context boxes.

include!("format.rs");
include!("summarize.rs");
