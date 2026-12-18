use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, bail};
use escape_store::{NewMessage, NewSession, Store};
use escape_testkit::{ServerHarness, TestConfig};
use reqwest::Client;
use serde_json::{Value, json};

use super::support::{build_client, get_json, len_as_f64, millis, now_ms, percentile, wait_info};
use super::{
    BUDGET_HISTORY_MS, BUDGET_IDLE_RSS_MB, BUDGET_STARTUP_COLD_MS, BUDGET_STARTUP_WARM_MS,
    INFO_TIMEOUT, Metric, PASSWORD, PROJECT_ID, SESSION_ID,
};

// --- startup ---------------------------------------------------------------

pub(super) async fn measure_startup(
    binary: &Path,
    iterations: usize,
) -> anyhow::Result<Vec<Metric>> {
    let client = build_client()?;
    let config = TestConfig::new().with_env("ESCAPE_SERVER_PASSWORD", PASSWORD);

    // Warm: the same data directory is reused, so migrations and the config
    // cache are already in place. Each sample restarts the real process.
    let mut harness = ServerHarness::prepare(binary, config.clone())?;
    let mut listen_ms = Vec::with_capacity(iterations);
    let mut spawn_ms = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        harness.stop().await;
        let started = Instant::now();
        harness.launch().await?;
        let listen = started.elapsed();
        let info = format!("{}/api/info", harness.base_url());
        wait_info(&client, &info, INFO_TIMEOUT).await?;
        let ready = started.elapsed();
        listen_ms.push(millis(ready) - millis(listen));
        spawn_ms.push(millis(ready));
    }
    harness.stop().await;

    // Cold: a fresh temp tree per sample; includes migrations and DB creation.
    let cold = {
        let mut fresh = ServerHarness::prepare(binary, config)?;
        let started = Instant::now();
        fresh.launch().await?;
        let listen = started.elapsed();
        let info = format!("{}/api/info", fresh.base_url());
        wait_info(&client, &info, INFO_TIMEOUT).await?;
        let ready = started.elapsed();
        fresh.stop().await;
        (millis(ready), millis(ready) - millis(listen))
    };

    let warm_p50 = percentile(&mut listen_ms, 50.0);
    let warm_p95 = percentile(&mut listen_ms, 95.0);
    let spawn_p95 = percentile(&mut spawn_ms, 95.0);
    Ok(vec![
        Metric::gate(
            "startup.warm.listen_p95",
            warm_p95,
            "ms",
            BUDGET_STARTUP_WARM_MS,
            "ms",
            "docs/15-performance.md:11",
            format!(
                "{iterations} warm restarts of one temp data dir; listen→info p50 {warm_p50:.2} ms; spawn→info p95 {spawn_p95:.2} ms"
            ),
        ),
        Metric::gate(
            "startup.cold.spawn_to_info",
            cold.0,
            "ms",
            BUDGET_STARTUP_COLD_MS,
            "ms",
            "docs/15-performance.md:12",
            format!(
                "fresh data dir, first run; listen→info {:.2} ms of it (gated value is stricly stricter: it includes process exec and migrations)",
                cold.1
            ),
        ),
    ])
}

// --- idle RSS --------------------------------------------------------------

pub(super) async fn measure_idle_rss(
    binary: Option<&Path>,
    pid: Option<u32>,
    idle_seconds: u64,
) -> anyhow::Result<Vec<Metric>> {
    if !cfg!(target_os = "linux") {
        return Ok(vec![Metric::skip(
            "idle_rss.vmrss",
            BUDGET_IDLE_RSS_MB,
            "MB",
            "docs/15-performance.md:13",
            "VmRSS sampling reads /proc/<pid>/status; only implemented on Linux",
        )]);
    }

    let (pid, harness) = if let Some(pid) = pid {
        (pid, None)
    } else {
        let binary = binary.context("idle-rss needs a server binary or --pid")?;
        let harness = ServerHarness::start(binary, TestConfig::new()).await?;
        let pid = harness.pid().context("running server has no process id")?;
        (pid, Some(harness))
    };

    tokio::time::sleep(Duration::from_secs(idle_seconds)).await;
    let (rss_mb, peak_mb) = read_vmrss(pid)?;
    if let Some(mut harness) = harness {
        harness.stop().await;
    }

    Ok(vec![Metric::gate(
        "idle_rss.vmrss",
        rss_mb,
        "MB",
        BUDGET_IDLE_RSS_MB,
        "MB",
        "docs/15-performance.md:13",
        format!(
            "pid {pid} after {idle_seconds}s idle, no session, no LSP, no plugins; VmHWM (peak) {peak_mb:.1} MB"
        ),
    )])
}

fn read_vmrss(pid: u32) -> anyhow::Result<(f64, f64)> {
    let path = format!("/proc/{pid}/status");
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {path} (pid {pid})"))?;
    let mut rss_kb = None;
    let mut hwm_kb = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            rss_kb = parse_kb(rest);
        }
        if let Some(rest) = line.strip_prefix("VmHWM:") {
            hwm_kb = parse_kb(rest);
        }
    }
    let rss_kb = rss_kb.with_context(|| format!("{path} has no VmRSS line"))?;
    Ok((rss_kb / 1024.0, hwm_kb.unwrap_or(rss_kb) / 1024.0))
}

