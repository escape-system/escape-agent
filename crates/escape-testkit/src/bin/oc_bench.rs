//! `oc-bench` — the performance gate binary promised by `docs/15-performance.md`.
//!
//! The document states that budgets are release gates measured by `oc-bench`
//! on a Release build. This binary is that gate. It measures the subset of the
//! budget table that is observable from outside the server process:
//!
//! | gate | budget | source |
//! |---|---|---|
//! | `startup.warm.listen_p95` | ≤ 200 ms | `docs/15-performance.md:11` |
//! | `startup.cold.spawn_to_info` | ≤ 1 s | `docs/15-performance.md:12` |
//! | `idle_rss.vmrss` | ≤ 60 MB | `docs/15-performance.md:13` |
//! | `history.page.p95` | ≤ 2 ms | `docs/15-performance.md:25` |
//! | `history.walk.p95` | ≤ 2 ms | `docs/15-performance.md:25` |
//!
//! The tool must tell the truth even about its own product: a measured value
//! above its documented budget is reported as `UNMET` and makes the process
//! exit non-zero. Budgets are never relaxed to turn a gate green.
//!
//! Usage:
//!
//! ```text
//! oc-bench <startup|idle-rss|history|all> [options]
//!
//!   --pid <PID>            measure an already-running server (idle-rss only)
//!   --binary <PATH>        server binary; default: sibling of this executable
//!   --iterations <N>       warm startup samples (default 20)
//!   --idle-seconds <N>     idle time before the RSS sample (default 60)
//!   --messages <N>         transcript size for `history` (default 5000)
//! ```

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

#[path = "oc_bench/measure.rs"]
mod measure;
#[path = "oc_bench/support.rs"]
mod support;

use measure::{measure_history, measure_idle_rss, measure_startup};
use support::{USAGE, parse_args, resolve_binary};

/// `docs/15-performance.md:11` — Listen→`/api/info` 200 (warm).
const BUDGET_STARTUP_WARM_MS: f64 = 200.0;
/// `docs/15-performance.md:12` — Listen→ready (cold, first run).
const BUDGET_STARTUP_COLD_MS: f64 = 1000.0;
/// `docs/15-performance.md:13` — Idle RSS, no session, no LSP, no plugins.
const BUDGET_IDLE_RSS_MB: f64 = 60.0;
/// `docs/15-performance.md:25` — History load per step.
const BUDGET_HISTORY_MS: f64 = 2.0;

const PASSWORD: &str = "oc-bench-password";
const SESSION_ID: &str = "ses_ocbenchhistory0000000000";
const PROJECT_ID: &str = "prj_ocbench";
const INFO_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Command {
    Startup,
    IdleRss,
    History,
    All,
    Help,
}

#[derive(Debug)]
struct Args {
    command: Command,
    pid: Option<u32>,
    binary: Option<PathBuf>,
    iterations: usize,
    idle_seconds: u64,
    messages: usize,
}

