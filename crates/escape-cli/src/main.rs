//! `escape-agent` binary: serve the HTTP/SSE API and the web app.

mod antigravity_cmd;
mod auth;
mod bootstrap;
mod clean_cmd;
mod cli;
mod config_cmd;
mod db_cmd;
mod doctor_cmd;
mod job;
mod mcp_server;
mod net;
mod paths;
mod run;
mod scribe;
mod serve;
mod serve_restart;
mod service;
mod timings_cmd;
mod update;

use std::process::ExitCode;

use clap::Parser;
use escape_alloc::Yimalloc;
use tracing_subscriber::EnvFilter;

#[global_allocator]
static GLOBAL: Yimalloc = Yimalloc;

use crate::antigravity_cmd::run_auth;
use crate::auth::service_get;
use crate::cli::{ChatOptions, Cli, Command, RunOptions, ServeOptions, ServiceCommand};
use crate::mcp_server::run_mcp;
use crate::run::{run_chat, run_once};
use crate::serve::serve;
use crate::timings_cmd::TimingsOptions;

fn main() -> ExitCode {
    escape_alloc::configure_low_footprint();
    let workers = std::thread::available_parallelism().map_or(4, |count| count.get().min(8));
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .max_blocking_threads(32)
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(err) => {
            eprintln!("Error: {err}");
            return ExitCode::FAILURE;
        }
    };
    match runtime.block_on(async_main()) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("Error: {err:?}");
            ExitCode::FAILURE
        }
    }
}

async fn async_main() -> anyhow::Result<ExitCode> {
    let cli = Cli::parse();
    let default_level = match &cli.command {
        Some(Command::Serve { .. } | Command::Service { .. }) => "info",
        Some(
            Command::Run { .. }
            | Command::Chat { .. }
            | Command::Auth(_)
            | Command::Mcp { .. }
            | Command::Config { .. }
            | Command::Db { .. }
            | Command::Doctor { .. }
            | Command::Clean { .. }
            | Command::Timings { .. }
            | Command::Update { .. }
            | Command::UpdateWatchdog { .. },
        )
        | None => "warn",
    };
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new(default_level)),
        )
        .init();

    dispatch_command(cli.command).await
}

async fn dispatch_command(command: Option<Command>) -> anyhow::Result<ExitCode> {
    match command {
        Some(Command::Run {
            prompt,
            model,
            agent,
            directory,
            session,
            db,
            json,
            ask_permissions,
        }) => {
            run_once(RunOptions {
                prompt,
                model,
                agent,
                directory,
                session,
                db,
                json,
                ask_permissions,
            })
            .await?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Chat {
            model,
            agent,
            directory,
            session,
            db,
            ask_permissions,
        }) => {
            run_chat(ChatOptions {
                model,
                agent,
                directory,
                session,
                db,
                ask_permissions,
            })
            .await?;
            Ok(ExitCode::SUCCESS)
        }
        None => {
            run_chat(ChatOptions {
                model: None,
                agent: None,
                directory: None,
                session: None,
                db: None,
                ask_permissions: false,
            })
            .await?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Serve {
            hostname,
            port,
            password,
            directory,
            web_dist,
            cors,
            service,
            db,
        }) => {
            serve(ServeOptions {
                hostname,
                port,
                password,
                directory,
                web_dist,
                cors,
                service_mode: service,
                db,
            })
            .await?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Service {
            command: ServiceCommand::Get { key },
        }) => {
            service_get(&key)?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Auth(args)) => {
            run_auth(args).await?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Mcp(opts)) => {
            run_mcp(opts).await?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Config { command }) => config_cmd::run_config(command),
        Some(Command::Db { command }) => {
            db_cmd::run_db(command).await?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Doctor { cwd, json }) => doctor_cmd::run_doctor(cwd, json).await,
        Some(Command::Clean {
            analyze,
            cwd,
            top,
            json,
        }) => clean_cmd::run_clean(cwd, analyze, top, json),
        Some(Command::Timings {
            cwd,
            diff,
            max_regression_pct,
            record,
            trend,
            limit,
            top,
            threshold_secs,
            json,
        }) => {
            timings_cmd::run_timings(TimingsOptions {
                cwd,
                diff,
                max_regression_pct,
                record,
                trend,
                limit,
                top,
                threshold_secs,
                json,
            })
            .await
        }
        Some(Command::Update { command }) => {
            update::run_cli(command).await?;
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::UpdateWatchdog { state }) => {
            update::run_watchdog_cli(&state)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
