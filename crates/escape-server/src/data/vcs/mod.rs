//! Location-scoped VCS routes backed by the real `git` executable.
//!
//! Every invocation is an argv array (no shell) run with `git --no-optional-locks
//! -c core.fsmonitor=false -c core.longpaths=true -C <dir>`,
//! `GIT_TERMINAL_PROMPT=0`, a deadline, and an output cap; the process is killed
//! when either limit is hit. Listing commands run inside the requested location
//! and scope their pathspec to it, while per-file patch commands run at the
//! repository root because git reports root-relative paths.
//!
//! A location outside a repository is not an error: `GET /api/vcs` answers with
//! an empty `branch` object and no `provider`, exactly like upstream's
//! no-provider state, and the change routes report no changes.

pub(crate) mod cache;
pub mod diff;
pub mod git;
pub mod http;
pub mod ops;
pub mod refs;
pub mod status;
pub mod watcher;

pub(crate) use cache::VcsCache;

pub use http::{
    BranchParams, DiffParams, InitParams, abort, base, blame, branch_checkout, branch_create,
    branch_delete, branches, commit, commit_detail, commit_last, conflict_resolve, conflicts, diff,
    diff_file, discard, fetch, hunk, info, init, log, pull, push, remotes, stage, stash_apply,
    stash_diff, stash_drop, stash_list, stash_pop, stash_save, status, summary, unstage,
};

use std::time::Duration;

/// Deadline for one local git invocation.
const TIMEOUT: Duration = Duration::from_secs(30);
/// Deadline for network git invocations (fetch / pull / push).
const NETWORK_TIMEOUT: Duration = Duration::from_secs(60);
/// Working-copy entries reported by `status` and `diff`.
const MAX_ENTRIES: usize = 5000;
/// Cap for `git status --porcelain -z`, `--numstat -z`, and `--name-status -z`.
const MAX_STATUS_BYTES: usize = 4 * 1024 * 1024;
/// Total patch bytes reported by `diff`.
const MAX_DIFF_BYTES: usize = 10 * 1024 * 1024;
/// Patch bytes requested for a single file or untracked file.
const MAX_FILE_PATCH_BYTES: usize = 4 * 1024 * 1024;
/// Files above this size are reported as binary, like `git --numstat`.
const MAX_STAT_BYTES: u64 = 8 * 1024 * 1024;
const DEFAULT_CONTEXT: u32 = 3;
const FULL_CONTEXT: u32 = 1_000_000;
const MAX_STDERR: usize = 16 * 1024;
