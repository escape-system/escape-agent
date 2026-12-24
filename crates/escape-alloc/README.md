# oc-alloc

Safe allocator integration for escape-agent, built on `yimalloc` (workspace
`unsafe_code = "forbid"` stays satisfied; no `unsafe` lives in this crate).

## Allocator profile

`oc_alloc::Yimalloc` is `yimalloc::profiles::EscapeAgent`, a compile-time
profile tuned for a long-lived multi-threaded agent harness (smaller per-thread
tcache/warm-pool budgets and huge cache than the default allocator). `oc-cli`
installs it as its global allocator:

```rust
#[global_allocator]
static GLOBAL: oc_alloc::Yimalloc = oc_alloc::Yimalloc;
```

`configure_low_footprint()` installs fork handlers and performs the startup
purge; `purge_idle_memory()` releases unowned cached pages (called at startup
and after terminal session execution events with a throttle).

## yimalloc dependency

The workspace declares:

```toml
yimalloc = "0.3.1"
```

Non-Windows targets use native `yimalloc 0.3.1` backing. Windows temporarily
enables `yimalloc/system-backing` while `0.3.1`'s native Windows backend fails
to compile (`E0433`/`E0603` in `src/os/windows/`).

The app-profile and safe buffer-pool APIs are published on crates.io, so the
workspace resolves `yimalloc` from the registry with no sibling checkout
required. Any checkout or CI resolves the same pinned version from crates.io
(matching the `Cargo.lock` checksum).

## Safe re-exports

* Buffer pool: `PooledBuf`, `PoolStats`, `buffer_pool_stats()`,
  `clear_buffer_pool()`, `MAX_RETAINED_BYTES`, `MAX_POOLED_BUFFERS`.
* Profile instrumentation: `heap_histogram()`, `snapshot_profile()`,
  `flush_profile_thread()`, `reset_profile()`, `profile_enabled()`,
  `HeapHistogram`, `ProfileSnapshot`, `SlowCounters`, `size_bucket()`,
  `align_bucket()`, `PROFILE_SIZE_BUCKETS`, `PROFILE_ALIGN_BUCKETS`.

`PooledBuf` is a per-thread reusable scratch `Vec<u8>` (up to 8 buffers of at
most 256 KiB retained per thread). It is meant for transient scratch data that
is serialized/hashed and then discarded, not for buffers that escape into
returned `Bytes` or persisted state without a copy.

## Cargo features

* `profile` (default off) enables `yimalloc/profile` per-thread allocation
  histograms and slow-path counters. All profile APIs exist without the feature
  as zero-cost stubs returning zeros/`Default`.
* `oc-cli` exposes `profile = ["oc-alloc/profile", "oc-runtime/profile"]` and
  `oc-runtime` exposes `profile = ["oc-alloc/profile"]`, so enabling
  instrumentation is explicit:

  ```sh
  cargo build -p oc-cli --features profile
  ```

  With the feature on, the runtime flushes the current thread's profile at turn
  settlement (`oc_alloc::flush_profile_thread()`) and in-process consumers can
  read the safe `snapshot_profile()`/`heap_histogram()` APIs.
