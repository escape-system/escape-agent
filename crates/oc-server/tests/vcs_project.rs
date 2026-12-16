//! Project, VCS and truthful-list routes through the real router.

#[path = "vcs_project/project.rs"]
mod project;
#[path = "vcs_project/support.rs"]
mod support;
#[path = "vcs_project/truthful.rs"]
mod truthful;
#[path = "vcs_project/vcs.rs"]
mod vcs;
#[path = "vcs_project/worktree.rs"]
mod worktree;
