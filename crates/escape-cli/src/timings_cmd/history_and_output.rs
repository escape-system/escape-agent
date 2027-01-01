
async fn git_short_commit(cwd: &Path) -> String {
    let mut cmd = Command::new("git");
    cmd.args(["rev-parse", "--short", "HEAD"])
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    let Ok(Ok(output)) = tokio::time::timeout(GIT_TIMEOUT, cmd.output()).await else {
        return "unknown".to_owned();
    };
    if !output.status.success() {
        return "unknown".to_owned();
    }
    let text = String::from_utf8_lossy(&output.stdout).trim().to_owned();
    if text.is_empty() {
        "unknown".to_owned()
    } else {
        text
    }
}

fn sorted_top_crates(units: &BTreeMap<String, f64>) -> Vec<CrateDuration> {
    let mut entries: Vec<CrateDuration> = units
        .iter()
        .map(|(name, secs)| CrateDuration {
            name: name.clone(),
            duration_secs: *secs,
        })
        .collect();
    entries.sort_by(|a, b| {
        b.duration_secs
            .total_cmp(&a.duration_secs)
            .then_with(|| a.name.cmp(&b.name))
    });
    entries.truncate(MAX_TOP_CRATES);
    entries
}

fn ensure_history_path_for_write(cwd: &Path) -> anyhow::Result<PathBuf> {
    let dir = cwd.join(HISTORY_DIR);
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            bail!(
                "{} must be a real directory (refusing symlink)",
                dir.display()
            );
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            fs::create_dir(&dir).with_context(|| format!("create {}", dir.display()))?;
        }
        Err(err) => return Err(err).with_context(|| format!("inspect {}", dir.display())),
    }
    let file = dir.join(HISTORY_FILE);
    if let Ok(meta) = fs::symlink_metadata(&file)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        bail!(
            "{} must be a regular file (refusing symlink)",
            file.display()
        );
    }
    Ok(file)
}

fn load_history(cwd: &Path) -> anyhow::Result<Vec<HistoryRecord>> {
    let dir = cwd.join(HISTORY_DIR);
    match fs::symlink_metadata(&dir) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_dir() => {
            bail!(
                "{} must be a real directory (refusing symlink)",
                dir.display()
            );
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("inspect {}", dir.display())),
    }
    let file = dir.join(HISTORY_FILE);
    match fs::symlink_metadata(&file) {
        Ok(meta) if meta.file_type().is_symlink() || !meta.is_file() => {
            bail!(
                "{} must be a regular file (refusing symlink)",
                file.display()
            );
        }
        Ok(_) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(err).with_context(|| format!("inspect {}", file.display())),
    }
    let content = fs::read_to_string(&file).with_context(|| format!("read {}", file.display()))?;
    let mut records: Vec<HistoryRecord> =
        content.lines().filter_map(parse_history_record).collect();
    records.sort_by_key(|rec| rec.timestamp);
    Ok(records)
}

fn parse_history_record(line: &str) -> Option<HistoryRecord> {
    let rec: HistoryRecord = serde_json::from_str(line).ok()?;
    if rec.commit.is_empty() || !rec.total_secs.is_finite() || rec.total_secs < 0.0 {
        return None;
    }
    for item in &rec.top_crates {
        if item.name.is_empty() || !item.duration_secs.is_finite() || item.duration_secs < 0.0 {
            return None;
        }
    }
    Some(rec)
}

fn load_trend(cwd: &Path, limit: usize) -> anyhow::Result<Vec<TrendRow>> {
    let records = load_history(cwd)?;
    let start = records.len().saturating_sub(limit);
    let mut rows = Vec::new();
    for idx in start..records.len() {
        let current = &records[idx];
        let previous = idx.checked_sub(1).and_then(|prev| records.get(prev));
        let delta_secs =
            previous.map(|prev| round_hundredths(current.total_secs - prev.total_secs));
        let crate_movers = previous
            .map(|prev| compute_movers(prev, current))
            .unwrap_or_default();
        rows.push(TrendRow {
            timestamp: current.timestamp,
            commit: current.commit.clone(),
            total_secs: current.total_secs,
            delta_secs,
            top_crates: current.top_crates.clone(),
            crate_movers,
        });
    }
    Ok(rows)
}

