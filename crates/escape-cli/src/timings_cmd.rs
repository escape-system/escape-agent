//! `escape-agent timings`: parse, diff, record, and trend Cargo timing HTML reports.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;

const HISTORY_DIR: &str = ".escape-agent";
const HISTORY_FILE: &str = "timings-history.jsonl";
const MAX_TOP_CRATES: usize = 15;
const GIT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug)]
pub(crate) struct TimingsOptions {
    pub(crate) cwd: Option<PathBuf>,
    pub(crate) diff: Option<Vec<PathBuf>>,
    pub(crate) max_regression_pct: Option<String>,
    pub(crate) record: Option<PathBuf>,
    pub(crate) trend: bool,
    pub(crate) limit: usize,
    pub(crate) top: usize,
    pub(crate) threshold_secs: f64,
    pub(crate) json: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct CrateDuration {
    name: String,
    duration_secs: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct HistoryRecord {
    timestamp: i64,
    commit: String,
    total_secs: f64,
    top_crates: Vec<CrateDuration>,
}

#[derive(Debug, Clone, Serialize)]
struct DiffEntry {
    name: String,
    delta_secs: f64,
}

#[derive(Debug, Clone, Serialize)]
struct DiffReport {
    status: String,
    exit_code: u8,
    base_secs: f64,
    head_secs: f64,
    delta_secs: f64,
    base_tenths: u64,
    head_tenths: u64,
    regressed: Vec<DiffEntry>,
    improved: Vec<DiffEntry>,
}

#[derive(Debug, Clone, Serialize)]
struct CrateMover {
    #[serde(rename = "crate")]
    crate_name: String,
    delta_secs: f64,
}

#[derive(Debug, Clone, Serialize)]
struct TrendRow {
    timestamp: i64,
    commit: String,
    total_secs: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    delta_secs: Option<f64>,
    top_crates: Vec<CrateDuration>,
    crate_movers: Vec<CrateMover>,
}

#[derive(Debug, Clone, Serialize)]
struct InspectReport {
    status: String,
    cwd: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    report_path: Option<String>,
    slowest_crates: Vec<CrateDuration>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DecimalPct {
    numer: u128,
    denom: u128,
}

pub(crate) async fn run_timings(opts: TimingsOptions) -> anyhow::Result<ExitCode> {
    let cwd = match opts.cwd {
        Some(dir) => dir,
        None => std::env::current_dir().context("resolve current directory")?,
    };
    if let Some(paths) = opts.diff {
        let [base, head] = paths.as_slice() else {
            bail!("--diff requires exactly two paths: <base.html> <head.html>");
        };
        let limit = match opts.max_regression_pct.as_deref() {
            Some(raw) => Some(parse_decimal_pct(raw)?),
            None => None,
        };
        let report = diff_reports(&resolve_path(&cwd, base), &resolve_path(&cwd, head), limit)?;
        if opts.json {
            println!("{}", serde_json::to_string_pretty(&report)?);
        } else {
            print_diff(&report, opts.max_regression_pct.as_deref());
        }
        return Ok(ExitCode::from(report.exit_code));
    }
    if opts.max_regression_pct.is_some() {
        bail!("--max-regression-pct requires --diff");
    }
    if let Some(file) = opts.record {
        let report_path = resolve_path(&cwd, &file);
        let record = record_report(&cwd, &report_path).await?;
        if opts.json {
            println!("{}", serde_json::to_string_pretty(&record)?);
        } else {
            println!(
                "Recorded {:.1}s for commit {} from {}",
                record.total_secs,
                record.commit,
                report_path.display()
            );
        }
        return Ok(ExitCode::SUCCESS);
    }
    if opts.trend {
        if opts.limit == 0 {
            bail!("--limit must be a positive integer");
        }
        let rows = load_trend(&cwd, opts.limit)?;
        if opts.json {
            println!("{}", serde_json::to_string_pretty(&rows)?);
        } else {
            print_trend(&rows);
        }
        return Ok(ExitCode::SUCCESS);
    }
    if opts.top == 0 {
        bail!("--top must be a positive integer");
    }
    if !opts.threshold_secs.is_finite() || opts.threshold_secs < 0.0 {
        bail!("--threshold-secs must be a non-negative finite number");
    }
    let report = inspect_latest(&cwd, opts.top, opts.threshold_secs);
    if opts.json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print_inspect(&report);
    }
    Ok(ExitCode::SUCCESS)
}

fn resolve_path(cwd: &Path, path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        cwd.join(path)
    }
}

fn inspect_latest(cwd: &Path, top: usize, threshold_secs: f64) -> InspectReport {
    let dir = cwd.join("target").join("cargo-timings");
    let Some(report_path) = find_latest_timing_html(&dir) else {
        return InspectReport {
            status: "ok".to_owned(),
            cwd: cwd.to_string_lossy().into_owned(),
            report_path: None,
            slowest_crates: Vec::new(),
            note: Some(format!("No timing report found in {}.", dir.display())),
        };
    };
    let html = fs::read_to_string(&report_path).unwrap_or_default();
    let totals = parse_unit_data_strict(&html).unwrap_or_default();
    let mut slowest: Vec<CrateDuration> = totals
        .into_iter()
        .map(|(name, total)| CrateDuration {
            name,
            duration_secs: round_hundredths(total),
        })
        .filter(|entry| entry.duration_secs >= threshold_secs)
        .collect();
    slowest.sort_by(|a, b| {
        b.duration_secs
            .total_cmp(&a.duration_secs)
            .then_with(|| a.name.cmp(&b.name))
    });
    slowest.truncate(top);
    InspectReport {
        status: "ok".to_owned(),
        cwd: cwd.to_string_lossy().into_owned(),
        report_path: Some(report_path.to_string_lossy().into_owned()),
        slowest_crates: slowest,
        note: None,
    }
}

fn find_latest_timing_html(dir: &Path) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut best: Option<(SystemTime, PathBuf)> = None;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        if !name_str.starts_with("cargo-timing") || !name_str.ends_with(".html") {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if let Ok(mtime) = meta.modified() {
            match &best {
                Some((prev, _)) if mtime <= *prev => {}
                _ => best = Some((mtime, entry.path())),
            }
        }
    }
    best.map(|(_, path)| path)
}

