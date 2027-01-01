//! Repair reservation (budget) plus validation and execution of one repair.
//!
//! Destructive repairs follow the non-destructive ladder (`docs/34` §4.4.2):
//! they are accepted only after a hard no-progress window strictly larger than
//! the target's `intervene_s`, a recorded non-destructive attempt
//! (`notify`/`steer`/`requeue`/`checkpoint`) for the same target/epoch (or an
//! explicitly configured expired hard deadline), never against a parent or
//! coordinator with active descendants, and never duplicated inside the
//! budget window.

include!("part_01.rs");
include!("part_02.rs");
