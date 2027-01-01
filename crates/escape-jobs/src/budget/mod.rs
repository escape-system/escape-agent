//! Workspace budget preflight for heavy/cargo jobs and deploy
//! (`docs/34-mission-runtime.md` §6.1, `docs/33-jobs.md` §5.4).
//!
//! Budgets come from `escape_config::WorkspaceBudgets` (`.escape-agent/workspace.json`
//! `budgets`). Resource sampling is abstracted behind [`ResourceProbe`] so
//! tests are deterministic; the production [`SystemResourceProbe`] reads
//! `/proc/meminfo` (`MemAvailable`) and runs `df -Pk` on unix, and hidden-window
//! PowerShell CIM probes (`Win32_OperatingSystem.FreePhysicalMemory`,
//! `Win32_LogicalDisk.FreeSpace`) on Windows, with bounded timeouts using only
//! safe `std` APIs.

include!("part_01.rs");
include!("part_02.rs");
