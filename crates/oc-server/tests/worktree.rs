//! Worktree routes through the real router and the real `git` executable.
//!
//! Tests that need git skip when it is not installed, following the convention
//! in `tests/vcs_project.rs`.

#[path = "worktree/lifecycle.rs"]
mod lifecycle;
#[path = "worktree/policy.rs"]
mod policy;
#[path = "worktree/refresh.rs"]
mod refresh;
#[path = "worktree/support.rs"]
mod support;
