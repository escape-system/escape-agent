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

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use escape_config::WorkspaceBudgets;

use crate::error::JobError;
use crate::types::JobKind;

/// Bytes in one GiB (budgets use binary units).
pub const GIB_BYTES: u64 = 1024 * 1024 * 1024;
/// Bytes in one MiB (budgets use binary units).
pub const MIB_BYTES: u64 = 1024 * 1024;
/// Upper bound for the `df -Pk` probe subprocess (unix).
#[cfg(not(windows))]
const DF_TIMEOUT: Duration = Duration::from_secs(2);
/// Upper bound for the PowerShell probes (Windows PowerShell cold start is slower).
#[cfg(windows)]
const WINDOWS_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
/// `CREATE_NO_WINDOW`: hide helper console windows on Windows.
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Sampled free disk and available RAM (bytes), `None` when unknown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ResourceAvailability {
    /// Free bytes on the probe filesystem.
    pub disk_free_bytes: Option<u64>,
    /// Available RAM bytes (`MemAvailable`).
    pub ram_available_bytes: Option<u64>,
}

/// Safe OS resource sampler used by budget preflight.
pub trait ResourceProbe: Send + Sync {
    /// Samples free disk space for `path` and available RAM.
    fn probe(&self, path: &Path) -> ResourceAvailability;
}

/// Default production probe (`/proc/meminfo` + `df -Pk` on unix, hidden-window
/// PowerShell CIM probes on Windows, no `unsafe`).
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResourceProbe;

impl ResourceProbe for SystemResourceProbe {
    fn probe(&self, path: &Path) -> ResourceAvailability {
        ResourceAvailability {
            disk_free_bytes: system_disk_free_bytes(path),
            ram_available_bytes: system_ram_available_bytes(),
        }
    }
}

/// True when any budget limit is configured.
#[must_use]
pub fn budgets_configured(budgets: &WorkspaceBudgets) -> bool {
    budgets.disk_min_free_gb.is_some()
        || budgets.ram_min_free_mb.is_some()
        || budgets.max_parallel_heavy_jobs.is_some()
        || budgets.max_parallel_cargo_targets.is_some()
}

/// True for cargo lanes (`cargo` or `cargo:<workspace>`).
#[must_use]
pub fn is_cargo_lane(lane: &str) -> bool {
    lane == "cargo" || lane.starts_with("cargo:")
}

/// Heavy jobs are cargo lanes plus the dedicated `heavy` lane.
#[must_use]
pub fn is_heavy_lane(lane: &str) -> bool {
    is_cargo_lane(lane) || lane == "heavy"
}

/// Configured manifest `targetDir` plus `CARGO_TARGET_DIR` when set (for
/// audit `resources.activeTargetDirs`).
#[must_use]
pub fn active_target_dirs(budgets: &WorkspaceBudgets) -> Vec<String> {
    let mut dirs = Vec::new();
    if let Some(target) = budgets
        .target_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        dirs.push(target.to_owned());
    }
    if let Ok(env_target) = std::env::var("CARGO_TARGET_DIR") {
        let env_target = env_target.trim();
        if !env_target.is_empty() && !dirs.iter().any(|dir| dir == env_target) {
            dirs.push(env_target.to_owned());
        }
    }
    dirs
}

