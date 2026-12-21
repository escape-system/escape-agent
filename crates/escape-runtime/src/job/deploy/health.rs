//! Service health gate (`command` and/or HTTP `url`) with retries/timeout.

use std::path::Path;
use std::time::Duration;

use escape_config::ServiceHealth;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio_util::sync::CancellationToken;

use super::process::run_shell;

/// Runs the configured health gate with bounded retries and backoff.
#[allow(clippy::too_many_lines)]
pub(super) async fn run_health_gate(
    health: &ServiceHealth,
    cwd: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let timeout_ms = health.timeout_ms_or_default().max(1);
    let attempts = health.retries_or_default().max(1);
    let mut last_error = String::new();
    for attempt in 0..attempts {
        if cancel.is_cancelled() {
            return Err("deploy cancelled".to_owned());
        }
        match check_once(health, cwd, timeout_ms, cancel).await {
            Ok(()) => return Ok(()),
            Err(error) => last_error = error,
        }
        if attempt + 1 < attempts {
            let backoff = (250_u64.saturating_mul(1_u64 << attempt.min(5))).min(5_000);
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(backoff)) => {}
                () = cancel.cancelled() => return Err("deploy cancelled".to_owned()),
            }
        }
    }
    Err(format!(
        "health gate failed after {attempts} attempt(s): {last_error}"
    ))
}

async fn check_once(
    health: &ServiceHealth,
    cwd: &Path,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> Result<(), String> {
    if let Some(command) = health
        .command
        .as_deref()
        .map(str::trim)
        .filter(|command| !command.is_empty())
    {
        run_shell(command, cwd, None, timeout_ms, cancel)
            .await
            .map_err(|error| format!("health command failed: {error}"))?;
    }
    if let Some(url) = health
        .url
        .as_deref()
        .map(str::trim)
        .filter(|url| !url.is_empty())
    {
        check_http_url(url, timeout_ms, cancel)
            .await
            .map_err(|error| format!("health URL `{url}` failed: {error}"))?;
    }
    Ok(())
}

#[allow(clippy::too_many_lines)]
async fn check_http_url(
    url: &str,
    timeout_ms: u64,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let (scheme, rest) = url
        .split_once("://")
        .ok_or_else(|| "health URL must start with http://".to_owned())?;
    if !scheme.eq_ignore_ascii_case("http") {
        return Err(format!("unsupported health URL scheme `{scheme}`"));
    }
    let (authority, path) = match rest.split_once('/') {
        Some((authority, path)) => (authority, format!("/{path}")),
        None => (rest, "/".to_owned()),
    };
    if authority.is_empty() {
        return Err("health URL is missing a host".to_owned());
    }
    let (host, port) = parse_authority(authority)?;
    let request = format!("GET {path} HTTP/1.1\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    let operation = async {
        let mut addresses = tokio::net::lookup_host((host.as_str(), port))
            .await
            .map_err(|error| format!("resolve host: {error}"))?;
        let address = addresses
            .next()
            .ok_or_else(|| "no address resolved for host".to_owned())?;
        let mut stream = TcpStream::connect(address)
            .await
            .map_err(|error| format!("connect: {error}"))?;
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|error| format!("write: {error}"))?;
        let mut buf = [0_u8; 1024];
        let mut total = 0_usize;
        loop {
            if total == buf.len() {
                break;
            }
            let read = stream
                .read(&mut buf[total..])
                .await
                .map_err(|error| format!("read: {error}"))?;
            if read == 0 {
                break;
            }
            total += read;
            if buf[..total].windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let text = String::from_utf8_lossy(&buf[..total]);
        let line = text.lines().next().unwrap_or("");
        let mut parts = line.split_whitespace();
        let version = parts.next().unwrap_or("");
        if !version.starts_with("HTTP/") {
            return Err(format!("invalid HTTP response `{}`", line.trim()));
        }
        let code: u16 = parts
            .next()
            .ok_or_else(|| format!("invalid HTTP status line `{}`", line.trim()))?
            .parse()
            .map_err(|_| format!("invalid HTTP status line `{}`", line.trim()))?;
        if (200..400).contains(&code) {
            Ok(())
        } else {
            Err(format!("unexpected HTTP status {code}"))
        }
    };
    let deadline = Duration::from_millis(timeout_ms.max(1));
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err("deploy cancelled".to_owned()),
        result = tokio::time::timeout(deadline, operation) => match result {
            Ok(result) => result,
            Err(_) => Err(format!("timed out after {timeout_ms} ms")),
        },
    }
}

fn parse_authority(authority: &str) -> Result<(String, u16), String> {
    if let Some(rest) = authority.strip_prefix('[') {
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| "invalid IPv6 authority".to_owned())?;
        let port = match tail.strip_prefix(':') {
            Some(port) if !port.is_empty() => port
                .parse::<u16>()
                .map_err(|_| "invalid health URL port".to_owned())?,
            _ => 80,
        };
        if host.is_empty() {
            return Err("health URL host must not be empty".to_owned());
        }
        return Ok((host.to_owned(), port));
    }
    if let Some((host, port)) = authority.rsplit_once(':') {
        let port = port
            .parse::<u16>()
            .map_err(|_| "invalid health URL port".to_owned())?;
        if host.is_empty() || port == 0 {
            return Err("invalid health URL authority".to_owned());
        }
        return Ok((host.to_owned(), port));
    }
    Ok((authority.to_owned(), 80))
}
