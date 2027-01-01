//! `POST /api/session/{sid}/handoff`: summarizes the source session using its
//! exact model and thinking variant, persists structured `tree`-scoped context
//! boxes on the new session (carrying forward non-colliding source boxes), and
//! opens a fresh top-level session seeded with a compact handover + manifest.

include!("part_01.rs");
include!("part_02.rs");
