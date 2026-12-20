//! `escape-agent db` maintenance and diagnostics subcommand.

use std::path::PathBuf;

use anyhow::Context;
use escape_store::{DedupOptions, SlimOptions, Store, inspect_db_file};

use crate::cli::DbCommand;
use crate::paths::default_db_path;

fn format_mib(bytes: u64) -> String {
    let mib_x100 = bytes.saturating_mul(100) / (1024 * 1024);
    format!("{}.{:02} MiB", mib_x100 / 100, mib_x100 % 100)
}

#[allow(
    clippy::struct_excessive_bools,
    reason = "mirrors clap CLI flags for db doctor"
)]
#[derive(Debug)]
pub(crate) struct DbDoctorOptions {
    pub(crate) db: Option<PathBuf>,
    pub(crate) json: bool,
    pub(crate) checkpoint: bool,
    pub(crate) slim_events: bool,
    pub(crate) min_bytes: usize,
    pub(crate) include_active: bool,
    pub(crate) apply: bool,
    pub(crate) vacuum: bool,
    pub(crate) reindex_fts: bool,
    pub(crate) dedup_blobs: bool,
    pub(crate) blob_min_bytes: usize,
}

pub(crate) async fn run_db(command: DbCommand) -> anyhow::Result<()> {
    let DbCommand::Doctor {
        db,
        json,
        checkpoint,
        slim_events,
        min_bytes,
        include_active,
        apply,
        vacuum,
        reindex_fts,
        dedup_blobs,
        blob_min_bytes,
    } = command;
    run_doctor(DbDoctorOptions {
        db,
        json,
        checkpoint,
        slim_events,
        min_bytes,
        include_active,
        apply,
        vacuum,
        reindex_fts,
        dedup_blobs,
        blob_min_bytes,
    })
    .await
}