pub(super) fn parse_kb(raw: &str) -> Option<f64> {
    raw.split_whitespace().next()?.parse::<f64>().ok()
}

// --- history ---------------------------------------------------------------

pub(super) async fn measure_history(
    binary: &Path,
    messages: usize,
    iterations: usize,
) -> anyhow::Result<Vec<Metric>> {
    let client = build_client()?;
    let config = TestConfig::new().with_env("ESCAPE_SERVER_PASSWORD", PASSWORD);
    let mut harness = ServerHarness::prepare(binary, config)?;
    seed_history(harness.db_path(), harness.directory(), messages).await?;
    harness.launch().await?;
    let base = harness.base_url().to_owned();
    wait_info(&client, &format!("{base}/api/info"), INFO_TIMEOUT).await?;

    let first_page = format!("{base}/api/session/{SESSION_ID}/message?limit=50&order=asc");
    // Warm the page path once so the sample is not the first SQLite read.
    let (status, _) = get_json(&client, &first_page).await?;
    if !status {
        bail!("first history page request failed");
    }

    let walk = walk_history(&client, &base).await?;
    let mut page_ms = Vec::with_capacity(iterations);
    for _ in 0..iterations {
        let started = Instant::now();
        let (ok, _) = get_json(&client, &first_page).await?;
        let elapsed = started.elapsed();
        if !ok {
            bail!("history page request failed while sampling");
        }
        page_ms.push(millis(elapsed));
    }
    harness.stop().await;

    let page_p50 = percentile(&mut page_ms, 50.0);
    let page_p95 = percentile(&mut page_ms, 95.0);
    let walk_p95 = percentile(&mut walk.timings.clone(), 95.0);
    let walk_mean = walk.timings.iter().sum::<f64>() / len_as_f64(walk.timings.len()).max(1.0);
    Ok(vec![
        Metric::gate(
            "history.page.p95",
            page_p95,
            "ms",
            BUDGET_HISTORY_MS,
            "ms",
            "docs/15-performance.md:25",
            format!(
                "{messages}-message transcript, 50-row page over HTTP; {iterations} samples, p50 {page_p50:.2} ms"
            ),
        ),
        Metric::gate(
            "history.walk.p95",
            walk_p95,
            "ms",
            BUDGET_HISTORY_MS,
            "ms",
            "docs/15-performance.md:25",
            format!(
                "{} pages of 50 rows walked with the `next` cursor; mean {walk_mean:.2} ms per page",
                walk.pages
            ),
        ),
    ])
}

struct Walk {
    pages: usize,
    timings: Vec<f64>,
}

async fn walk_history(client: &Client, base: &str) -> anyhow::Result<Walk> {
    let mut timings = Vec::new();
    let mut pages = 0usize;
    let mut cursor: Option<String> = None;
    loop {
        let url = match &cursor {
            Some(cursor) => format!(
                "{base}/api/session/{SESSION_ID}/message?limit=50&order=asc&cursor={cursor}"
            ),
            None => format!("{base}/api/session/{SESSION_ID}/message?limit=50&order=asc"),
        };
        let started = Instant::now();
        let (ok, body) = get_json(client, &url).await?;
        timings.push(millis(started.elapsed()));
        if !ok {
            bail!("history page request failed: {body}");
        }
        pages += 1;
        let items = body
            .get("data")
            .and_then(Value::as_array)
            .map_or(0, Vec::len);
        if items == 0 {
            break;
        }
        cursor = body
            .pointer("/cursor/next")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if cursor.is_none() {
            break;
        }
        if pages > 10_000 {
            bail!("history pagination did not terminate after {pages} pages");
        }
    }
    Ok(Walk { pages, timings })
}

async fn seed_history(db: &Path, directory: &Path, messages: usize) -> anyhow::Result<()> {
    let started = Instant::now();
    {
        let store = Store::open(db)
            .await
            .with_context(|| format!("open bench database {}", db.display()))?;
        let created = now_ms();
        store
            .create_session(NewSession {
                id: SESSION_ID.to_owned(),
                parent_id: None,
                project_id: PROJECT_ID.to_owned(),
                directory: directory.to_string_lossy().into_owned(),
                title: Some("oc-bench history".to_owned()),
                agent: None,
                model: None,
                metadata: None,
                permissions: None,
                time_created: created,
            })
            .await
            .context("create bench session")?;
        for index in 0..messages {
            let kind = if index % 2 == 0 { "user" } else { "assistant" };
            let text = format!(
                "bench message {index} {}",
                "lorem ipsum dolor sit amet ".repeat(8)
            );
            let body = json!({
                "role": kind,
                "content": [{"type": "text", "text": text}],
            });
            store
                .append_message(NewMessage {
                    id: format!("msg_ocbench{index:08}"),
                    session_id: SESSION_ID.to_owned(),
                    kind: kind.to_owned(),
                    data: body,
                    time_created: created + i64::try_from(index).unwrap_or_default(),
                })
                .await
                .with_context(|| format!("append bench message {index}"))?;
        }
    }
    println!(
        "oc-bench: seeded {messages} messages into {} in {:.1}s",
        db.display(),
        started.elapsed().as_secs_f64()
    );
    Ok(())
}