fn diff_reports(
    base_path: &Path,
    head_path: &Path,
    limit: Option<DecimalPct>,
) -> anyhow::Result<DiffReport> {
    let (base_tenths, base_units) = read_report_strict(base_path)?;
    let (head_tenths, head_units) = read_report_strict(head_path)?;
    let mut deltas = head_units;
    for (name, secs) in base_units {
        *deltas.entry(name).or_default() -= secs;
    }
    let mut changes: Vec<(String, f64)> = deltas
        .into_iter()
        .map(|(name, delta)| (name, round_hundredths(delta)))
        .filter(|(_, delta)| *delta != 0.0)
        .collect();
    changes.sort_by(|a, b| b.1.total_cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

    let split = changes.partition_point(|(_, delta)| *delta > 0.0);
    let regressed = changes[..split]
        .iter()
        .take(MAX_TOP_CRATES)
        .map(|(name, delta_secs)| DiffEntry {
            name: name.clone(),
            delta_secs: *delta_secs,
        })
        .collect();
    let improved = changes[split..]
        .iter()
        .rev()
        .take(MAX_TOP_CRATES)
        .map(|(name, delta_secs)| DiffEntry {
            name: name.clone(),
            delta_secs: *delta_secs,
        })
        .collect();

    let failed = limit.is_some_and(|pct| exceeds_regression_limit(base_tenths, head_tenths, pct));
    let exit_code = if failed { 2 } else { 0 };
    let delta_tenths = i128::from(head_tenths) - i128::from(base_tenths);
    Ok(DiffReport {
        status: if failed { "fail" } else { "ok" }.to_owned(),
        exit_code,
        base_secs: tenths_to_f64(base_tenths),
        head_secs: tenths_to_f64(head_tenths),
        delta_secs: signed_tenths_to_f64(delta_tenths),
        base_tenths,
        head_tenths,
        regressed,
        improved,
    })
}

fn read_report_strict(path: &Path) -> anyhow::Result<(u64, BTreeMap<String, f64>)> {
    let html = fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let Some(tenths) = parse_total_tenths(&html) else {
        bail!(
            "invalid Cargo timing report (missing Total time): {}",
            path.display()
        );
    };
    let Some(units) = parse_unit_data_strict(&html) else {
        bail!(
            "invalid Cargo timing report (missing or corrupt UNIT_DATA): {}",
            path.display()
        );
    };
    Ok((tenths, units))
}

fn parse_total_tenths(html: &str) -> Option<u64> {
    let cell = html
        .split_once("Total time:</td>")?
        .1
        .trim_start()
        .strip_prefix("<td>")?
        .split_once("</td>")?
        .0;
    let raw = cell.split_once('s')?.0.trim();
    if raw.is_empty() || raw.starts_with('-') {
        return None;
    }
    let (int_str, frac_str) = match raw.split_once('.') {
        Some((i, f)) => (i, f),
        None => (raw, ""),
    };
    if int_str.is_empty() || !int_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    if !frac_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let secs = int_str.parse::<u64>().ok()?;
    let mut bytes = frac_str.bytes();
    let tenths = u64::from(bytes.next().map_or(0, |b| b - b'0'));
    let round_up = u64::from(bytes.next().is_some_and(|b| b >= b'5'));
    secs.checked_mul(10)?
        .checked_add(tenths)?
        .checked_add(round_up)
}

fn parse_decimal_pct(raw: &str) -> anyhow::Result<DecimalPct> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        bail!("--max-regression-pct requires a non-negative finite number");
    }
    let (int_str, frac_str) = match trimmed.split_once('.') {
        Some((i, f)) => (i, f),
        None => (trimmed, ""),
    };
    if int_str.is_empty()
        || !int_str.bytes().all(|b| b.is_ascii_digit())
        || !frac_str.bytes().all(|b| b.is_ascii_digit())
    {
        bail!("--max-regression-pct requires a non-negative finite number");
    }
    let frac_trimmed = frac_str.trim_end_matches('0');
    if frac_trimmed.len() > 9 {
        bail!("--max-regression-pct supports at most 9 decimal places");
    }
    let scale = u32::try_from(frac_trimmed.len()).unwrap_or(0);
    let denom = 10_u128.pow(scale);
    let int_part = int_str
        .parse::<u128>()
        .context("invalid --max-regression-pct value")?;
    let frac_part = if frac_trimmed.is_empty() {
        0_u128
    } else {
        frac_trimmed
            .parse::<u128>()
            .context("invalid --max-regression-pct fraction")?
    };
    let numer = int_part
        .checked_mul(denom)
        .and_then(|v| v.checked_add(frac_part))
        .context("--max-regression-pct overflow")?;
    Ok(DecimalPct { numer, denom })
}

