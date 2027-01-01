use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::actions::normalize_tool_name;

/// Best-effort direction classification for a detected network operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressDirection {
    Outbound,
    Inbound,
    Unknown,
}

impl EgressDirection {
    /// Stable wire/log label.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Outbound => "outbound",
            Self::Inbound => "inbound",
            Self::Unknown => "unknown",
        }
    }
}

/// One network destination extracted from a command or URL argument.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressDestination {
    pub kind: String,
    pub destination: String,
    pub domain: String,
}

/// Non-blocking telemetry report for one inspected tool call.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EgressReport {
    pub tool: String,
    pub direction: EgressDirection,
    pub destinations: Vec<EgressDestination>,
    /// Always `true`: egress detection is observational telemetry, not a sandbox boundary.
    pub telemetry_only: bool,
}

/// Classifies the primary network direction of a shell command or URL string.
#[must_use]
pub fn detect_egress_direction(command: &str) -> EgressDirection {
    let lower = command.to_ascii_lowercase();

    if has_command_phrase(&lower, "git", "push")
        || has_command_phrase(&lower, "git", "remote add")
        || has_command_phrase(&lower, "gh", "repo create")
        || has_command_phrase(&lower, "gh", "repo fork")
        || has_command_phrase(&lower, "npm", "publish")
        || has_command_phrase(&lower, "cargo", "publish")
        || has_command_phrase(&lower, "pip", "upload")
        || has_command_phrase(&lower, "twine", "upload")
        || has_command_phrase(&lower, "gem", "push")
        || has_command_phrase(&lower, "docker", "push")
        || has_command_phrase(&lower, "docker", "login")
    {
        return EgressDirection::Outbound;
    }

    if has_command_phrase(&lower, "git", "clone")
        || has_command_phrase(&lower, "git", "pull")
        || has_command_phrase(&lower, "git", "fetch")
        || has_command_phrase(&lower, "docker", "pull")
    {
        return EgressDirection::Inbound;
    }

    if is_curl_upload(command) || is_wget_upload(command) {
        return EgressDirection::Outbound;
    }

    if let Some(dir) = detect_scp_or_rsync_direction(command) {
        return dir;
    }

    if let Some(dir) = detect_cloud_storage_direction(command) {
        return dir;
    }

    if contains_command_bin(&lower, "ssh")
        || contains_command_bin(&lower, "nc")
        || contains_command_bin(&lower, "ncat")
        || contains_command_bin(&lower, "netcat")
        || contains_command_bin(&lower, "socat")
    {
        return EgressDirection::Outbound;
    }

    if contains_command_bin(&lower, "curl") || contains_command_bin(&lower, "wget") {
        return EgressDirection::Inbound;
    }

    EgressDirection::Unknown
}

/// Extracts network destinations (`http`/`https`/`ftp` URLs, git SSH remotes,
/// `s3://`/`gs://` buckets, `scp`/`rsync`, `ssh`, `docker push`/`login`,
/// `npm publish`/`cargo publish`, and generic network utilities).
#[must_use]
pub fn extract_egress_destinations(command: &str) -> Vec<EgressDestination> {
    let mut destinations = Vec::new();
    extract_urls(command, &mut destinations);
    extract_git_ssh_remotes(command, &mut destinations);
    extract_bucket_urls(
        command,
        "s3://",
        "s3_bucket",
        ".s3.amazonaws.com",
        &mut destinations,
    );
    extract_bucket_urls(
        command,
        "gs://",
        "gcs_bucket",
        ".storage.googleapis.com",
        &mut destinations,
    );
    extract_scp_or_rsync(command, &mut destinations);
    extract_ssh_targets(command, &mut destinations);
    extract_docker_targets(command, &mut destinations);
    extract_git_push_targets(command, &mut destinations);
    extract_generic_network(command, &mut destinations);

    if has_command_phrase(&command.to_ascii_lowercase(), "npm", "publish") {
        destinations.push(EgressDestination {
            kind: "package_publish".to_owned(),
            destination: "npm publish".to_owned(),
            domain: "registry.npmjs.org".to_owned(),
        });
    }
    if has_command_phrase(&command.to_ascii_lowercase(), "cargo", "publish") {
        destinations.push(EgressDestination {
            kind: "package_publish".to_owned(),
            destination: "cargo publish".to_owned(),
            domain: "crates.io".to_owned(),
        });
    }

    destinations
}

