//! In-memory permission state: pending requests, saved-rule mirror and the
//! reply state machine.
//!
//! Every `permission.replied` payload carries `durable`, the honest answer to
//! "did this reply leave anything unwritten?".
//!
//! - `true`: a `reject`/`once` answer (nothing to persist), or an `always`
//!   answer whose rule fully committed to `permission_saved`.
//! - `false`: an `always` answer whose rule could not be written and lives only
//!   in the in-memory mirror of this process. The answer is still in effect
//!   until a restart, and `persist` writes resources one by one, so `false`
//!   does not mean "nothing was written" — a partial write is possible and the
//!   mirror only augments what committed.

include!("types.rs");
include!("replies.rs");
include!("snapshot_and_queries.rs");
