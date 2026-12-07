//! Global allocator integration built on `yimalloc`.
//!
//! `unsafe_code` is forbidden across the workspace (`AGENTS.md`); `yimalloc`
//! provides a pure-Rust `GlobalAlloc` implementation (`Yimalloc`) and safe
//! lifecycle/purge helpers so no `unsafe` code is needed here.

pub use yimalloc::Yimalloc;

/// Initialize allocator process-lifecycle hooks (`pthread_atfork`) and flush
/// cached startup pages back to the OS (`yimalloc::purge`).
pub fn configure_low_footprint() {
    let _ = yimalloc::install_fork_handlers();
    let _ = yimalloc::purge();
}

/// Aggressively return cached allocator pages to the OS (`yimalloc::purge`).
pub fn purge_idle_memory() {
    let _ = yimalloc::purge();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn low_footprint_and_purge_run_cleanly() {
        configure_low_footprint();
        #[cfg(target_os = "linux")]
        assert!(yimalloc::fork_handlers_installed());
        purge_idle_memory();
    }

    #[test]
    fn yimalloc_type_is_constructible() {
        let alloc = Yimalloc::new();
        let default_alloc = Yimalloc;
        let _ = (alloc, default_alloc);
    }
}