#[allow(
    clippy::too_many_lines,
    reason = "sequential CLI maintenance steps with matching JSON and text reports"
)]
async fn run_doctor(opts: DbDoctorOptions) -> anyhow::Result<()> {
    let path = match opts.db {
        Some(path) => path,
        None => default_db_path(),
    };
    let mutates =
        opts.checkpoint || opts.slim_events || opts.vacuum || opts.reindex_fts || opts.dedup_blobs;
    if !mutates {
        let stats = inspect_db_file(&path)
            .with_context(|| format!("inspect database read-only: {}", path.display()))?;
        if opts.json {
            println!("{}", serde_json::to_string_pretty(&stats)?);
        } else {
            print_stats(&stats);
        }
        return Ok(());
    }

    let store = Store::open(&path).await.with_context(|| {
        format!(
            "open database for maintenance: {} (stop any running escape-agent server first)",
            path.display()
        )
    })?;
    let mut report = serde_json::Map::new();
    let before = store.doctor().await?;
    if !opts.json {
        print_stats(&before);
    }
    report.insert("before".to_owned(), serde_json::to_value(&before)?);

    if opts.slim_events {
        let slim = store
            .slim_redundant_events(SlimOptions {
                min_bytes: opts.min_bytes,
                apply: opts.apply,
                only_idle: !opts.include_active,
            })
            .await?;
        if !opts.json {
            let mode = if slim.applied { "applied" } else { "dry-run" };
            println!(
                "slim-events ({mode}): candidates={} slimmed={} saved={} ({} -> {})",
                slim.candidates,
                slim.slimmed,
                format_mib(slim.saved_bytes),
                format_mib(slim.bytes_before),
                format_mib(slim.bytes_after),
            );
            if !slim.applied && slim.candidates > 0 {
                println!("  re-run with `--slim-events --apply --vacuum` to reclaim disk space.");
            }
        }
        report.insert("slimEvents".to_owned(), serde_json::to_value(&slim)?);
    }
    if opts.dedup_blobs {
        let dedup = store
            .dedup_message_patches(DedupOptions {
                min_bytes: opts.blob_min_bytes,
                apply: opts.apply,
            })
            .await?;
        if !opts.json {
            let mode = if dedup.applied { "applied" } else { "dry-run" };
            println!(
                "dedup-blobs ({mode}): scanned={} updated={} patches={} unique_blobs={} saved={} ({} -> {})",
                dedup.messages_scanned,
                dedup.messages_updated,
                dedup.patches_deduped,
                dedup.unique_blobs_added,
                format_mib(dedup.saved_bytes),
                format_mib(dedup.raw_bytes),
                format_mib(dedup.stored_bytes),
            );
            if !dedup.applied && dedup.patches_deduped > 0 {
                println!("  re-run with `--dedup-blobs --apply --vacuum` to reclaim disk space.");
            }
        }
        report.insert("dedupBlobs".to_owned(), serde_json::to_value(&dedup)?);
    }
    if opts.reindex_fts {
        let fts = store.reindex_message_fts().await?;
        if !opts.json {
            println!(
                "reindex-fts: indexed={} skipped={}",
                fts.indexed, fts.skipped
            );
        }
        report.insert("reindexFts".to_owned(), serde_json::to_value(&fts)?);
    }
    if opts.checkpoint {
        let (busy, log, checkpointed) = store.checkpoint().await?;
        if !opts.json {
            println!("checkpoint: busy={busy} log_frames={log} checkpointed={checkpointed}");
        }
        report.insert(
            "checkpoint".to_owned(),
            serde_json::json!({
                "busy": busy,
                "logFrames": log,
                "checkpointed": checkpointed,
            }),
        );
    }
    if opts.vacuum {
        store.vacuum().await?;
        if !opts.json {
            println!("vacuum: completed (+ PRAGMA optimize)");
        }
        report.insert("vacuum".to_owned(), serde_json::Value::Bool(true));
    }

    let after = store.doctor().await?;
    if opts.json {
        report.insert("after".to_owned(), serde_json::to_value(&after)?);
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else if opts.apply || opts.vacuum || opts.checkpoint || opts.reindex_fts {
        println!(
            "after: db={} wal={} freelist={} fts_rows={}",
            format_mib(after.db_bytes),
            format_mib(after.wal_bytes),
            after.freelist_count,
            after.fts_count,
        );
    }
    Ok(())
}

fn print_stats(stats: &escape_store::DbStats) {
    println!("Database: {} (SQLite {})", stats.path, stats.sqlite_version);
    println!(
        "  file={}  wal={}  shm={}  pages={} ({} B/page)  freelist={}",
        format_mib(stats.db_bytes),
        format_mib(stats.wal_bytes),
        format_mib(stats.shm_bytes),
        stats.page_count,
        stats.page_size,
        stats.freelist_count,
    );
    println!(
        "  sessions={}  messages={} ({})  events={} ({})  fts_rows={}",
        stats.session_count,
        stats.message_count,
        format_mib(stats.message_payload_bytes),
        stats.event_count,
        format_mib(stats.event_payload_bytes),
        stats.fts_count,
    );
    if !stats.top_event_types.is_empty() {
        println!("  top event types:");
        for item in &stats.top_event_types {
            println!(
                "    {:32} {:7} rows  {}",
                item.event_type,
                item.count,
                format_mib(item.bytes),
            );
        }
    }
    if stats.event_payload_bytes > 50 * 1024 * 1024 {
        println!(
            "  hint: run `escape-agent db doctor --slim-events` (dry-run) to inspect duplicate event savings."
        );
    }
    if stats.freelist_count > 1_000 {
        println!("  hint: run `escape-agent db doctor --vacuum` to reclaim free pages.");
    }
    if stats.fts_count == 0 && stats.message_count > 0 {
        println!(
            "  hint: run `escape-agent db doctor --reindex-fts` to populate fast FTS5 message search."
        );
    }
}
