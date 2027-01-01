//! The observer loop: the coalescing/rate-limit/escalation gate, the user-stop
//! guards, wake decisions and the model call. Timer ticks and forced checks
//! differ only by `force`.

include!("control.rs");
include!("execute.rs");