/// Inspects a tool call purely without blocking or mutating state.
#[must_use]
pub fn inspect_tool_egress(tool: &str, input: &Map<String, Value>) -> Option<EgressReport> {
    let normalized = normalize_tool_name(tool);
    let is_web = is_web_tool(normalized);
    let is_shell = is_shell_tool(normalized) || normalized == "job";
    if !is_shell && !is_web {
        return None;
    }
    let texts = extract_texts_for_inspection(normalized, input, is_web);
    if texts.is_empty() {
        return None;
    }

    let mut destinations = Vec::new();
    let mut seen = HashSet::new();
    let mut direction = EgressDirection::Unknown;
    for text in &texts {
        let cmd_dir = detect_egress_direction(text);
        direction = merge_direction(direction, cmd_dir);
        for dest in extract_egress_destinations(text) {
            if seen.insert(dest.destination.clone()) {
                destinations.push(dest);
            }
        }
    }
    if destinations.is_empty() {
        return None;
    }
    Some(EgressReport {
        tool: normalized.to_owned(),
        direction,
        destinations,
        telemetry_only: true,
    })
}

/// Emits non-blocking structured telemetry for detected network egress.
/// Always returns without denying or altering tool execution.
pub(crate) fn record_egress_telemetry(
    session_id: &str,
    tool: &str,
    input: &Map<String, Value>,
) -> Option<EgressReport> {
    let report = inspect_tool_egress(tool, input)?;
    for dest in &report.destinations {
        if report.direction == EgressDirection::Outbound {
            tracing::warn!(
                session_id = %session_id,
                security.event_type = "egress",
                security.action = "ALLOW_LOG",
                security.best_effort = true,
                security.sandbox_boundary = false,
                network.destination = %dest.destination,
                network.domain = %dest.domain,
                network.egress_kind = %dest.kind,
                network.direction = %report.direction.as_str(),
                tool.name = %report.tool,
                "best-effort outbound egress telemetry (not a sandbox boundary)"
            );
        } else {
            tracing::info!(
                session_id = %session_id,
                security.event_type = "egress",
                security.action = "ALLOW_LOG",
                security.best_effort = true,
                security.sandbox_boundary = false,
                network.destination = %dest.destination,
                network.domain = %dest.domain,
                network.egress_kind = %dest.kind,
                network.direction = %report.direction.as_str(),
                tool.name = %report.tool,
                "best-effort network egress telemetry (not a sandbox boundary)"
            );
        }
    }
    Some(report)
}

fn merge_direction(current: EgressDirection, next: EgressDirection) -> EgressDirection {
    match (current, next) {
        (EgressDirection::Outbound, _) | (_, EgressDirection::Outbound) => {
            EgressDirection::Outbound
        }
        (EgressDirection::Inbound, _) | (_, EgressDirection::Inbound) => EgressDirection::Inbound,
        _ => EgressDirection::Unknown,
    }
}

fn is_shell_tool(name: &str) -> bool {
    matches!(
        name,
        "shell" | "lane" | "bash" | "execute_command" | "run_command" | "terminal"
    ) || name.ends_with("__shell")
        || name.ends_with("__bash")
        || name.ends_with("__terminal")
}

fn is_web_tool(name: &str) -> bool {
    matches!(
        name,
        "webfetch" | "web_fetch" | "fetch" | "browser_navigate" | "http_request"
    ) || name.ends_with("__webfetch")
        || name.ends_with("__web_fetch")
        || name.ends_with("__fetch")
        || name.ends_with("__browser_navigate")
}

fn extract_texts_for_inspection(
    tool: &str,
    input: &Map<String, Value>,
    is_web: bool,
) -> Vec<String> {
    if is_web {
        return ["url", "uri", "endpoint"]
            .iter()
            .filter_map(|key| input.get(*key).and_then(Value::as_str).map(str::to_owned))
            .collect();
    }
    let mut texts = Vec::new();
    for key in ["command", "cmd", "script", "input"] {
        if let Some(value) = input.get(key).and_then(Value::as_str) {
            texts.push(value.to_owned());
        }
    }
    if tool == "job"
        && let Some(items) = input.get("commands").and_then(Value::as_array)
    {
        for item in items.iter().filter_map(Value::as_str) {
            texts.push(item.to_owned());
        }
    }
    texts
}

