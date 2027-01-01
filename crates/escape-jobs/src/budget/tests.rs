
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
