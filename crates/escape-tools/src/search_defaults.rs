//! Live default search visibility flags shared by `glob`, `grep`, `code_intel`,
//! and the server file-finder endpoint.
//!
//! `escape-config` updates these atomically on load and hot-reload so changing
//! `tools.search.*` takes effect immediately without restarting the server.

use std::sync::atomic::{AtomicBool, Ordering};

static INCLUDE_GITIGNORED: AtomicBool = AtomicBool::new(true);
static INCLUDE_HIDDEN: AtomicBool = AtomicBool::new(true);
static CODE_INTEL_INCLUDE_GITIGNORED: AtomicBool = AtomicBool::new(false);

/// Snapshot of live search visibility defaults.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SearchDefaults {
    pub include_gitignored: bool,
    pub include_hidden: bool,
    pub code_intel_include_gitignored: bool,
}

impl Default for SearchDefaults {
    fn default() -> Self {
        Self {
            include_gitignored: true,
            include_hidden: true,
            code_intel_include_gitignored: false,
        }
    }
}

/// Whether `glob`/`grep`/file-find include gitignored paths when the caller
/// omits `no_ignore`. Defaults to `true`.
#[must_use]
pub fn include_gitignored() -> bool {
    INCLUDE_GITIGNORED.load(Ordering::Relaxed)
}

/// Whether `glob`/`grep`/`code_intel`/file-find include hidden files and
/// directories (excluding `.git/`) when the caller omits `hidden`. Defaults to
/// `true`.
#[must_use]
pub fn include_hidden() -> bool {
    INCLUDE_HIDDEN.load(Ordering::Relaxed)
}

/// Whether `code_intel` indexing includes gitignored directories such as
/// `node_modules/` and `target/`. Defaults to `false` to bound memory usage.
#[must_use]
pub fn code_intel_include_gitignored() -> bool {
    CODE_INTEL_INCLUDE_GITIGNORED.load(Ordering::Relaxed)
}

/// Read all live search defaults as a consistent struct.
#[must_use]
pub fn current() -> SearchDefaults {
    SearchDefaults {
        include_gitignored: include_gitignored(),
        include_hidden: include_hidden(),
        code_intel_include_gitignored: code_intel_include_gitignored(),
    }
}

/// Atomically publish updated search defaults after a config load or hot reload.
pub fn apply(defaults: SearchDefaults) {
    INCLUDE_GITIGNORED.store(defaults.include_gitignored, Ordering::Relaxed);
    INCLUDE_HIDDEN.store(defaults.include_hidden, Ordering::Relaxed);
    CODE_INTEL_INCLUDE_GITIGNORED.store(defaults.code_intel_include_gitignored, Ordering::Relaxed);
}
