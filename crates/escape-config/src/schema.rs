//! Authoritative configuration schema metadata, deep-merge, validation, and
//! source-layer attribution for Escape Agent v2.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::{ConfigEntry, EntryKind};

/// Current Escape Agent config schema version.
pub const SCHEMA_VERSION: u32 = 1;

/// Canonical `$schema` identifier written into `escape.jsonc`.
pub const SCHEMA_URL: &str = "https://escape-agent.dev/schema/config-v1.json";

/// Schema section metadata for grouping settings in clients and UIs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSectionSchema {
    pub id: String,
    pub label: String,
    pub description: String,
    pub order: u32,
}

/// Allowed control / value kind for a schema field.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldKind {
    Bool,
    Integer,
    Number,
    String,
    Enum,
    Model,
    StringArray,
    Rules,
    Json,
}

/// Metadata for a single configurable setting key.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigFieldSchema {
    pub path: String,
    pub section: String,
    pub label: String,
    pub description: String,
    pub kind: FieldKind,
    pub default: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub min: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub options: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nullable: Option<bool>,
    pub hot_reload: bool,
    pub restart_required: bool,
}

/// Complete schema payload returned by `GET /api/config/schema`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConfigSchema {
    pub version: u32,
    pub schema_url: String,
    pub reload_mode: String,
    pub sections: Vec<ConfigSectionSchema>,
    pub fields: Vec<ConfigFieldSchema>,
}

/// Structured validation error tied to a dotted config path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidationIssue {
    pub path: String,
    pub message: String,
}

impl ValidationIssue {
    #[must_use]
    pub fn new(path: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            path: path.into(),
            message: message.into(),
        }
    }
}

fn sec(id: &str, label: &str, description: &str, order: u32) -> ConfigSectionSchema {
    ConfigSectionSchema {
        id: id.to_owned(),
        label: label.to_owned(),
        description: description.to_owned(),
        order,
    }
}

#[allow(clippy::too_many_arguments)]
fn field(
    path: &str,
    section: &str,
    label: &str,
    description: &str,
    kind: FieldKind,
    default: Value,
    min: Option<f64>,
    max: Option<f64>,
    options: Option<&[&str]>,
    nullable: bool,
) -> ConfigFieldSchema {
    ConfigFieldSchema {
        path: path.to_owned(),
        section: section.to_owned(),
        label: label.to_owned(),
        description: description.to_owned(),
        kind,
        default,
        min,
        max,
        options: options.map(|opts| opts.iter().map(|s| (*s).to_owned()).collect()),
        nullable: nullable.then_some(true),
        hot_reload: true,
        restart_required: false,
    }
}