fn exceeds_regression_limit(base_tenths: u64, head_tenths: u64, pct: DecimalPct) -> bool {
    if head_tenths <= base_tenths {
        return false;
    }
    if base_tenths == 0 {
        return true;
    }
    let delta = u128::from(head_tenths - base_tenths);
    let base = u128::from(base_tenths);
    let lhs = delta
        .checked_mul(100)
        .and_then(|v| v.checked_mul(pct.denom));
    let rhs = base.checked_mul(pct.numer);
    match (lhs, rhs) {
        (Some(l), Some(r)) => l > r,
        (Some(_) | None, None) => false,
        (None, Some(_)) => true,
    }
}

fn parse_unit_data_strict(html: &str) -> Option<BTreeMap<String, f64>> {
    let rest = html.split_once("UNIT_DATA")?.1;
    let start = rest.find('[')?;
    let slice = &rest[start..];
    let end = find_json_array_end(slice)?;
    let items: Vec<Value> = serde_json::from_str(&slice[..end]).ok()?;
    let mut totals: BTreeMap<String, f64> = BTreeMap::new();
    for item in items {
        let obj = item.as_object()?;
        let name = obj.get("name")?.as_str()?;
        let duration = obj.get("duration")?.as_f64()?;
        if !duration.is_finite() || duration < 0.0 {
            return None;
        }
        *totals.entry(name.to_owned()).or_insert(0.0) += duration;
    }
    Some(totals)
}

fn find_json_array_end(slice: &str) -> Option<usize> {
    let mut depth = 0_usize;
    let mut in_string = false;
    let mut escaped = false;
    for (idx, ch) in slice.char_indices() {
        if in_string {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        match ch {
            '"' => in_string = true,
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(idx + 1);
                }
            }
            _ => {}
        }
    }
    None
}

async fn record_report(cwd: &Path, report_path: &Path) -> anyhow::Result<HistoryRecord> {
    let (tenths, units) = read_report_strict(report_path)?;
    let commit = git_short_commit(cwd).await;
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX));
    let record = HistoryRecord {
        timestamp,
        commit,
        total_secs: tenths_to_f64(tenths),
        top_crates: sorted_top_crates(&units),
    };
    let history_file = ensure_history_path_for_write(cwd)?;
    let mut file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&history_file)
        .with_context(|| format!("open {}", history_file.display()))?;
    let line = serde_json::to_string(&record)?;
    writeln!(file, "{line}").with_context(|| format!("write {}", history_file.display()))?;
    Ok(record)
}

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
        let mut file = OpenOptions::new().append(true).open(&history_path).unwrap();
        writeln!(file, "{{not valid json").unwrap();
        writeln!(
            file,
            r#"{{"timestamp":1,"commit":"","total_secs":1.0,"top_crates":[]}}"#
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