fn compute_movers(previous: &HistoryRecord, current: &HistoryRecord) -> Vec<CrateMover> {
    let prev_map: BTreeMap<&str, f64> = previous
        .top_crates
        .iter()
        .map(|c| (c.name.as_str(), c.duration_secs))
        .collect();
    let curr_map: BTreeMap<&str, f64> = current
        .top_crates
        .iter()
        .map(|c| (c.name.as_str(), c.duration_secs))
        .collect();
    let names: BTreeSet<&str> = prev_map.keys().chain(curr_map.keys()).copied().collect();
    let mut movers: Vec<CrateMover> = names
        .into_iter()
        .filter_map(|name| {
            let before = prev_map.get(name).copied().unwrap_or(0.0);
            let after = curr_map.get(name).copied().unwrap_or(0.0);
            let delta = round_hundredths(after - before);
            (delta != 0.0).then(|| CrateMover {
                crate_name: name.to_owned(),
                delta_secs: delta,
            })
        })
        .collect();
    movers.sort_by(|a, b| {
        b.delta_secs
            .abs()
            .total_cmp(&a.delta_secs.abs())
            .then_with(|| a.crate_name.cmp(&b.crate_name))
    });
    movers.truncate(5);
    movers
}

fn tenths_to_f64(tenths: u64) -> f64 {
    format!("{}.{}", tenths / 10, tenths % 10)
        .parse::<f64>()
        .unwrap_or(0.0)
}

fn signed_tenths_to_f64(tenths: i128) -> f64 {
    let sign = if tenths < 0 { "-" } else { "" };
    let abs = tenths.unsigned_abs();
    format!("{sign}{}.{}", abs / 10, abs % 10)
        .parse::<f64>()
        .unwrap_or(0.0)
}

fn round_hundredths(secs: f64) -> f64 {
    (secs * 100.0).round() / 100.0
}

fn print_diff(report: &DiffReport, pct: Option<&str>) {
    println!(
        "Total time: {:.1}s -> {:.1}s ({:+.1}s)",
        report.base_secs, report.head_secs, report.delta_secs
    );
    println!("Regressed:");
    for entry in &report.regressed {
        println!("  {} {:+.2}s", entry.name, entry.delta_secs);
    }
    println!("Improved:");
    for entry in &report.improved {
        println!("  {} {:+.2}s", entry.name, entry.delta_secs);
    }
    if report.exit_code != 0
        && let Some(limit) = pct
    {
        println!("Build time regression exceeds {limit}%");
    }
}

fn print_trend(rows: &[TrendRow]) {
    println!("Commit       Total     Delta     Slowest crate changes");
    if rows.is_empty() {
        println!("No timing history recorded.");
        return;
    }
    for row in rows {
        let delta = row
            .delta_secs
            .map_or_else(|| "—".to_owned(), |d| format!("{d:+.2}s"));
        let movers = if row.crate_movers.is_empty() {
            "—".to_owned()
        } else {
            row.crate_movers
                .iter()
                .take(3)
                .map(|m| format!("{} {:+.2}s", m.crate_name, m.delta_secs))
                .collect::<Vec<_>>()
                .join(", ")
        };
        println!(
            "{:<12} {:>7.2}s {:>8}   {movers}",
            row.commit, row.total_secs, delta
        );
    }
}

