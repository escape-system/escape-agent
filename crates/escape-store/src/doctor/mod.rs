//! Database diagnostics, safe maintenance, event slimming, and FTS5 message search.
//!
//! `inspect_db_file` opens the database read-only without acquiring `<db>.lock`,
//! so operators can inspect a live server safely. Mutating operations run
//! through [`Store`] (which holds the writer thread and `<db>.lock`).

include!("part_01.rs");
include!("part_02.rs");