impl Default for Args {
    fn default() -> Self {
        Self {
            command: Command::Help,
            pid: None,
            binary: None,
            iterations: 20,
            idle_seconds: 60,
            messages: 5000,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Status {
    Pass,
    Unmet,
    Skip,
}

impl Status {
    fn label(self) -> &'static str {
        match self {
            Self::Pass => "PASS",
            Self::Unmet => "UNMET",
            Self::Skip => "SKIP",
        }
    }
}

#[derive(Debug)]
struct Metric {
    name: &'static str,
    value: f64,
    unit: &'static str,
    budget: f64,
    budget_unit: &'static str,
    source: &'static str,
    status: Status,
    detail: String,
}

impl Metric {
    fn gate(
        name: &'static str,
        value: f64,
        unit: &'static str,
        budget: f64,
        budget_unit: &'static str,
        source: &'static str,
        detail: String,
    ) -> Self {
        let status = if value > budget {
            Status::Unmet
        } else {
            Status::Pass
        };
        Self {
            name,
            value,
            unit,
            budget,
            budget_unit,
            source,
            status,
            detail,
        }
    }

    fn skip(
        name: &'static str,
        budget: f64,
        budget_unit: &'static str,
        source: &'static str,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            name,
            value: f64::NAN,
            unit: "",
            budget,
            budget_unit,
            source,
            status: Status::Skip,
            detail: detail.into(),
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args = match parse_args(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(error) => {
            eprintln!("oc-bench: {error}");
            eprintln!("try `oc-bench --help`");
            return ExitCode::from(2);
        }
    };
    if args.command == Command::Help {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }

    match run(args).await {
        Ok(metrics) => {
            print_report(&metrics);
            if metrics.iter().any(|metric| metric.status == Status::Unmet) {
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
        Err(error) => {
            eprintln!("oc-bench: {error:#}");
            ExitCode::from(2)
        }
    }
}

async fn run(args: Args) -> anyhow::Result<Vec<Metric>> {
    let mut metrics = Vec::new();
    match args.command {
        Command::Startup => {
            let binary = resolve_binary(args.binary.as_deref())?;
            metrics.extend(measure_startup(&binary, args.iterations).await?);
        }
        Command::IdleRss => {
            let binary = match args.pid {
                Some(_) => None,
                None => Some(resolve_binary(args.binary.as_deref())?),
            };
            metrics.extend(measure_idle_rss(binary.as_deref(), args.pid, args.idle_seconds).await?);
        }
        Command::History => {
            let binary = resolve_binary(args.binary.as_deref())?;
            metrics.extend(measure_history(&binary, args.messages, args.iterations).await?);
        }
        Command::All => {
            let binary = resolve_binary(args.binary.as_deref())?;
            println!(
                "oc-bench: server binary {} ({} bytes)\n",
                binary.display(),
                std::fs::metadata(&binary).map_or(0, |meta| meta.len())
            );
            metrics.extend(measure_startup(&binary, args.iterations).await?);
            metrics.extend(measure_idle_rss(Some(&binary), None, args.idle_seconds).await?);
            metrics.extend(measure_history(&binary, args.messages, args.iterations).await?);
        }
        Command::Help => {}
    }
    Ok(metrics)
}

// --- report ----------------------------------------------------------------

fn print_report(metrics: &[Metric]) {
    println!();
    println!(
        "{:<28} {:>12} {:>16} {:>24}  status",
        "metric", "measured", "budget", "source"
    );
    for metric in metrics {
        let measured = if metric.status == Status::Skip {
            "n/a".to_owned()
        } else {
            format!("{:.2} {}", metric.value, metric.unit)
        };
        let budget = format!("<= {:.0} {}", metric.budget, metric.budget_unit);
        println!(
            "{:<28} {:>12} {:>16} {:>24}  {}",
            metric.name,
            measured,
            budget,
            metric.source,
            metric.status.label()
        );
    }
    println!();
    for metric in metrics {
        if !metric.detail.is_empty() {
            println!("{:<28} {}", metric.name, metric.detail);
        }
    }
    let unmet = metrics
        .iter()
        .filter(|metric| metric.status == Status::Unmet)
        .count();
    if unmet == 0 {
        println!("\noc-bench: all measured gates pass");
    } else {
        println!(
            "\noc-bench: {unmet} measured gate(s) UNMET — the budgets are unchanged; the implementation has to catch up"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::measure::parse_kb;
    use super::support::{absolute, parse_args, percentile};

    #[test]
    fn binary_argument_is_absolutized() {
        let args = parse_args(
            ["idle-rss", "--binary", "target/release/escape-agent"]
                .into_iter()
                .map(str::to_owned),
        )
        .expect("parse idle-rss with relative --binary");
        let binary = args.binary.expect("binary is set");
        assert!(binary.is_absolute());
        assert!(binary.ends_with("target/release/escape-agent"));
        assert!(absolute("relative/path").expect("resolve").is_absolute());
    }

    #[test]
    fn percentile_uses_nearest_rank() {
        let mut values = vec![5.0, 1.0, 3.0, 2.0, 4.0];
        assert!((percentile(&mut values, 50.0) - 3.0).abs() < f64::EPSILON);
        assert!((percentile(&mut values, 95.0) - 5.0).abs() < f64::EPSILON);
        assert!((percentile(&mut values, 100.0) - 5.0).abs() < f64::EPSILON);
    }

    #[test]
    fn parses_proc_status_kibibytes() {
        assert_eq!(parse_kb("  1234 kB\n"), Some(1234.0));
        assert_eq!(parse_kb(""), None);
    }
}