fn print_inspect(report: &InspectReport) {
    println!(
        "escape-agent timings — {} ({})",
        report.status.to_uppercase(),
        report.cwd
    );
    if let Some(path) = &report.report_path {
        println!("  Report: {path}");
    }
    for item in &report.slowest_crates {
        println!("  - {:<28} {:.2}s", item.name, item.duration_secs);
    }
    if let Some(note) = &report.note {
        println!("  * {note}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_html(total: &str, units: &str) -> String {
        format!(
            "<table><tr><td>Total time:</td><td>{total}</td></tr></table>\
             <script>const UNIT_DATA = {units};</script>"
        )
    }

    #[test]
    fn parses_exact_tenths_and_handles_threshold_boundaries() {
        assert_eq!(
            parse_total_tenths(&sample_html("75.6s (1m 15.6s)", "[]")),
            Some(756)
        );
        assert_eq!(parse_total_tenths(&sample_html("0.0s", "[]")), Some(0));
        assert_eq!(parse_total_tenths(&sample_html("12.35s", "[]")), Some(124));
        assert_eq!(parse_total_tenths("<script>DURATION = 76;</script>"), None);

        let ten_pct = parse_decimal_pct("10").unwrap();
        // Exact 10% increase (10.0s -> 11.0s) passes.
        assert!(!exceeds_regression_limit(100, 110, ten_pct));
        // 11% increase (10.0s -> 11.1s) fails.
        assert!(exceeds_regression_limit(100, 111, ten_pct));
        // Any increase from 0.0s baseline fails even with a huge threshold.
        assert!(exceeds_regression_limit(
            0,
            1,
            parse_decimal_pct("500").unwrap()
        ));
        // Equal 0.0s -> 0.0s passes.
        assert!(!exceeds_regression_limit(0, 0, ten_pct));
    }

    #[test]
    fn diff_reports_exits_two_on_regression_and_zero_at_exact_threshold() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().join("base.html");
        let exact = dir.path().join("exact.html");
        let slow = dir.path().join("slow.html");
        fs::write(
            &base,
            sample_html(
                "10.0s",
                r#"[{"name":"a","duration":6.0},{"name":"b","duration":4.0}]"#,
            ),
        )
        .unwrap();
        fs::write(
            &exact,
            sample_html(
                "11.0s",
                r#"[{"name":"a","duration":7.0},{"name":"b","duration":4.0}]"#,
            ),
        )
        .unwrap();
        fs::write(
            &slow,
            sample_html(
                "11.1s",
                r#"[{"name":"a];b","duration":8.1},{"name":"b","duration":3.0}]"#,
            ),
        )
        .unwrap();

        let limit = Some(parse_decimal_pct("10").unwrap());
        let pass = diff_reports(&base, &exact, limit).unwrap();
        assert_eq!(pass.exit_code, 0);
        assert_eq!(pass.base_tenths, 100);
        assert_eq!(pass.head_tenths, 110);

        let fail = diff_reports(&base, &slow, limit).unwrap();
        assert_eq!(fail.exit_code, 2);
        assert_eq!(fail.regressed[0].name, "a];b");
        assert_eq!(fail.improved[0].name, "a");
        assert_eq!(fail.improved[1].name, "b");
    }

    #[tokio::test]
    async fn record_and_trend_skip_corrupt_lines_and_compute_movers() {
        let dir = tempfile::tempdir().unwrap();
        let r1 = dir.path().join("r1.html");
        let r2 = dir.path().join("r2.html");
        fs::write(
            &r1,
            sample_html(
                "5.0s",
                r#"[{"name":"core","duration":3.0},{"name":"cli","duration":2.0}]"#,
            ),
        )
        .unwrap();
        fs::write(
            &r2,
            sample_html(
                "6.5s",
                r#"[{"name":"core","duration":4.5},{"name":"cli","duration":2.0}]"#,
            ),
        )
        .unwrap();

        record_report(dir.path(), &r1).await.unwrap();
        let history_path = dir.path().join(".escape-agent/timings-history.jsonl");
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&history_path)
            .unwrap();
        std::io::Write::write_all(&mut file, b"{not valid json\n").unwrap();
        std::io::Write::write_all(
            &mut file,
            b"{\"timestamp\":1,\"commit\":\"\",\"total_secs\":1.0,\"top_crates\":[]}\n",
        )
        .unwrap();
        drop(file);
        record_report(dir.path(), &r2).await.unwrap();

        let rows = load_trend(dir.path(), 10).unwrap();
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].delta_secs, None);
        assert_eq!(rows[1].delta_secs, Some(1.5));
        assert_eq!(rows[1].crate_movers[0].crate_name, "core");
        assert_eq!(rows[1].crate_movers[0].delta_secs, 1.5);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn history_refuses_symlinks() {
        use std::os::unix::fs::symlink;

        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        symlink(outside.path(), dir.path().join(".escape-agent")).unwrap();
        let report = dir.path().join("r.html");
        fs::write(&report, sample_html("1.0s", "[]")).unwrap();

        let write_err = record_report(dir.path(), &report).await.unwrap_err();
        assert!(write_err.to_string().contains("symlink"), "{write_err}");
        let read_err = load_trend(dir.path(), 10).unwrap_err();
        assert!(read_err.to_string().contains("symlink"), "{read_err}");
    }
}
