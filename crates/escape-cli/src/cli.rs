//! Clap definitions for the `escape-agent` command line.

use std::path::PathBuf;

use clap::{Parser, Subcommand};

#[derive(Debug, Parser)]
#[command(
    name = "escape-agent",
    version,
    about = "Escape Agent AI coding agent & server"
)]
pub(crate) struct Cli {
    #[command(subcommand)]
    pub(crate) command: Option<Command>,
}

#[derive(Debug, Subcommand)]
pub(crate) enum Command {
    /// Execute a single prompt in the terminal and exit when the turn settles.
    Run {
        /// Prompt text to send to the agent (reads from stdin if omitted and piped).
        #[arg(trailing_var_arg = true)]
        prompt: Vec<String>,
        /// Model reference (`provider/id[#variant]`).
        #[arg(short, long)]
        model: Option<String>,
        /// Agent identifier (`build`, `plan`, etc.).
        #[arg(short, long)]
        agent: Option<String>,
        /// Working directory for the session.
        #[arg(short = 'C', long)]
        directory: Option<PathBuf>,
        /// Resume or target a specific session ID.
        #[arg(short, long)]
        session: Option<String>,
        /// SQLite database path (default: `<data>/escape.db` or `$ESCAPE_DB`).
        #[arg(long, env = "ESCAPE_DB")]
        db: Option<PathBuf>,
        /// Emit raw JSONL event envelopes to stdout instead of formatted text.
        #[arg(long)]
        json: bool,
        /// Prompt interactively on stderr before approving `permission.asked` requests (default: auto-approve).
        #[arg(long)]
        ask_permissions: bool,
    },
    /// Start an interactive multi-turn terminal chat session (default when no subcommand is given).
    Chat {
        /// Prompt interactively on stderr before approving `permission.asked` requests (default: auto-approve).
        #[arg(long)]
        ask_permissions: bool,
        /// Model reference (`provider/id[#variant]`).
        #[arg(short, long)]
        model: Option<String>,
        /// Agent identifier (`build`, `plan`, etc.).
        #[arg(short, long)]
        agent: Option<String>,
        /// Working directory for the session.
        #[arg(short = 'C', long)]
        directory: Option<PathBuf>,
        /// Resume or target a specific session ID.
        #[arg(short, long)]
        session: Option<String>,
        /// SQLite database path (default: `<data>/escape.db` or `$ESCAPE_DB`).
        #[arg(long, env = "ESCAPE_DB")]
        db: Option<PathBuf>,
    },
    /// Start the HTTP/SSE server.
    Serve {
        /// Interface to bind.
        #[arg(long, default_value = "127.0.0.1")]
        hostname: String,
        /// Port to bind; 0 picks an ephemeral port.
        #[arg(long, default_value_t = 4096)]
        port: u16,
        /// Password for HTTP Basic auth. Omit to disable authentication.
        #[arg(long, env = "ESCAPE_PASSWORD", hide_env_values = true)]
        password: Option<String>,
        /// Working directory served as the default location.
        #[arg(long)]
        directory: Option<PathBuf>,
        /// Directory containing the built web app (index.html, _assets).
        #[arg(long, env = "ESCAPE_WEB_DIST")]
        web_dist: Option<PathBuf>,
        /// Extra allowed CORS origin (repeatable).
        #[arg(long)]
        cors: Vec<String>,
        /// Register as a managed service and exit when the registration is lost.
        #[arg(long)]
        service: bool,
        /// SQLite database path (default: `<data>/escape.db` or `$ESCAPE_DB`).
        #[arg(long, env = "ESCAPE_DB")]
        db: Option<PathBuf>,
    },
    /// Read the managed-service registration written by `serve --service`.
    Service {
        #[command(subcommand)]
        command: ServiceCommand,
    },
    /// Authenticate providers and manage the Google Antigravity multi-account pool.
    Auth(AuthArgs),
    /// Expose deterministic Rust workspace tools over stdio MCP (`rmcp`) for human-driven IDE sessions.
    Mcp(McpOptions),
    /// Inspect, validate, and migrate Escape Agent configuration.
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Inspect and safely maintain the SQLite database (read-only by default).
    Db {
        #[command(subcommand)]
        command: DbCommand,
    },
    /// Inspect Rust toolchain, `RUSTC_WRAPPER` conflicts, project hygiene, config, and workspace manifest.
    Doctor {
        /// Project directory to inspect (defaults to current working directory).
        #[arg(short = 'C', long = "cwd")]
        cwd: Option<PathBuf>,
        /// Emit structured JSON output instead of formatted text.
        #[arg(long)]
        json: bool,
    },
    /// Inspect `target/` disk usage and stale crate versions (read-only).
    Clean {
        /// Perform read-only `target/` analysis (default behavior; never deletes files).
        #[arg(long)]
        analyze: bool,
        /// Project directory to inspect (defaults to current working directory).
        #[arg(short = 'C', long = "cwd")]
        cwd: Option<PathBuf>,
        /// Maximum number of largest artifacts to report (1..=1000).
        #[arg(long, default_value_t = 20)]
        top: usize,
        /// Emit structured JSON output instead of formatted text.
        #[arg(long)]
        json: bool,
    },
    /// Parse, diff, record, and trend Cargo build timing HTML reports.
    Timings {
        /// Project directory (defaults to current working directory).
        #[arg(short = 'C', long = "cwd")]
        cwd: Option<PathBuf>,
        /// Compare two Cargo timing HTML reports (`<base.html> <head.html>`).
        #[arg(long, num_args = 2, value_names = ["BASE", "HEAD"], conflicts_with_all = ["record", "trend"])]
        diff: Option<Vec<PathBuf>>,
        /// Fail with exit code 2 when total build time regresses by more than this percentage.
        #[arg(long, value_name = "PCT")]
        max_regression_pct: Option<String>,
        /// Append a Cargo timing HTML report to `.escape-agent/timings-history.jsonl`.
        #[arg(long, value_name = "FILE", conflicts_with_all = ["diff", "trend"])]
        record: Option<PathBuf>,
        /// Show recorded build timing trends from `.escape-agent/timings-history.jsonl`.
        #[arg(long, conflicts_with_all = ["diff", "record"])]
        trend: bool,
        /// Maximum number of trend entries to show (default: 20).
        #[arg(long, default_value_t = 20)]
        limit: usize,
        /// Maximum number of slowest crates to show in inspect mode (default: 15).
        #[arg(long, default_value_t = 15)]
        top: usize,
        /// Minimum crate duration in seconds for inspect mode (default: 0.0).
        #[arg(long, default_value_t = 0.0)]
        threshold_secs: f64,
        /// Emit structured JSON output instead of formatted text.
        #[arg(long)]
        json: bool,
    },
    /// Check, apply, or roll back self-updates from public GitHub Releases.
    Update {
        #[command(subcommand)]
        command: UpdateCommand,
    },
    /// Internal detached helper monitoring a newly swapped server binary.
    #[command(hide = true)]
    UpdateWatchdog {
        /// Path to `<data_dir>/update-state.json`.
        #[arg(long)]
        state: PathBuf,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum UpdateCommand {
    /// Show current version, update phase, backups, and quarantined releases.
    Status,
    /// Check public GitHub Releases (`escape-system/escape-agent`) using `ETag`.
    Check,
    /// Trigger an update via a running `escape-agent serve` instance.
    Apply {
        /// Optional release tag or version (defaults to latest release).
        #[arg(long)]
        version: Option<String>,
        /// Force reinstall or bypass quarantine.
        #[arg(long)]
        force: bool,
        /// Server base URL (overrides `--port`).
        #[arg(long)]
        url: Option<String>,
        /// Local server port.
        #[arg(long, default_value_t = 4096)]
        port: u16,
    },
    /// Restore the most recent binary and `web/dist` backup manually.
    Rollback,
    /// Remove a release version from the failed-health quarantine list.
    Unquarantine {
        /// Version string (e.g. `0.10.0` or `v0.10.0`).
        version: String,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum DbCommand {
    /// Report DB/WAL/event footprint, slim redundant events, vacuum, or rebuild FTS5.
    Doctor {
        /// SQLite database path (default: `<data>/escape.db` or `$ESCAPE_DB`).
        #[arg(long, env = "ESCAPE_DB")]
        db: Option<PathBuf>,
        /// Emit machine-readable JSON instead of human-readable text.
        #[arg(long)]
        json: bool,
        /// Run `PRAGMA wal_checkpoint(TRUNCATE)`.
        #[arg(long)]
        checkpoint: bool,
        /// Inspect (dry-run by default) or slim redundant tool/reasoning event bodies.
        #[arg(long)]
        slim_events: bool,
        /// Minimum payload size in bytes for `--slim-events`.
        #[arg(long, default_value_t = 4_096)]
        min_bytes: usize,
        /// Include non-idle sessions during `--slim-events`.
        #[arg(long)]
        include_active: bool,
        /// Actually write slimmed events (without `--apply`, `--slim-events` is dry-run).
        #[arg(long)]
        apply: bool,
        /// Reclaim freelist pages with `VACUUM` and run `PRAGMA optimize`.
        #[arg(long)]
        vacuum: bool,
        /// Rebuild the lightweight `session_message_fts` FTS5 search index.
        #[arg(long)]
        reindex_fts: bool,
        /// Deduplicate and deflate-compress oversized `metadata.files[*].patch` diffs (dry-run unless `--apply`).
        #[arg(long)]
        dedup_blobs: bool,
        /// Minimum byte length of a patch before deduplication/compression.
        #[arg(long, default_value_t = 1_024)]
        blob_min_bytes: usize,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum ConfigCommand {
    /// Print the active global config file path (`escape.jsonc`).
    Path,
    /// Show live effective configuration state and source attribution.
    Show {
        /// Print raw global config file text instead of effective state JSON.
        #[arg(long)]
        raw: bool,
    },
    /// Print the full Escape Agent configuration schema JSON.
    Schema,
    /// Validate a config file (defaults to global `escape.jsonc`).
    Check {
        #[arg(long)]
        file: Option<PathBuf>,
    },
    /// Non-destructively copy legacy `~/.config/opencode/` files into `~/.config/escape-agent/`.
    Migrate {
        /// Replace an existing `escape.jsonc` / copied file (backing up the prior copy).
        #[arg(long)]
        overwrite: bool,
    },
}

#[derive(Debug, clap::Args)]
pub(crate) struct McpOptions {
    /// Workspace root directory to serve (defaults to current working directory).
    #[arg(short = 'C', long)]
    pub(crate) directory: Option<PathBuf>,
    /// Expose read-only workspace inspection tools only (`read`, `glob`, `grep`, `code_intel`).
    #[arg(long)]
    pub(crate) read_only: bool,
    /// Disable direct workspace tools (`read`, `edit`, `shell`, ...) and expose runtime orchestration tools only.
    #[arg(long)]
    pub(crate) no_direct_tools: bool,
    /// Escape Agent session identifier (`ses_...`) bound to the runtime bridge.
    #[arg(long)]
    pub(crate) session: Option<String>,
    /// Private (`0600`) bridge JSON descriptor file connecting to the local `escape-agent serve` runtime.
    #[arg(long)]
    pub(crate) bridge_file: Option<PathBuf>,
    /// Explicit local `escape-agent serve` base URL for runtime bridge tools.
    #[arg(long)]
    pub(crate) server_url: Option<String>,
    /// Shell sandbox policy (`auto`, `bwrap`, `no-net`, `off`).
    #[arg(long, default_value = "auto")]
    pub(crate) sandbox: String,
}

#[derive(Debug, clap::Args)]
pub(crate) struct AuthArgs {
    /// Working directory for project-local `.escape-agent/antigravity.json`.
    #[arg(short = 'C', long, global = true)]
    pub(crate) directory: Option<PathBuf>,
    /// SQLite database path (default: `<data>/escape.db` or `$ESCAPE_DB`).
    #[arg(long, env = "ESCAPE_DB", global = true)]
    pub(crate) db: Option<PathBuf>,
    /// Emit structured JSON output instead of formatted text.
    #[arg(long, global = true)]
    pub(crate) json: bool,
    #[command(subcommand)]
    pub(crate) command: AuthCommand,
}

#[derive(Debug, Subcommand)]
pub(crate) enum AuthCommand {
    /// Sign in with Google Antigravity OAuth (multi-account) or store a provider API key.
    Login {
        /// Provider ID (`google`, `antigravity`, `openai`, `anthropic`, ...).
        #[arg(short, long, default_value = "google")]
        provider: String,
        /// Disable the localhost loopback callback server and enter the callback URL/code manually.
        #[arg(long)]
        no_browser: bool,
        /// Optional Google Cloud / Cloud Code Assist project ID override.
        #[arg(long)]
        project: Option<String>,
        /// Optional human label for this credential/account (e.g. `Work`, `Personal`).
        #[arg(short, long)]
        label: Option<String>,
        /// Optional authorization code or callback URL for manual completion.
        #[arg(long)]
        code: Option<String>,
        /// Explicit API key when authenticating a non-OAuth provider.
        #[arg(long, hide_env_values = true)]
        api_key: Option<String>,
        /// Explicitly opt into legacy consumer Antigravity OAuth (carries Article 6 `ToS` ban risk).
        #[arg(long)]
        allow_consumer_oauth: bool,
    },
    /// List stored credentials and Google Antigravity pool accounts.
    #[command(visible_alias = "ls")]
    List {
        /// Filter output by provider ID.
        #[arg(short, long)]
        provider: Option<String>,
    },
    /// Show Google Antigravity account pool status, active cursors, and cooldowns.
    Status {
        /// Refresh live quotas and upstream models before printing status.
        #[arg(long)]
        refresh: bool,
    },
    /// Show remaining quota across Claude and Gemini model groups.
    #[command(visible_alias = "quotas")]
    Quota {
        /// Read only locally cached quota snapshots instead of fetching upstream.
        #[arg(long)]
        cached: bool,
    },
    /// Set the active sticky Google Antigravity account by index, email, label, or token hash.
    Use { account: String },
    /// Re-enable a disabled or verification-flagged Google Antigravity account.
    Enable { account: String },
    /// Temporarily disable a Google Antigravity account from pool rotation.
    Disable { account: String },
    /// Remove a Google Antigravity account or stored `cred_` credential.
    #[command(visible_alias = "rm")]
    Remove { account: String },
    /// List or refresh Google Antigravity models (`google/antigravity-*`).
    Models {
        /// Query upstream Cloud Code Assist to discover models and update the local cache.
        #[arg(long)]
        refresh: bool,
    },
    /// Manage the ToS-safe official Antigravity ACP runtime (`agy acp`).
    Acp {
        #[command(subcommand)]
        command: AcpAuthCommand,
    },
}

#[derive(Debug, Subcommand)]
pub(crate) enum AcpAuthCommand {
    /// Show Antigravity ACP binary, sign-in, session, and install status.
    Status,
    /// Explicitly download, verify, and validate the official Antigravity CLI runtime.
    Install,
    /// Remove the managed Antigravity CLI runtime installation.
    Uninstall,
    /// Sign into the isolated Antigravity ACP profile.
    Login {
        /// Method (`oauth-personal`, `oauth-business`, `gemini-api-key`, `agent-platform`).
        #[arg(short, long, default_value = "oauth-personal")]
        method: String,
        /// Optional API key for `gemini-api-key` or `agent-platform`.
        #[arg(long, hide_env_values = true)]
        api_key: Option<String>,
        /// Optional Google authorization code or callback URL for remote sign-in.
        #[arg(long)]
        code: Option<String>,
        /// Google Cloud project id (`oauth-business` / `agent-platform`).
        #[arg(long)]
        project: Option<String>,
        /// Google Cloud location (`oauth-business` / `agent-platform`).
        #[arg(long)]
        location: Option<String>,
    },
    /// Sign out of the isolated Antigravity ACP profile and clear cached tokens.
    Logout,
    /// Explicitly query `agy usage --json` for active 5h and weekly quota windows.
    Usage,
}

#[derive(Debug, Subcommand)]
pub(crate) enum ServiceCommand {
    /// Print one registration field: `url`, `password`, `pid`, `id`, `version`.
    Get {
        #[arg(default_value = "url")]
        key: String,
    },
}

pub(crate) struct ServeOptions {
    pub(crate) hostname: String,
    pub(crate) port: u16,
    pub(crate) password: Option<String>,
    pub(crate) directory: Option<PathBuf>,
    pub(crate) web_dist: Option<PathBuf>,
    pub(crate) cors: Vec<String>,
    pub(crate) service_mode: bool,
    pub(crate) db: Option<PathBuf>,
}

pub(crate) struct RunOptions {
    pub(crate) prompt: Vec<String>,
    pub(crate) model: Option<String>,
    pub(crate) agent: Option<String>,
    pub(crate) directory: Option<PathBuf>,
    pub(crate) session: Option<String>,
    pub(crate) db: Option<PathBuf>,
    pub(crate) json: bool,
    pub(crate) ask_permissions: bool,
}

pub(crate) struct ChatOptions {
    pub(crate) model: Option<String>,
    pub(crate) agent: Option<String>,
    pub(crate) directory: Option<PathBuf>,
    pub(crate) session: Option<String>,
    pub(crate) db: Option<PathBuf>,
    pub(crate) ask_permissions: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn permissions_default_to_auto_approve_and_flag_opts_in() {
        let bare = Cli::try_parse_from(["escape-agent"]).unwrap();
        assert!(bare.command.is_none());

        let run_default = Cli::try_parse_from(["escape-agent", "run", "hi"]).unwrap();
        match run_default.command.unwrap() {
            Command::Run {
                ask_permissions, ..
            } => assert!(!ask_permissions),
            other => panic!("unexpected command: {other:?}"),
        }

        let run_ask =
            Cli::try_parse_from(["escape-agent", "run", "--ask-permissions", "hi"]).unwrap();
        match run_ask.command.unwrap() {
            Command::Run {
                ask_permissions, ..
            } => assert!(ask_permissions),
            other => panic!("unexpected command: {other:?}"),
        }

        let chat_default = Cli::try_parse_from(["escape-agent", "chat"]).unwrap();
        match chat_default.command.unwrap() {
            Command::Chat {
                ask_permissions, ..
            } => assert!(!ask_permissions),
            other => panic!("unexpected command: {other:?}"),
        }

        let chat_ask = Cli::try_parse_from(["escape-agent", "chat", "--ask-permissions"]).unwrap();
        match chat_ask.command.unwrap() {
            Command::Chat {
                ask_permissions, ..
            } => assert!(ask_permissions),
            other => panic!("unexpected command: {other:?}"),
        }

        let acp_usage =
            Cli::try_parse_from(["escape-agent", "auth", "--json", "acp", "usage"]).unwrap();
        match acp_usage.command.unwrap() {
            Command::Auth(auth_args) => {
                assert!(auth_args.json);
                assert!(matches!(
                    auth_args.command,
                    AuthCommand::Acp {
                        command: AcpAuthCommand::Usage
                    }
                ));
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn auth_subcommands_parse_antigravity_flags() {
        let login = Cli::try_parse_from([
            "escape-agent",
            "auth",
            "login",
            "--no-browser",
            "--project",
            "proj-1",
            "--label",
            "Work",
        ])
        .unwrap();
        match login.command.unwrap() {
            Command::Auth(args) => match args.command {
                AuthCommand::Login {
                    provider,
                    no_browser,
                    project,
                    label,
                    ..
                } => {
                    assert_eq!(provider, "google");
                    assert!(no_browser);
                    assert_eq!(project.as_deref(), Some("proj-1"));
                    assert_eq!(label.as_deref(), Some("Work"));
                }
                other => panic!("unexpected auth subcommand: {other:?}"),
            },
            other => panic!("unexpected command: {other:?}"),
        }

        let quota =
            Cli::try_parse_from(["escape-agent", "auth", "--json", "quota", "--cached"]).unwrap();
        match quota.command.unwrap() {
            Command::Auth(args) => {
                assert!(args.json);
                assert!(matches!(args.command, AuthCommand::Quota { cached: true }));
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let use_cmd =
            Cli::try_parse_from(["escape-agent", "auth", "use", "user@example.com"]).unwrap();
        match use_cmd.command.unwrap() {
            Command::Auth(args) => match args.command {
                AuthCommand::Use { account } => assert_eq!(account, "user@example.com"),
                other => panic!("unexpected auth subcommand: {other:?}"),
            },
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn mcp_subcommand_parses_read_only_and_sandbox_flags() {
        let parsed = Cli::try_parse_from([
            "escape-agent",
            "mcp",
            "-C",
            "/tmp/ws",
            "--read-only",
            "--sandbox",
            "no-net",
        ])
        .unwrap();
        match parsed.command.unwrap() {
            Command::Mcp(opts) => {
                assert_eq!(opts.directory, Some(PathBuf::from("/tmp/ws")));
                assert!(opts.read_only);
                assert!(!opts.no_direct_tools);
                assert!(opts.session.is_none());
                assert!(opts.bridge_file.is_none());
                assert!(opts.server_url.is_none());
                assert_eq!(opts.sandbox, "no-net");
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn mcp_subcommand_parses_bridge_and_orchestrator_flags() {
        let parsed = Cli::try_parse_from([
            "escape-agent",
            "mcp",
            "-C",
            "/tmp/ws",
            "--no-direct-tools",
            "--session",
            "ses_123",
            "--bridge-file",
            "/tmp/bridge.json",
        ])
        .unwrap();
        match parsed.command.unwrap() {
            Command::Mcp(opts) => {
                assert_eq!(opts.directory, Some(PathBuf::from("/tmp/ws")));
                assert!(!opts.read_only);
                assert!(opts.no_direct_tools);
                assert_eq!(opts.session.as_deref(), Some("ses_123"));
                assert_eq!(opts.bridge_file, Some(PathBuf::from("/tmp/bridge.json")));
                assert!(opts.server_url.is_none());
                assert_eq!(opts.sandbox, "auto");
            }
            other => panic!("unexpected command: {other:?}"),
        }
    }

    #[test]
    fn doctor_clean_and_timings_subcommands_parse() {
        let doctor = Cli::try_parse_from(["escape-agent", "doctor", "--json"]).unwrap();
        match doctor.command.unwrap() {
            Command::Doctor { cwd, json } => {
                assert!(cwd.is_none());
                assert!(json);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let clean = Cli::try_parse_from([
            "escape-agent",
            "clean",
            "--analyze",
            "--top",
            "10",
            "--json",
        ])
        .unwrap();
        match clean.command.unwrap() {
            Command::Clean {
                analyze, top, json, ..
            } => {
                assert!(analyze);
                assert_eq!(top, 10);
                assert!(json);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let diff = Cli::try_parse_from([
            "escape-agent",
            "timings",
            "--diff",
            "base.html",
            "head.html",
            "--max-regression-pct",
            "12.5",
            "--json",
        ])
        .unwrap();
        match diff.command.unwrap() {
            Command::Timings {
                diff,
                max_regression_pct,
                json,
                ..
            } => {
                assert_eq!(
                    diff,
                    Some(vec![PathBuf::from("base.html"), PathBuf::from("head.html")])
                );
                assert_eq!(max_regression_pct.as_deref(), Some("12.5"));
                assert!(json);
            }
            other => panic!("unexpected command: {other:?}"),
        }

        let record =
            Cli::try_parse_from(["escape-agent", "timings", "--record", "latest.html"]).unwrap();
        assert!(matches!(
            record.command.unwrap(),
            Command::Timings {
                record: Some(_),
                trend: false,
                ..
            }
        ));

        let trend =
            Cli::try_parse_from(["escape-agent", "timings", "--trend", "--limit", "5"]).unwrap();
        assert!(matches!(
            trend.command.unwrap(),
            Command::Timings {
                trend: true,
                limit: 5,
                ..
            }
        ));

        assert!(
            Cli::try_parse_from(["escape-agent", "timings", "--record", "a.html", "--trend",])
                .is_err()
        );
    }
}