/// Splits a command string into top-level unquoted segments separated by `;`,
/// `|`, `&`, or newlines, skipping `#` comment segments.
fn command_segments(command: &str) -> Vec<&str> {
    let mut segments = Vec::new();
    let mut start = 0usize;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    let bytes = command.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if !in_single && !in_double && matches!(b, b';' | b'|' | b'&' | b'\n') {
            push_segment(&mut segments, &command[start..i]);
            start = i + 1;
        }
        i += 1;
    }
    push_segment(&mut segments, &command[start..]);
    segments
}

fn push_segment<'a>(out: &mut Vec<&'a str>, raw: &'a str) {
    let trimmed = raw.trim();
    if !trimmed.is_empty() && !trimmed.starts_with('#') {
        out.push(trimmed);
    }
}

fn segment_tokens(segment: &str) -> Vec<&str> {
    let mut tokens = segment.split_whitespace().peekable();
    // Skip leading `VAR=val` environment assignments and `env`/`sudo`.
    while let Some(tok) = tokens.peek().copied() {
        if tok == "env" || tok == "sudo" || (tok.contains('=') && !tok.starts_with('-')) {
            tokens.next();
        } else {
            break;
        }
    }
    tokens.collect()
}

fn bin_basename(token: &str) -> &str {
    token.rsplit('/').next().unwrap_or(token)
}

fn has_command_phrase(lower_command: &str, bin: &str, sub: &str) -> bool {
    let sub_parts: Vec<&str> = sub.split_whitespace().collect();
    command_segments(lower_command).into_iter().any(|seg| {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            return false;
        };
        if bin_basename(first) != bin {
            return false;
        }
        // Match subcommand tokens after skipping optional flags before it.
        let mut idx = 1usize;
        while idx < tokens.len() && tokens[idx].starts_with('-') {
            idx += 1;
        }
        tokens
            .get(idx..idx + sub_parts.len())
            .is_some_and(|slice| slice == sub_parts.as_slice())
    })
}

fn contains_command_bin(lower_command: &str, bin: &str) -> bool {
    command_segments(lower_command).into_iter().any(|seg| {
        segment_tokens(seg)
            .first()
            .is_some_and(|first| bin_basename(first) == bin)
    })
}

fn is_curl_upload(command: &str) -> bool {
    command_segments(command).into_iter().any(|seg| {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            return false;
        };
        if !bin_basename(first).eq_ignore_ascii_case("curl") {
            return false;
        }
        let mut iter = tokens.iter().skip(1).copied();
        while let Some(tok) = iter.next() {
            if matches!(
                tok,
                "-d" | "--data"
                    | "--data-raw"
                    | "--data-binary"
                    | "--data-urlencode"
                    | "--data-ascii"
                    | "--json"
                    | "-F"
                    | "--form"
                    | "--form-string"
                    | "-T"
                    | "--upload-file"
            ) || tok.starts_with("--data=")
                || tok.starts_with("--form=")
                || tok.starts_with("--upload-file=")
                || (tok.starts_with("-d") && tok.len() > 2 && !tok.starts_with("--"))
                || (tok.starts_with("-F") && tok.len() > 2 && !tok.starts_with("--"))
                || (tok.starts_with("-T") && tok.len() > 2 && !tok.starts_with("--"))
            {
                return true;
            }
            if tok == "-X" || tok == "--request" {
                if let Some(method) = iter.next()
                    && matches!(
                        method.to_ascii_uppercase().as_str(),
                        "POST" | "PUT" | "PATCH"
                    )
                {
                    return true;
                }
            } else if let Some(method) = tok
                .strip_prefix("-X")
                .or_else(|| tok.strip_prefix("--request="))
                && matches!(
                    method.to_ascii_uppercase().as_str(),
                    "POST" | "PUT" | "PATCH"
                )
            {
                return true;
            }
        }
        false
    })
}

fn is_wget_upload(command: &str) -> bool {
    command_segments(command).into_iter().any(|seg| {
        let tokens = segment_tokens(seg);
        if !tokens
            .first()
            .is_some_and(|first| bin_basename(first).eq_ignore_ascii_case("wget"))
        {
            return false;
        }
        tokens.iter().skip(1).any(|tok| {
            let lower = tok.to_ascii_lowercase();
            lower.starts_with("--post-data")
                || lower.starts_with("--post-file")
                || lower.starts_with("--body-data")
                || lower.starts_with("--body-file")
        })
    })
}