/// Existing path used for disk sampling: configured `targetDir` when it
/// exists, otherwise the current directory.
#[must_use]
pub fn probe_path(budgets: &WorkspaceBudgets) -> PathBuf {
    if let Some(target) = budgets
        .target_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let path = PathBuf::from(target);
        if path.exists() {
            return path;
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Pure preflight check: disk/RAM thresholds and heavy/cargo concurrency caps.
///
/// Heavy/cargo command jobs (and deploy/other non-Command kinds when invoked
/// directly) are checked against `diskMinFreeGb`/`ramMinFreeMb`; heavy/cargo
/// lanes are additionally checked against `maxParallelHeavyJobs` and cargo
/// lanes against `maxParallelCargoTargets`. Unknown probe samples skip only
/// the corresponding resource check.
pub fn check_budgets(
    budgets: &WorkspaceBudgets,
    probe: &dyn ResourceProbe,
    path: &Path,
    lane: &str,
    kind: JobKind,
    active_heavy: u64,
    active_cargo: u64,
) -> Result<(), JobError> {
    if !budgets_configured(budgets) {
        return Ok(());
    }
    let heavy = is_heavy_lane(lane);
    let cargo = is_cargo_lane(lane);
    let check_resources = heavy || kind != JobKind::Command;
    if check_resources && (budgets.disk_min_free_gb.is_some() || budgets.ram_min_free_mb.is_some())
    {
        let availability = probe.probe(path);
        if let Some(gb) = budgets.disk_min_free_gb {
            let required = gb.saturating_mul(GIB_BYTES);
            if let Some(available) = availability.disk_free_bytes
                && available < required
            {
                return Err(JobError::BudgetExceeded {
                    resource: "disk".to_owned(),
                    required,
                    available,
                });
            }
        }
        if let Some(mb) = budgets.ram_min_free_mb {
            let required = mb.saturating_mul(MIB_BYTES);
            if let Some(available) = availability.ram_available_bytes
                && available < required
            {
                return Err(JobError::BudgetExceeded {
                    resource: "ram".to_owned(),
                    required,
                    available,
                });
            }
        }
    }
    if heavy
        && let Some(max) = budgets.max_parallel_heavy_jobs
        && active_heavy >= max
    {
        return Err(JobError::BudgetExceeded {
            resource: "maxParallelHeavyJobs".to_owned(),
            required: active_heavy.saturating_add(1),
            available: max,
        });
    }
    if cargo
        && let Some(max) = budgets.max_parallel_cargo_targets
        && active_cargo >= max
    {
        return Err(JobError::BudgetExceeded {
            resource: "maxParallelCargoTargets".to_owned(),
            required: active_cargo.saturating_add(1),
            available: max,
        });
    }
    Ok(())
}

/// Parses `/proc/meminfo` text and returns `MemAvailable` in bytes.
#[must_use]
pub fn parse_mem_available_bytes(meminfo: &str) -> Option<u64> {
    for line in meminfo.lines() {
        let Some(rest) = line.strip_prefix("MemAvailable:") else {
            continue;
        };
        let mut parts = rest.split_whitespace();
        let value: u64 = parts.next()?.parse().ok()?;
        let unit = parts.next().unwrap_or("kB");
        let multiplier = if unit.eq_ignore_ascii_case("kb") {
            1024
        } else {
            1
        };
        return value.checked_mul(multiplier);
    }
    None
}

/// Parses POSIX `df -Pk` output and returns available blocks in bytes.
#[must_use]
pub fn parse_df_available_bytes(output: &str) -> Option<u64> {
    let line = output
        .lines()
        .skip(1)
        .find(|line| !line.trim().is_empty())?;
    let available_kb: u64 = line.split_whitespace().nth(3)?.parse().ok()?;
    available_kb.checked_mul(1024)
}

#[cfg(not(windows))]
fn system_ram_available_bytes() -> Option<u64> {
    let meminfo = std::fs::read_to_string("/proc/meminfo").ok()?;
    parse_mem_available_bytes(&meminfo)
}

#[cfg(not(windows))]
fn system_disk_free_bytes(path: &Path) -> Option<u64> {
    let output = run_df(path)?;
    parse_df_available_bytes(&output)
}

#[cfg(not(windows))]
fn run_df(path: &Path) -> Option<String> {
    let child = Command::new("df")
        .arg("-Pk")
        .arg(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    wait_for_stdout(child, DF_TIMEOUT)
}

/// PowerShell script returning `Win32_OperatingSystem.FreePhysicalMemory` (KiB).
#[cfg(any(windows, test))]
const WINDOWS_RAM_SCRIPT: &str = "(Get-CimInstance Win32_OperatingSystem).FreePhysicalMemory";

/// PowerShell script returning free bytes for logical disk `drive` (e.g. `C`).
#[cfg(any(windows, test))]
fn windows_disk_free_script(drive: char) -> String {
    let drive = drive.to_ascii_uppercase();
    format!("(Get-CimInstance Win32_LogicalDisk -Filter \"DeviceID='{drive}:'\").FreeSpace")
}

/// Drive letter used for the Windows disk probe: the path's drive when
/// present, else `SystemDrive`, else `C`.
#[cfg(any(windows, test))]
fn windows_probe_drive(path: &Path, system_drive: Option<&str>) -> char {
    let text = path.to_string_lossy();
    let mut chars = text.chars();
    if let (Some(letter), Some(':')) = (chars.next(), chars.next())
        && letter.is_ascii_alphabetic()
    {
        return letter.to_ascii_uppercase();
    }
    if let Some(drive) = system_drive {
        let trimmed = drive.trim();
        if let Some(letter) = trimmed.chars().next()
            && letter.is_ascii_alphabetic()
        {
            return letter.to_ascii_uppercase();
        }
    }
    'C'
}

/// Tolerant PowerShell numeric parser (CRLF-safe, scans from the last line for
/// the first value that parses as an unsigned integer).
#[cfg(any(windows, test))]
fn parse_powershell_u64(output: &str) -> Option<u64> {
    output
        .lines()
        .rev()
        .find_map(|line| line.trim().parse::<u64>().ok())
}

/// Parses `Win32_OperatingSystem.FreePhysicalMemory` (KiB) into bytes.
#[cfg(any(windows, test))]
fn parse_windows_free_memory_bytes(output: &str) -> Option<u64> {
    parse_powershell_u64(output).and_then(|kib| kib.checked_mul(1024))
}

/// Parses `Win32_LogicalDisk.FreeSpace` (bytes).
#[cfg(any(windows, test))]
fn parse_windows_free_disk_bytes(output: &str) -> Option<u64> {
    parse_powershell_u64(output)
}

#[cfg(windows)]
fn system_ram_available_bytes() -> Option<u64> {
    let output = run_windows_powershell(WINDOWS_RAM_SCRIPT)?;
    parse_windows_free_memory_bytes(&output)
}

#[cfg(windows)]
fn system_disk_free_bytes(path: &Path) -> Option<u64> {
    let drive = windows_probe_drive(path, std::env::var("SystemDrive").ok().as_deref());
    let script = windows_disk_free_script(drive);
    let output = run_windows_powershell(&script)?;
    parse_windows_free_disk_bytes(&output)
}

#[cfg(windows)]
fn run_windows_powershell(script: &str) -> Option<String> {
    use std::os::windows::process::CommandExt;
    for program in ["powershell.exe", "pwsh.exe"] {
        let child = Command::new(program)
            .args(["-NoProfile", "-NonInteractive", "-Command", script])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn();
        let Ok(child) = child else {
            continue;
        };
        if let Some(output) = wait_for_stdout(child, WINDOWS_PROBE_TIMEOUT) {
            return Some(output);
        }
    }
    None
}

fn wait_for_stdout(mut child: std::process::Child, timeout: Duration) -> Option<String> {
    // Drain stdout concurrently on a helper thread so verbose probe output can
    // never fill the pipe buffer and deadlock `try_wait()`.
    let stdout_pipe = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut buf = String::new();
        let mut pipe = stdout_pipe;
        let _ = pipe.read_to_string(&mut buf);
        buf
    });
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    };
    if !status.success() {
        return None;
    }
    reader.join().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_meminfo_and_posix_df_output() {
        let meminfo = "MemTotal:       16384000 kB\nMemAvailable:    4194304 kB\n";
        assert_eq!(parse_mem_available_bytes(meminfo), Some(4_194_304 * 1024));
        assert_eq!(parse_mem_available_bytes("MemTotal: 1 kB\n"), None);

        let df = "Filesystem 1024-blocks Used Available Capacity Mounted on\n/dev/sda1 100000 40000 60000 40% /repo\n";
        assert_eq!(parse_df_available_bytes(df), Some(60_000 * 1024));
        assert_eq!(parse_df_available_bytes("Filesystem\n"), None);
        assert_eq!(
            parse_df_available_bytes("Filesystem 1024-blocks Used Available\n/dev/sda1 100 50 x\n"),
            None
        );
    }

    #[test]
    fn target_dirs_include_manifest_and_env() {
        let budgets = WorkspaceBudgets {
            target_dir: Some("/tmp/target".to_owned()),
            ..WorkspaceBudgets::default()
        };
        let dirs = active_target_dirs(&budgets);
        assert!(dirs.contains(&"/tmp/target".to_owned()));
        assert!(!budgets_configured(&budgets));
        let with_limits = WorkspaceBudgets {
            disk_min_free_gb: Some(1),
            ..budgets.clone()
        };
        assert!(budgets_configured(&with_limits));
        assert!(is_heavy_lane("cargo:/repo"));
        assert!(is_heavy_lane("heavy"));
        assert!(is_cargo_lane("cargo:/repo"));
        assert!(!is_heavy_lane("node:/repo"));
    }

    #[test]
    fn windows_probe_parsers_handle_crlf_noise_and_overflow() {
        assert_eq!(
            parse_windows_free_memory_bytes("4194304\r\n"),
            Some(4_194_304 * 1024)
        );
        assert_eq!(
            parse_windows_free_memory_bytes("  8192 \n"),
            Some(8_192 * 1024)
        );
        assert_eq!(
            parse_windows_free_memory_bytes("WARNING: noise\r\n12345\r\n"),
            Some(12_345 * 1024)
        );
        assert_eq!(parse_windows_free_memory_bytes(""), None);
        assert_eq!(parse_windows_free_memory_bytes("not a number"), None);
        assert_eq!(
            parse_windows_free_memory_bytes("18446744073709551615"),
            None,
            "KiB overflow must yield None instead of wrapping"
        );
        assert_eq!(
            parse_windows_free_disk_bytes("60000000000\r\n"),
            Some(60_000_000_000)
        );
        assert_eq!(parse_windows_free_disk_bytes("\r\n"), None);
        assert_eq!(parse_powershell_u64("  42  "), Some(42));
    }

    #[test]
    fn windows_probe_drive_and_scripts_select_the_right_resource() {
        assert_eq!(windows_probe_drive(Path::new("C:\\repo"), None), 'C');
        assert_eq!(windows_probe_drive(Path::new("d:/work"), None), 'D');
        assert_eq!(
            windows_probe_drive(Path::new("/unix/path"), Some("E:")),
            'E'
        );
        assert_eq!(
            windows_probe_drive(Path::new("relative"), Some("f:\\")),
            'F'
        );
        assert_eq!(windows_probe_drive(Path::new("relative"), None), 'C');
        assert_eq!(windows_probe_drive(Path::new("1:\\weird"), Some("")), 'C');
        let script = windows_disk_free_script('c');
        assert!(script.contains("DeviceID='C:'"), "{script}");
        assert!(script.contains("FreeSpace"), "{script}");
        assert!(WINDOWS_RAM_SCRIPT.contains("Win32_OperatingSystem"));
        assert!(WINDOWS_RAM_SCRIPT.contains("FreePhysicalMemory"));
    }

    #[test]
    fn check_budgets_allows_exact_threshold_and_skips_unknown_samples() {
        struct Probe(ResourceAvailability);
        impl ResourceProbe for Probe {
            fn probe(&self, _path: &Path) -> ResourceAvailability {
                self.0
            }
        }
        let budgets = WorkspaceBudgets {
            disk_min_free_gb: Some(2),
            ram_min_free_mb: Some(512),
            ..WorkspaceBudgets::default()
        };
        let exact = Probe(ResourceAvailability {
            disk_free_bytes: Some(2 * GIB_BYTES),
            ram_available_bytes: Some(512 * MIB_BYTES),
        });
        check_budgets(
            &budgets,
            &exact,
            Path::new("."),
            "cargo:/repo",
            JobKind::Command,
            0,
            0,
        )
        .expect("exact thresholds pass");
        let unknown = Probe(ResourceAvailability::default());
        check_budgets(
            &budgets,
            &unknown,
            Path::new("."),
            "cargo:/repo",
            JobKind::Command,
            0,
            0,
        )
        .expect("unknown samples skip resource checks");
    }
}
