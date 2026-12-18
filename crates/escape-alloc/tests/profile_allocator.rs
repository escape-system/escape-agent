//! Install the `EscapeAgent` profile as this test binary's global allocator.
//!
//! The test binary itself exercises the allocator on every allocation; the
//! explicit `Vec` below gives the profile feature a deterministic allocation
//! to account for. With `profile` off the profile API must stay a zero-value
//! stub and the allocator must behave identically.

use std::hint::black_box;

use escape_alloc::{
    ProfileSnapshot, Yimalloc, configure_low_footprint, flush_profile_thread, profile_enabled,
    purge_idle_memory, reset_profile, snapshot_profile,
};

#[global_allocator]
static GLOBAL: Yimalloc = Yimalloc;

#[test]
fn escape_agent_global_allocator_and_profile_round_trip() {
    configure_low_footprint();
    reset_profile();
    flush_profile_thread();

    let mut data = Vec::with_capacity(4096);
    data.extend(std::iter::repeat_n(7_u8, 4096));
    black_box(&data);
    flush_profile_thread();

    let snapshot = snapshot_profile();
    if profile_enabled() {
        let alloc_counts: u64 = snapshot.histogram.alloc_counts.iter().sum();
        let alloc_bytes: u64 = snapshot.histogram.alloc_bytes.iter().sum();
        assert!(alloc_counts > 0, "profile accounted no allocations");
        assert!(
            alloc_bytes >= 4096,
            "profile accounted too few bytes: {alloc_bytes}"
        );
        assert!(snapshot.threads_committed >= 1);
    } else {
        assert_eq!(snapshot, ProfileSnapshot::default());
    }

    drop(data);
    purge_idle_memory();
}
