//! Protected credential artifact markers and path/token-aware matching helpers.
//!
//! Matching is operand-aware (`docs/34-mission-runtime.md` §4.1): helpers accept
//! a single path or glob operand, never prose or a raw command string. Exact
//! protected paths are matched by path components (quotes, shell escapes, `~`,
//! `$HOME`, `..//` and symlinks resolved); globs only match when they can
//! denote a protected artifact under a protected marker/directory, so bare
//! workspace globs such as `opencode*` or `crates/escape*` stay allowed.

include!("part_01.rs");
include!("part_02.rs");
