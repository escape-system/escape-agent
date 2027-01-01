//! `JobKind::Deploy` conveyor behavior: wire shape, dispatch through the
//! deploy runner hook, missing-runner failure, timer/dependency promotion,
//! restore, cancel, merge/split and coalescing exclusions.

include!("part_01.rs");
include!("part_02.rs");
