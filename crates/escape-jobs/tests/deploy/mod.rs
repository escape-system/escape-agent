//! `JobKind::Deploy` conveyor behavior: wire shape, dispatch through the
//! deploy runner hook, missing-runner failure, timer/dependency promotion,
//! restore, cancel, merge/split and coalescing exclusions.

include!("cases.rs");
include!("fixtures.rs");
