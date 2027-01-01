use std::collections::{BTreeMap, BTreeSet};
use std::fs;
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
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&history_file)
        .await
        .with_context(|| format!("open {}", history_file.display()))?;
    let line = serde_json::to_string(&record)?;
    tokio::io::AsyncWriteExt::write_all(&mut file, format!("{line}\n").as_bytes())
        .await
        .with_context(|| format!("write {}", history_file.display()))?;
    tokio::io::AsyncWriteExt::flush(&mut file)
        .await
        .with_context(|| format!("flush {}", history_file.display()))?;
    Ok(record)
}
