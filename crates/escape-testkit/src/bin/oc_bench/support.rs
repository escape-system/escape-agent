use std::path::{Path, PathBuf};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, bail};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use reqwest::Client;
use serde_json::Value;

use super::{Args, Command, PASSWORD};

// --- HTTP ------------------------------------------------------------------

pub(super) fn build_client() -> anyhow::Result<Client> {
    Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(30))
        .build()
        .context("build bench HTTP client")
}

fn authorization() -> String {
    format!("Basic {}", BASE64.encode(format!("escape:{PASSWORD}")))
}

pub(super) async fn wait_info(client: &Client, url: &str, timeout: Duration) -> anyhow::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(response) = client
            .get(url)
            .header(reqwest::header::AUTHORIZATION, authorization())
            .send()
            .await
            && response.status().is_success()
        {
            return Ok(());
        }
        if Instant::now() >= deadline {
            bail!("{url} did not answer 200 within {timeout:?}");
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

pub(super) async fn get_json(client: &Client, url: &str) -> anyhow::Result<(bool, Value)> {
    let response = client
        .get(url)
        .header(reqwest::header::AUTHORIZATION, authorization())
        .send()
        .await
        .with_context(|| format!("GET {url}"))?;
    let status = response.status();
    let body: Value = response
        .json()
        .await
        .with_context(|| format!("decode JSON from {url} (status {status})"))?;
    Ok((status.is_success(), body))
}

// --- binary discovery ------------------------------------------------------

pub(super) fn resolve_binary(explicit: Option<&Path>) -> anyhow::Result<PathBuf> {
    if let Some(explicit) = explicit {
        if explicit.is_file() {
            return Ok(explicit.to_path_buf());
        }
        bail!("--binary {} is not a file", explicit.display());
    }
    let name = format!("escape-agent{}", std::env::consts::EXE_SUFFIX);
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Some(env) = std::env::var_os("ESCAPE_BENCH_BIN") {
        candidates.push(PathBuf::from(env));
    }
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        candidates.push(dir.join(&name));
    }
    if let Some(target) = std::env::var_os("CARGO_TARGET_DIR") {
        let target = PathBuf::from(target);
        candidates.push(target.join("release").join(&name));
        candidates.push(target.join("debug").join(&name));
    }
    candidates.push(PathBuf::from("target/release").join(&name));
    candidates.push(PathBuf::from("target/debug").join(&name));
    for candidate in &candidates {
        if candidate.is_file() {
            return Ok(candidate.clone());
        }
    }
    let tried = candidates
        .iter()
        .map(|path| path.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    bail!("could not find the `{name}` server binary; pass --binary <path> (tried: {tried})")
}

// --- helpers ---------------------------------------------------------------

pub(super) fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

#[allow(clippy::cast_precision_loss)]
pub(super) fn len_as_f64(len: usize) -> f64 {
    len as f64
}

#[allow(
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]
pub(super) fn percentile(values: &mut [f64], percent: f64) -> f64 {
    if values.is_empty() {
        return f64::NAN;
    }
    values.sort_by(f64::total_cmp);
    let rank = (percent / 100.0 * values.len() as f64).ceil() as usize;
    values[rank.saturating_sub(1).min(values.len() - 1)]
}

pub(super) fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}

// --- args ------------------------------------------------------------------

pub(super) const USAGE: &str = "\
oc-bench — performance gates from docs/15-performance.md

usage: oc-bench <startup|idle-rss|history|all> [options]

  --pid <PID>            measure an already-running server (idle-rss only)
  --binary <PATH>        server binary; default: sibling of this executable.
                         A relative path is resolved against the current
                         directory now, because the server is spawned inside
                         its own temp working directory
  --iterations <N>       warm startup/page samples (default 20)
  --idle-seconds <N>     idle time before the RSS sample (default 60)
  --messages <N>         transcript size for `history` (default 5000)
  -h, --help             print this help";

pub(super) fn parse_args(mut raw: impl Iterator<Item = String>) -> anyhow::Result<Args> {
    let mut args = Args::default();
    let mut command = None;
    while let Some(arg) = raw.next() {
        match arg.as_str() {
            "startup" => command = Some(Command::Startup),
            "idle-rss" | "rss" => command = Some(Command::IdleRss),
            "history" => command = Some(Command::History),
            "all" => command = Some(Command::All),
            "-h" | "--help" => command = Some(Command::Help),
            "--pid" => args.pid = Some(next_value(&mut raw, "--pid")?.parse()?),
            "--binary" | "-b" => {
                args.binary = Some(absolute(&next_value(&mut raw, "--binary")?)?);
            }
            "--iterations" => args.iterations = next_value(&mut raw, "--iterations")?.parse()?,
            "--idle-seconds" => {
                args.idle_seconds = next_value(&mut raw, "--idle-seconds")?.parse()?;
            }
            "--messages" => args.messages = next_value(&mut raw, "--messages")?.parse()?,
            other => bail!("unknown argument {other:?}"),
        }
    }
    args.command =
        command.context("missing command; expected startup, idle-rss, history or all")?;
    Ok(args)
}

fn next_value(raw: &mut impl Iterator<Item = String>, flag: &str) -> anyhow::Result<String> {
    raw.next().with_context(|| format!("{flag} needs a value"))
}

/// Resolve `path` against the current directory.
///
/// The server is spawned with its temp tree as the working directory, so a
/// relative `--binary` would otherwise be resolved there and fail with ENOENT.
pub(super) fn absolute(path: &str) -> anyhow::Result<PathBuf> {
    std::path::absolute(path).with_context(|| format!("resolve --binary {path}"))
}