/// Build the authoritative Escape Agent configuration schema.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn schema() -> ConfigSchema {
    let sections = vec![
        sec(
            "core",
            "Core & Defaults",
            "Primary model, default agent, shell, and runtime identity.",
            10,
        ),
        sec(
            "permissions",
            "Permissions & Safety",
            "Default tool permission mode, shell search policy, and ordered rules.",
            20,
        ),
        sec(
            "tools",
            "Tools & Search",
            "Gitignored/hidden visibility, read defaults, truncation, and sandbox knobs.",
            30,
        ),
        sec(
            "flags",
            "Execution Flags",
            "Complex orchestration level and Heavy whole-file defaults.",
            40,
        ),
        sec(
            "subagents",
            "Subagents",
            "Default worker model, spawn depth, concurrency, and timeout.",
            50,
        ),
        sec(
            "observer",
            "Observer",
            "Automated health judge, digest models, and nudge thresholds.",
            60,
        ),
        sec(
            "goal",
            "Goals",
            "Goal completion verification limits and stall caps.",
            70,
        ),
        sec(
            "lanes",
            "Job Lanes",
            "Concurrent execution limits per conveyor lane.",
            80,
        ),
        sec(
            "compaction",
            "Compaction",
            "Automatic context compaction thresholds and token budgets.",
            90,
        ),
        sec(
            "step_budget",
            "Step Budget",
            "Dynamic step limit extensions for long-running sessions.",
            100,
        ),
        sec(
            "runtime",
            "Runtime & IO",
            "Events persistence, file watcher ignores, media resizing, LSP, and MCP.",
            110,
        ),
    ];

    let fields = vec![
        // Core
        field(
            "model",
            "core",
            "Default Model",
            "Primary model reference (`provider/model[#variant]`).",
            FieldKind::Model,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        field(
            "default_agent",
            "core",
            "Default Agent",
            "Primary agent selected for new sessions.",
            FieldKind::String,
            json!("engineer"),
            None,
            None,
            None,
            false,
        ),
        field(
            "shell",
            "core",
            "Default Shell",
            "Shell executable used by tool calls and terminals.",
            FieldKind::String,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        field(
            "username",
            "core",
            "Username",
            "Display username reported in prompts and UI.",
            FieldKind::String,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        field(
            "timezone",
            "core",
            "Timezone",
            "IANA timezone string used for time context.",
            FieldKind::String,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        field(
            "automations",
            "core",
            "Automations",
            "Enable scheduled automations and background cron jobs.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "snapshots",
            "core",
            "Snapshots",
            "Enable file snapshots before mutations for safe revert.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "update",
            "core",
            "Updates",
            "Update check policy.",
            FieldKind::Enum,
            json!("notify"),
            None,
            None,
            Some(&["disable", "notify", "auto"]),
            false,
        ),
        field(
            "share",
            "core",
            "Sharing",
            "Session sharing behavior.",
            FieldKind::Enum,
            json!("manual"),
            None,
            None,
            Some(&["manual", "auto", "disabled"]),
            false,
        ),
        // Permissions
        field(
            "permissions_policy.default_effect",
            "permissions",
            "Default Permission",
            "Implicit decision when no rule matches (`allow` keeps everything open by default).",
            FieldKind::Enum,
            json!("allow"),
            None,
            None,
            Some(&["allow", "ask", "deny"]),
            false,
        ),
        field(
            "permissions_policy.shell_search_policy",
            "permissions",
            "Shell Search Policy",
            "Controls shell file/search commands (`ls`, `find`, `rg`, `grep`, `cat`, ...).",
            FieldKind::Enum,
            json!("allow"),
            None,
            None,
            Some(&["allow", "deny_readonly", "deny_all"]),
            false,
        ),
        field(
            "permissions",
            "permissions",
            "Permission Rules",
            "Ordered `{action, resource, effect}` rules evaluated last-match-wins.",
            FieldKind::Rules,
            json!([{"action": "*", "resource": "*", "effect": "allow"}]),
            None,
            None,
            None,
            false,
        ),
        // Tools & Search
        field(
            "tools.search.include_gitignored",
            "tools",
            "Include Gitignored Paths",
            "Allow `glob`, `grep`, and `/api/fs/find` to inspect gitignored files (e.g., `node_modules/`, `target/`) by default.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "tools.search.include_hidden",
            "tools",
            "Include Hidden Files",
            "Include dotfiles and hidden directories (`.git/` stays excluded) by default.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "tools.search.code_intel_include_gitignored",
            "tools",
            "Code Intel Indexes Gitignored",
            "Allow `code_intel` indexing to scan gitignored directories (uses more RAM/CPU on large repos).",
            FieldKind::Bool,
            json!(false),
            None,
            None,
            None,
            false,
        ),
        field(
            "tools.output.max_lines",
            "tools",
            "Output Max Lines",
            "Maximum lines returned before spilling tool output.",
            FieldKind::Integer,
            json!(2000),
            Some(10.0),
            Some(200_000.0),
            None,
            false,
        ),
        field(
            "tools.output.max_bytes",
            "tools",
            "Output Max Bytes",
            "Maximum bytes returned before spilling tool output.",
            FieldKind::Integer,
            json!(51_200),
            Some(1024.0),
            Some(10_485_760.0),
            None,
            false,
        ),
        field(
            "tools.read.whole_default",
            "tools",
            "Whole-File Read Default",
            "Return entire files from `read` without pagination unless `offset`/`limit` are passed.",
            FieldKind::Bool,
            json!(false),
            None,
            None,
            None,
            false,
        ),
        field(
            "tools.sandbox",
            "tools",
            "Shell Sandbox Mode",
            "Default shell isolation mode (`auto`, `bwrap`, `no-net`, `off`).",
            FieldKind::Enum,
            json!("auto"),
            None,
            None,
            Some(&["auto", "bwrap", "no-net", "off"]),
            true,
        ),
        field(
            "tools.scrub_secrets",
            "tools",
            "Scrub Secret Env Vars",
            "Strip known secret environment variables from shell tool subprocesses.",
            FieldKind::Bool,
            json!(false),
            None,
            None,
            None,
            false,
        ),
        field(
            "tools.writable_paths",
            "tools",
            "Extra Writable Paths",
            "Additional directory paths writable inside sandboxed shells.",
            FieldKind::StringArray,
            json!([]),
            None,
            None,
            None,
            false,
        ),
        // Execution Flags
        field(
            "flags.complex.enabled",
            "flags",
            "Complex Mode Default",
            "Enable multi-agent Complex mode by default for new sessions.",
            FieldKind::Bool,
            json!(false),
            None,
            None,
            None,
            false,
        ),
        field(
            "flags.complex.level",
            "flags",
            "Complex Level Default",
            "Default Complex orchestration tier (0..=4; level 4 unlocks `organizer`).",
            FieldKind::Integer,
            json!(0),
            Some(0.0),
            Some(4.0),
            None,
            false,
        ),
        field(
            "flags.heavy.enabled",
            "flags",
            "Heavy Subagent Enabled",
            "Allow spawning the whole-file `heavy` worker.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "flags.heavy.primary",
            "flags",
            "Heavy Primary Mode",
            "Promote primary sessions with direct reads (`full`/`readonly`) to whole-file read mode; in `orchestrator` mode hints class organizers to prefer `heavy` workers.",
            FieldKind::Bool,
            json!(false),
            None,
            None,
            None,
            false,
        ),
        field(
            "flags.rootTools",
            "flags",
            "Main Agent Tool Mode",
            "Root direct-tool access policy (`auto` from Complex level, `full`, `readonly`, or pure `orchestrator`).",
            FieldKind::Enum,
            json!("auto"),
            None,
            None,
            Some(&["auto", "full", "readonly", "orchestrator"]),
            true,
        ),
        field(
            "flags.foreman.enabled",
            "flags",
            "Foreman Enabled Override",
            "Enable multi-instance `foreman` conveyor supervisors (`null` = auto: off in Basic/L0, on in L1–L4).",
            FieldKind::Bool,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        // Subagents
        field(
            "subagents.foreman",
            "subagents",
            "Foreman Default",
            "Legacy default override for multi-instance `foreman` availability across sessions.",
            FieldKind::Bool,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        field(
            "subagents.default_model",
            "subagents",
            "Default Worker Model",
            "Model used by subagents when not explicitly overridden.",
            FieldKind::Model,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        field(
            "subagents.digest_model",
            "subagents",
            "Digest Model",
            "Model used to summarize completed subagent runs.",
            FieldKind::Model,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        field(
            "subagents.timeout_seconds",
            "subagents",
            "Timeout (seconds)",
            "Maximum wall time per subagent execution.",
            FieldKind::Integer,
            json!(600),
            Some(10.0),
            Some(86_400.0),
            None,
            false,
        ),
        field(
            "subagents.max_children_per_session",
            "subagents",
            "Max Children Per Session",
            "Maximum spawned subagents allowed under one session.",
            FieldKind::Integer,
            json!(8),
            Some(1.0),
            Some(512.0),
            None,
            false,
        ),
        field(
            "subagents.max_depth",
            "subagents",
            "Max Spawn Depth",
            "Maximum nested subagent depth when Complex mode does not override it.",
            FieldKind::Integer,
            json!(3),
            Some(1.0),
            Some(10.0),
            None,
            false,
        ),
        // Observer
        field(
            "observer.enabled",
            "observer",
            "Enable Observer",
            "Run the automated progress and anomaly observer.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "observer.model",
            "observer",
            "Observer Judge Model",
            "Model used for observer verdicts.",
            FieldKind::Model,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        field(
            "observer.digest_model",
            "observer",
            "Observer Digest Model",
            "Model used for observer transcript digests.",
            FieldKind::Model,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        field(
            "observer.escalation_model",
            "observer",
            "Observer Escalation Model",
            "Higher-tier model used for escalated observer judgments.",
            FieldKind::Model,
            Value::Null,
            None,
            None,
            None,
            true,
        ),
        field(
            "observer.nudge_max_chars",
            "observer",
            "Nudge Max Characters",
            "Maximum length of observer nudge messages.",
            FieldKind::Integer,
            json!(400),
            Some(80.0),
            Some(10_000.0),
            None,
            false,
        ),
        field(
            "observer.tick_ms",
            "observer",
            "Observer Tick (ms)",
            "Minimum interval between background observer evaluations.",
            FieldKind::Integer,
            json!(1000),
            Some(250.0),
            Some(300_000.0),
            None,
            false,
        ),
        // Goal
        field(
            "goal.max_rounds",
            "goal",
            "Goal Max Rounds",
            "Maximum verification/repair rounds before marking a goal blocked.",
            FieldKind::Integer,
            json!(100),
            Some(1.0),
            Some(1000.0),
            None,
            false,
        ),
        field(
            "goal.max_stalls",
            "goal",
            "Goal Max Stalls",
            "Maximum stalled iterations tolerated before pausing.",
            FieldKind::Integer,
            json!(5),
            Some(1.0),
            Some(100.0),
            None,
            false,
        ),
        // Lanes
        field(
            "lanes.cargo",
            "lanes",
            "Cargo Lane Concurrency",
            "Maximum parallel Rust/cargo jobs.",
            FieldKind::Integer,
            json!(1),
            Some(1.0),
            Some(32.0),
            None,
            false,
        ),
        field(
            "lanes.node",
            "lanes",
            "Node Lane Concurrency",
            "Maximum parallel Node/Bun build jobs.",
            FieldKind::Integer,
            json!(1),
            Some(1.0),
            Some(32.0),
            None,
            false,
        ),
        field(
            "lanes.network",
            "lanes",
            "Network Lane Concurrency",
            "Maximum parallel network-heavy jobs.",
            FieldKind::Integer,
            json!(4),
            Some(1.0),
            Some(64.0),
            None,
            false,
        ),
        field(
            "lanes.gpu",
            "lanes",
            "GPU Lane Concurrency",
            "Maximum parallel GPU jobs.",
            FieldKind::Integer,
            json!(1),
            Some(1.0),
            Some(16.0),
            None,
            false,
        ),
        field(
            "lanes.default",
            "lanes",
            "Default Lane Concurrency",
            "Maximum parallel jobs in unclassified lanes.",
            FieldKind::Integer,
            json!(8),
            Some(1.0),
            Some(128.0),
            None,
            false,
        ),
        // Compaction
        field(
            "compaction.auto",
            "compaction",
            "Auto Compaction",
            "Automatically compact session context near the token ceiling.",
            FieldKind::Bool,
            json!(false),
            None,
            None,
            None,
            false,
        ),
        field(
            "compaction.keep.tokens",
            "compaction",
            "Keep Recent Tokens",
            "Recent token tail preserved verbatim during compaction.",
            FieldKind::Integer,
            json!(15_000),
            Some(1000.0),
            Some(500_000.0),
            None,
            false,
        ),
        field(
            "compaction.buffer",
            "compaction",
            "Compaction Buffer",
            "Token buffer kept free under the ceiling.",
            FieldKind::Integer,
            json!(0),
            Some(0.0),
            Some(500_000.0),
            None,
            false,
        ),
        field(
            "compaction.ceiling_tokens",
            "compaction",
            "Ceiling Tokens",
            "Optional explicit token ceiling overriding the model limit.",
            FieldKind::Integer,
            Value::Null,
            Some(4000.0),
            Some(2_000_000.0),
            None,
            true,
        ),
        // Step budget
        field(
            "step_budget.enabled",
            "step_budget",
            "Dynamic Step Extension",
            "Allow bounded automatic step extensions when work is making progress.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "step_budget.base_steps",
            "step_budget",
            "Base Step Limit",
            "Initial step allowance per turn before requesting an extension.",
            FieldKind::Integer,
            json!(40),
            Some(5.0),
            Some(500.0),
            None,
            false,
        ),
        field(
            "step_budget.extension_steps",
            "step_budget",
            "Extension Size",
            "Extra steps granted per approved extension.",
            FieldKind::Integer,
            json!(25),
            Some(5.0),
            Some(250.0),
            None,
            false,
        ),
        field(
            "step_budget.max_total_steps",
            "step_budget",
            "Max Total Steps",
            "Hard ceiling across all extensions for a single turn.",
            FieldKind::Integer,
            json!(200),
            Some(10.0),
            Some(2000.0),
            None,
            false,
        ),
        // Self-Update (public GitHub Releases + exact resume)
        field(
            "updates.enabled",
            "updates",
            "Enable Update Checks",
            "Poll public GitHub Releases (escape-system/escape-agent) for new versions.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "updates.auto_update",
            "updates",
            "Auto-Update",
            "Automatically download, verify, stage, swap, and resume across new releases.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "updates.channel",
            "updates",
            "Release Channel",
            "Track stable releases or include prereleases.",
            FieldKind::String,
            json!("stable"),
            None,
            None,
            Some(&["stable", "prerelease"]),
            false,
        ),
        field(
            "updates.apply_policy",
            "updates",
            "Apply Policy",
            "Choose idle-only, idle-or-checkpoint exact resume, or notify-only updates.",
            FieldKind::String,
            json!("idle_or_checkpoint"),
            None,
            None,
            Some(&["idle_or_checkpoint", "idle_only", "notify_only"]),
            false,
        ),
        field(
            "updates.check_interval_seconds",
            "updates",
            "Check Interval (seconds)",
            "Seconds between conditional ETag GitHub Release checks (minimum 300).",
            FieldKind::Integer,
            json!(1800),
            Some(300.0),
            Some(86_400.0),
            None,
            false,
        ),
        field(
            "updates.drain_grace_seconds",
            "updates",
            "Drain Grace (seconds)",
            "Wait window for active turns/tools to settle before snapshotting for update.",
            FieldKind::Integer,
            json!(30),
            Some(0.0),
            Some(600.0),
            None,
            false,
        ),
        field(
            "updates.health_timeout_seconds",
            "updates",
            "Health Timeout (seconds)",
            "Watchdog deadline before automatic rollback to the previous release.",
            FieldKind::Integer,
            json!(60),
            Some(10.0),
            Some(600.0),
            None,
            false,
        ),
        field(
            "updates.keep_backups",
            "updates",
            "Keep Backups",
            "Number of timestamped binary/UI backup sets retained for rollback.",
            FieldKind::Integer,
            json!(2),
            Some(1.0),
            Some(10.0),
            None,
            false,
        ),
        // Runtime & IO
        field(
            "events.persist",
            "runtime",
            "Persist Events",
            "Write session events durably to SQLite.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "lsp_install",
            "runtime",
            "Auto-install LSP Servers",
            "Allow downloading missing language servers on demand.",
            FieldKind::Bool,
            json!(false),
            None,
            None,
            None,
            false,
        ),
        field(
            "watcher.ignore",
            "runtime",
            "Watcher Ignore Globs",
            "Additional glob patterns ignored by filesystem watchers.",
            FieldKind::StringArray,
            json!([]),
            None,
            None,
            None,
            false,
        ),
        field(
            "media.image.auto_resize",
            "runtime",
            "Auto-resize Images",
            "Resize oversized image attachments before sending to providers.",
            FieldKind::Bool,
            json!(true),
            None,
            None,
            None,
            false,
        ),
        field(
            "media.image.max_width",
            "runtime",
            "Image Max Width",
            "Maximum resized image width in pixels.",
            FieldKind::Integer,
            json!(2048),
            Some(128.0),
            Some(8192.0),
            None,
            false,
        ),
        field(
            "media.image.max_height",
            "runtime",
            "Image Max Height",
            "Maximum resized image height in pixels.",
            FieldKind::Integer,
            json!(2048),
            Some(128.0),
            Some(8192.0),
            None,
            false,
        ),
        field(
            "mcp.timeout",
            "runtime",
            "MCP Timeout (ms)",
            "Request timeout for MCP server calls.",
            FieldKind::Integer,
            json!(30_000),
            Some(1000.0),
            Some(600_000.0),
            None,
            false,
        ),
        field(
            "mcp.servers",
            "runtime",
            "MCP Servers",
            "Configured MCP server definitions (`stdio` / HTTP).",
            FieldKind::Json,
            json!({}),
            None,
            None,
            None,
            false,
        ),
    ];

    ConfigSchema {
        version: SCHEMA_VERSION,
        schema_url: SCHEMA_URL.to_owned(),
        reload_mode: "hot".to_owned(),
        sections,
        fields,
    }
}

/// Deep-merge `patch` into `target` in place.
///
/// - Objects merge recursively key-by-key.
/// - `Value::Null` removes the key from the target object.
/// - Arrays and scalars replace the previous value wholesale.
pub fn deep_merge(target: &mut Value, patch: &Value) {
    match (target, patch) {
        (Value::Object(t_map), Value::Object(p_map)) => {
            for (k, v) in p_map {
                if v.is_null() {
                    t_map.remove(k);
                } else if let Some(existing) = t_map.get_mut(k) {
                    if existing.is_object() && v.is_object() {
                        deep_merge(existing, v);
                    } else {
                        *existing = v.clone();
                    }
                } else {
                    t_map.insert(k.clone(), v.clone());
                }
            }
        }
        (t_val, p_val) => *t_val = p_val.clone(),
    }
}

/// Look up a dotted path (e.g. `"tools.search.include_gitignored"`).
#[must_use]
pub fn get_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut current = root;
    for part in path.split('.') {
        current = current.as_object()?.get(part)?;
    }
    Some(current)
}

/// Remove a dotted path from a JSON object, pruning empty intermediate objects.
pub fn remove_path(root: &mut Map<String, Value>, path: &str) -> bool {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return false;
    }
    remove_parts(root, &parts)
}

fn remove_parts(map: &mut Map<String, Value>, parts: &[&str]) -> bool {
    if parts.len() == 1 {
        return map.remove(parts[0]).is_some();
    }
    let Some(Value::Object(child)) = map.get_mut(parts[0]) else {
        return false;
    };
    let removed = remove_parts(child, &parts[1..]);
    if child.is_empty() {
        map.remove(parts[0]);
    }
    removed
}

/// Validate a config patch object against the known schema fields.
#[must_use]
pub fn validate_patch(patch: &Value) -> Vec<ValidationIssue> {
    let mut issues = Vec::new();
    let Some(root) = patch.as_object() else {
        issues.push(ValidationIssue::new(
            "$",
            "config patch must be a JSON object",
        ));
        return issues;
    };
    let def = schema();
    for field in &def.fields {
        let Some(value) = get_path(patch, &field.path) else {
            continue;
        };
        if value.is_null() {
            // `null` clears a key back to its default in PATCH semantics.
            continue;
        }
        if field.path == "mcp.timeout" && value.is_object() {
            validate_mcp_timeout_object(value, &mut issues);
            continue;
        }
        validate_field_value(field, value, &mut issues);
    }
    // Validate `permissions` object form if supplied.
    if let Some(Value::Object(perms)) = root.get("permissions") {
        if let Some(def_eff) = perms.get("default_effect")
            && !def_eff.is_null()
            && def_eff
                .as_str()
                .and_then(crate::permissions::Effect::parse)
                .is_none()
        {
            issues.push(ValidationIssue::new(
                "permissions.default_effect",
                "expected one of: allow, ask, deny",
            ));
        }
        if let Some(policy) = perms.get("shell_search_policy")
            && !policy.is_null()
            && policy
                .as_str()
                .and_then(crate::permissions::ShellSearchPolicy::parse)
                .is_none()
        {
            issues.push(ValidationIssue::new(
                "permissions.shell_search_policy",
                "expected one of: allow, deny_readonly, deny_all",
            ));
        }
        if let Some(rules) = perms.get("rules")
            && !rules.is_null()
        {
            validate_rules(rules, "permissions.rules", &mut issues);
        }
    }
    issues
}

fn validate_mcp_timeout_object(value: &Value, issues: &mut Vec<ValidationIssue>) {
    let Some(obj) = value.as_object() else {
        issues.push(ValidationIssue::new(
            "mcp.timeout",
            "expected a positive integer or { startup?, catalog?, execution? } object",
        ));
        return;
    };
    for (key, val) in obj {
        if val.is_null() {
            continue;
        }
        if !matches!(key.as_str(), "startup" | "catalog" | "execution") {
            issues.push(ValidationIssue::new(
                format!("mcp.timeout.{key}"),
                "expected one of: startup, catalog, execution",
            ));
            continue;
        }
        if val.as_u64().is_none_or(|n| n == 0) {
            issues.push(ValidationIssue::new(
                format!("mcp.timeout.{key}"),
                "expected a positive integer",
            ));
        }
    }
}

fn validate_field_value(
    field: &ConfigFieldSchema,
    value: &Value,
    issues: &mut Vec<ValidationIssue>,
) {
    match field.kind {
        FieldKind::Bool => {
            if !value.is_boolean() {
                issues.push(ValidationIssue::new(&field.path, "expected a boolean"));
            }
        }
        FieldKind::Integer => {
            #[allow(clippy::cast_precision_loss)]
            let Some(num) = value
                .as_i64()
                .map(|n| n as f64)
                .or_else(|| value.as_u64().map(|n| n as f64))
            else {
                issues.push(ValidationIssue::new(&field.path, "expected an integer"));
                return;
            };
            check_bounds(field, num, issues);
        }
        FieldKind::Number => {
            let Some(num) = value.as_f64() else {
                issues.push(ValidationIssue::new(&field.path, "expected a number"));
                return;
            };
            check_bounds(field, num, issues);
        }
        FieldKind::String => {
            if !value.is_string() {
                issues.push(ValidationIssue::new(&field.path, "expected a string"));
            }
        }
        FieldKind::Model => {
            let valid_str = value.as_str().is_some_and(|s| !s.trim().is_empty());
            let valid_obj = value.as_object().is_some_and(|obj| {
                obj.get("providerID")
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty())
                    && obj
                        .get("model")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty())
                    && obj
                        .get("variant")
                        .is_none_or(|v| v.is_null() || v.as_str().is_some())
            });
            if !valid_str && !valid_obj {
                issues.push(ValidationIssue::new(
                    &field.path,
                    "expected a model ref string or { providerID, model, variant? } object",
                ));
            }
        }
        FieldKind::Enum => {
            let Some(text) = value.as_str() else {
                issues.push(ValidationIssue::new(
                    &field.path,
                    "expected a string enum value",
                ));
                return;
            };
            if let Some(options) = &field.options
                && !options.iter().any(|opt| opt == text)
            {
                issues.push(ValidationIssue::new(
                    &field.path,
                    format!("expected one of: {}", options.join(", ")),
                ));
            }
        }
        FieldKind::StringArray => {
            if !value
                .as_array()
                .is_some_and(|items| items.iter().all(Value::is_string))
            {
                issues.push(ValidationIssue::new(
                    &field.path,
                    "expected an array of strings",
                ));
            }
        }
        FieldKind::Rules => {
            validate_rules(value, &field.path, issues);
        }
        FieldKind::Json => {
            if !value.is_object() {
                issues.push(ValidationIssue::new(&field.path, "expected a JSON object"));
            }
        }
    }
}

fn check_bounds(field: &ConfigFieldSchema, num: f64, issues: &mut Vec<ValidationIssue>) {
    if let Some(min) = field.min
        && num < min
    {
        issues.push(ValidationIssue::new(
            &field.path,
            format!("value must be >= {min}"),
        ));
    }
    if let Some(max) = field.max
        && num > max
    {
        issues.push(ValidationIssue::new(
            &field.path,
            format!("value must be <= {max}"),
        ));
    }
}

fn validate_rules(value: &Value, path: &str, issues: &mut Vec<ValidationIssue>) {
    let Some(items) = value.as_array() else {
        issues.push(ValidationIssue::new(
            path,
            "expected an array of permission rules",
        ));
        return;
    };
    for (idx, item) in items.iter().enumerate() {
        let Some(obj) = item.as_object() else {
            issues.push(ValidationIssue::new(
                format!("{path}[{idx}]"),
                "rule must be an object with action, resource, effect",
            ));
            continue;
        };
        if obj
            .get("action")
            .is_none_or(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
        {
            issues.push(ValidationIssue::new(
                format!("{path}[{idx}].action"),
                "non-empty string required",
            ));
        }
        if obj
            .get("resource")
            .is_none_or(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
        {
            issues.push(ValidationIssue::new(
                format!("{path}[{idx}].resource"),
                "non-empty string required",
            ));
        }
        if obj
            .get("effect")
            .and_then(Value::as_str)
            .and_then(crate::permissions::Effect::parse)
            .is_none()
        {
            issues.push(ValidationIssue::new(
                format!("{path}[{idx}].effect"),
                "expected one of: allow, ask, deny",
            ));
        }
    }
}

/// Attribute every schema field to its winning source layer (`default` | `global` | `env` | `project` | `system`).
#[must_use]
pub fn compute_sources(
    entries: &[ConfigEntry],
    global_dir: &std::path::Path,
    system_dir: &std::path::Path,
) -> BTreeMap<String, String> {
    let def = schema();
    let mut sources = BTreeMap::new();
    for field in &def.fields {
        sources.insert(field.path.clone(), "default".to_owned());
    }
    let global_key = crate::discovery::path_key(global_dir);
    let system_key = crate::discovery::path_key(system_dir);

    for entry in entries {
        if entry.kind != EntryKind::Document {
            continue;
        }
        let layer = match entry.path.as_deref() {
            None => "env",
            Some(path) => {
                let key = crate::discovery::path_key(std::path::Path::new(path));
                if key.starts_with(&system_key) {
                    "system"
                } else if key.starts_with(&global_key) {
                    "global"
                } else {
                    "project"
                }
            }
        };
        for field in &def.fields {
            if get_path(&entry.info, &field.path).is_some() {
                sources.insert(field.path.clone(), layer.to_owned());
            }
        }
    }
    sources
}

/// Build an effective view merging schema defaults underneath the normalized `merged` document.
#[must_use]
pub fn effective_with_defaults(merged: &Value) -> Value {
    let mut base = Value::Object(Map::new());
    for field in &schema().fields {
        set_path(&mut base, &field.path, field.default.clone());
    }
    deep_merge(&mut base, merged);
    base
}

fn set_path(root: &mut Value, path: &str, value: Value) {
    let parts: Vec<&str> = path.split('.').filter(|s| !s.is_empty()).collect();
    if parts.is_empty() {
        return;
    }
    let mut current = root;
    for part in &parts[..parts.len() - 1] {
        if !current.is_object() {
            *current = Value::Object(Map::new());
        }
        let map = current.as_object_mut().expect("object guaranteed");
        current = map
            .entry((*part).to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    if let Some(map) = current.as_object_mut() {
        map.insert(parts[parts.len() - 1].to_owned(), value);
    }
}

/// Parse a JSONC string and validate it against the Escape Agent config schema.
pub fn validate_jsonc_str(text: &str) -> Result<Vec<ValidationIssue>, String> {
    let value = crate::jsonc::parse_jsonc(text).map_err(|err| format!("invalid JSONC: {err}"))?;
    Ok(validate_patch(&value))
}

/// Collect dotted top-level / leaf keys that changed between two JSON values.
#[must_use]
pub fn diff_keys(before: &Value, after: &Value) -> Vec<String> {
    let mut changed = Vec::new();
    collect_diff("", before, after, &mut changed);
    changed.sort();
    changed.dedup();
    changed
}

fn collect_diff(prefix: &str, before: &Value, after: &Value, out: &mut Vec<String>) {
    if before == after {
        return;
    }
    match (before, after) {
        (Value::Object(b), Value::Object(a)) => {
            for (k, v) in b {
                let path = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                match a.get(k) {
                    Some(av) => collect_diff(&path, v, av, out),
                    None => out.push(path),
                }
            }
            for k in a.keys() {
                if !b.contains_key(k) {
                    let path = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    out.push(path);
                }
            }
        }
        _ => {
            if !prefix.is_empty() {
                out.push(prefix.to_owned());
            }
        }
    }
}
