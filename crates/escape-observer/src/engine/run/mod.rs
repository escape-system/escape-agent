//! The observer loop: the coalescing/rate-limit/escalation gate, the user-stop
//! guards, wake decisions and the model call. Timer ticks and forced checks
//! differ only by `force`.

include!("part_01.rs");
include!("part_02.rs");
