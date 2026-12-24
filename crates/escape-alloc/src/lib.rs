//! Global allocator integration built on `yimalloc`.
//!
//! `unsafe_code` is forbidden across the workspace (`AGENTS.md`); `yimalloc`
//! provides a pure-Rust `GlobalAlloc` implementation and safe lifecycle/purge
//! helpers so no `unsafe` code is needed here.
//!
//! # Allocator profile
//!
//! [`Yimalloc`] re-exports `yimalloc`'s compile-time `EscapeAgent` profile
//! (long-lived, multi-threaded agent harness: tighter per-thread tcache and
//! warm-pool budgets than the default allocator). Install it as the process
//! global allocator with a unit static:
//!
//! ```ignore
//! #[global_allocator]
//! static GLOBAL: escape_alloc::Yimalloc = escape_alloc::Yimalloc;
//! ```
//!
//! # yimalloc dependency
//!
//! The workspace declares `yimalloc = "0.3.1"`, resolved from crates.io
//! (`system-backing` enabled on Windows while 0.3.1's native Windows backend
//! has `E0433`/`E0603` compile errors). No
//! sibling checkout is required; the published crate provides the
//! profile/buffer APIs used here.
//!
//! # Safe re-exports
//!
//! * Buffer pool: [`PooledBuf`], [`PoolStats`], [`buffer_pool_stats`],
//!   [`clear_buffer_pool`], [`MAX_RETAINED_BYTES`], [`MAX_POOLED_BUFFERS`].
//! * Profile snapshots: [`heap_histogram`], [`snapshot_profile`],
//!   [`flush_profile_thread`], [`reset_profile`], [`profile_enabled`],
//!   [`HeapHistogram`], [`ProfileSnapshot`], [`SlowCounters`],
//!   [`size_bucket`], [`align_bucket`], [`PROFILE_SIZE_BUCKETS`],
//!   [`PROFILE_ALIGN_BUCKETS`].
//!
//! The profile instrumentation is compiled only with the `profile` feature
//! (`cargo build -p escape-cli --features profile`, which enables
//! `escape-alloc/profile` and `escape-runtime/profile`). With the feature off every
//! profile API is a zero-cost stub returning zeros/`Default`.

pub use yimalloc::buffer::{MAX_POOLED_BUFFERS, MAX_RETAINED_BYTES};
/// The escape-agent compile-time allocator profile.
///
/// Alias of `yimalloc::profiles::EscapeAgent`.
pub use yimalloc::profiles::EscapeAgent as Yimalloc;
pub use yimalloc::{
    HeapHistogram, PROFILE_ALIGN_BUCKETS, PROFILE_SIZE_BUCKETS, PoolStats, PooledBuf,
    ProfileSnapshot, SlowCounters, align_bucket, buffer_pool_stats, clear_buffer_pool,
    flush_profile_thread, heap_histogram, profile_enabled, reset_profile, size_bucket,
    snapshot_profile,
};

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
        let _ = Yimalloc::profile_spec();
    }

    #[test]
    fn pooled_buffer_round_trips_bytes_and_reuses_on_drop() {
        clear_buffer_pool();
        let before = buffer_pool_stats();
        let mut buf = PooledBuf::with_capacity(64);
        buf.extend_from_slice(b"hello");
        buf.push(b'!');
        assert_eq!(buf.as_slice(), b"hello!");
        assert_eq!(buf.len(), 6);
        let during = buffer_pool_stats();
        assert!(during.acquires > before.acquires);
        drop(buf);
        let after = buffer_pool_stats();
        assert!(after.returns > during.returns);
        assert!(after.retained >= 1);
        clear_buffer_pool();
        assert_eq!(buffer_pool_stats().retained, 0);
    }

    #[test]
    fn profile_api_is_safe_and_tracks_feature_flag() {
        assert_eq!(profile_enabled(), cfg!(feature = "profile"));
        flush_profile_thread();
        let _ = heap_histogram();
        let snapshot = snapshot_profile();
        let _ = snapshot.histogram.slow;
        reset_profile();
        if cfg!(feature = "profile") {
            let _ = snapshot_profile();
        } else {
            assert_eq!(snapshot_profile(), ProfileSnapshot::default());
        }
    }
}
