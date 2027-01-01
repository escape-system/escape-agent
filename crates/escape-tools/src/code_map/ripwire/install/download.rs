
fn validate_endpoint_url(raw: &str, allow_loopback_http: bool) -> Result<Url, RipwireInstallError> {
    let url = Url::parse(raw).map_err(|e| {
        RipwireInstallError::new("invalid_url", format!("invalid ripwire release URL: {e}"))
    })?;
    let host = url.host_str().unwrap_or("");
    match url.scheme() {
        "https" => {
            if !allow_loopback_http
                && !ALLOWED_GITHUB_HOSTS
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(host))
            {
                return Err(RipwireInstallError::new(
                    "disallowed_host",
                    format!("disallowed ripwire release host: {}", redact_url(raw)),
                ));
            }
            Ok(url)
        }
        "http" if allow_loopback_http && is_loopback_host(host) => Ok(url),
        _ => Err(RipwireInstallError::new(
            "insecure_url",
            format!(
                "refusing insecure non-HTTPS ripwire release URL: {}",
                redact_url(raw)
            ),
        )),
    }
}

fn is_loopback_host(host: &str) -> bool {
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    unbracketed.eq_ignore_ascii_case("localhost")
        || unbracketed == "127.0.0.1"
        || unbracketed == "::1"
}

fn url_origin(url: &Url) -> (String, String, Option<u16>) {
    (
        url.scheme().to_ascii_lowercase(),
        url.host_str().unwrap_or("").to_ascii_lowercase(),
        url.port_or_known_default(),
    )
}

/// Strips userinfo, query string, and fragment from URLs surfaced in error messages.
pub(super) fn redact_url(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return raw.split(['?', '#']).next().unwrap_or(raw).to_owned();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

async fn resolve_latest_version(
    client: &Client,
    latest_api_url: &str,
    cancel: Option<&CancellationToken>,
) -> String {
    let req = client
        .get(latest_api_url)
        .header("Accept", "application/vnd.github+json");
    let resp = send_cancellable(req, cancel).await;
    let Ok(Ok(response)) = resp else {
        return RIPWIRE_PINNED_VERSION.to_owned();
    };
    if !response.status().is_success() {
        return RIPWIRE_PINNED_VERSION.to_owned();
    }
    let Ok(body) = read_bytes_cancellable(response, cancel, 256 * 1024).await else {
        return RIPWIRE_PINNED_VERSION.to_owned();
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
        return RIPWIRE_PINNED_VERSION.to_owned();
    };
    parsed
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tag| is_safe_version_tag(tag))
        .map_or_else(|| RIPWIRE_PINNED_VERSION.to_owned(), ToOwned::to_owned)
}

fn is_safe_version_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
}

async fn fetch_sha256_sidecar(
    client: &Client,
    sha_url: &str,
    asset_name: &str,
    cancel: Option<&CancellationToken>,
) -> Result<String, RipwireInstallError> {
    let mut retries = 0_u32;
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(RipwireInstallError::cancelled());
        }
        let sent = send_cancellable(client.get(sha_url), cancel).await;
        let response = match sent {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                if retries >= MAX_DOWNLOAD_RETRIES {
                    return Err(RipwireInstallError::new(
                        "checksum_missing",
                        format!(
                            "failed to fetch SHA-256 sidecar {}: {err}",
                            redact_url(sha_url)
                        ),
                    ));
                }
                retries += 1;
                cancellable_sleep(retry_delay(retries), cancel).await?;
                continue;
            }
            Err(cancel_err) => return Err(cancel_err),
        };
        let status = response.status();
        if !status.is_success() {
            if is_transient_status(status) && retries < MAX_DOWNLOAD_RETRIES {
                retries += 1;
                cancellable_sleep(retry_delay(retries), cancel).await?;
                continue;
            }
            return Err(RipwireInstallError::new(
                "checksum_missing",
                format!(
                    "SHA-256 sidecar {} returned HTTP {status}; refusing unverified install",
                    redact_url(sha_url)
                ),
            ));
        }
        let body = read_bytes_cancellable(response, cancel, MAX_SIDECAR_BYTES).await?;
        let text = std::str::from_utf8(&body).map_err(|_| {
            RipwireInstallError::new("checksum_malformed", "SHA-256 sidecar is not valid UTF-8")
        })?;
        return parse_sha256_sidecar(text, asset_name);
    }
}

pub(super) fn parse_sha256_sidecar(
    text: &str,
    expected_asset_name: &str,
) -> Result<String, RipwireInstallError> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| {
            RipwireInstallError::new("checksum_malformed", "SHA-256 sidecar is empty")
        })?;
    let mut parts = line.split_whitespace();
    let hex = parts.next().unwrap_or("");
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RipwireInstallError::new(
            "checksum_malformed",
            format!("SHA-256 sidecar digest is malformed for {expected_asset_name}"),
        ));
    }
    if let Some(raw_name) = parts.next() {
        let cleaned = raw_name.trim_start_matches('*');
        let base = cleaned.rsplit(['/', '\\']).next().unwrap_or(cleaned);
        if !base.is_empty() && base != expected_asset_name {
            return Err(RipwireInstallError::new(
                "checksum_malformed",
                format!(
                    "SHA-256 sidecar filename `{base}` does not match asset `{expected_asset_name}`"
                ),
            ));
        }
    }
    Ok(hex.to_ascii_lowercase())
}

#[allow(clippy::too_many_lines)]
async fn download_resumable(
    client: &Client,
    url: &str,
    part_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<(), RipwireInstallError> {
    let mut file_bytes = match tokio::fs::metadata(part_path).await {
        Ok(meta) if meta.len() <= MAX_RIPWIRE_ARCHIVE_BYTES => meta.len(),
        Ok(_) => {
            let _ = tokio::fs::remove_file(part_path).await;
            0
        }
        Err(_) => 0,
    };
    let mut retries = 0_u32;
    let mut resets = 0_u32;

    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(RipwireInstallError::cancelled());
        }
        let mut req = client.get(url);
        if file_bytes > 0 {
            req = req.header("Range", format!("bytes={file_bytes}-"));
        }

        let response = match send_cancellable(req, cancel).await {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                if retries >= MAX_DOWNLOAD_RETRIES {
                    return Err(RipwireInstallError::new(
                        "download_failed",
                        format!(
                            "failed downloading {} after {retries} retries: {err}",
                            redact_url(url)
                        ),
                    ));
                }
                retries += 1;
                cancellable_sleep(retry_delay(retries), cancel).await?;
                continue;
            }
            Err(cancel_err) => return Err(cancel_err),
        };

        let status = response.status();
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            if resets >= MAX_RANGE_RESETS {
                let _ = tokio::fs::remove_file(part_path).await;
                return Err(RipwireInstallError::new(
                    "download_failed",
                    format!(
                        "server repeatedly returned HTTP 416 for {}",
                        redact_url(url)
                    ),
                ));
            }
            resets += 1;
            file_bytes = 0;
            let _ = tokio::fs::remove_file(part_path).await;
            continue;
        }

        if !status.is_success() && status != StatusCode::PARTIAL_CONTENT {
            if is_transient_status(status) && retries < MAX_DOWNLOAD_RETRIES {
                retries += 1;
                cancellable_sleep(retry_delay(retries), cancel).await?;
                continue;
            }
            return Err(RipwireInstallError::new(
                "download_failed",
                format!("downloading {} failed with HTTP {status}", redact_url(url)),
            ));
        }

        if file_bytes > 0 && status == StatusCode::OK {
            // Server ignored Range header; discard partial file and restart from byte 0.
            file_bytes = 0;
            let _ = tokio::fs::remove_file(part_path).await;
        } else if file_bytes > 0 && status == StatusCode::PARTIAL_CONTENT {
            let valid_range = response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range)
                .is_some_and(|(start, total)| {
                    start == file_bytes && total.is_none_or(|t| t <= MAX_RIPWIRE_ARCHIVE_BYTES)
                });
            if !valid_range {
                if resets >= MAX_RANGE_RESETS {
                    let _ = tokio::fs::remove_file(part_path).await;
                    return Err(RipwireInstallError::new(
                        "download_failed",
                        format!("invalid Content-Range response for {}", redact_url(url)),
                    ));
                }
                resets += 1;
                file_bytes = 0;
                let _ = tokio::fs::remove_file(part_path).await;
                continue;
            }
        }

        if let Some(len) = response.content_length()
            && file_bytes.saturating_add(len) > MAX_RIPWIRE_ARCHIVE_BYTES
        {
            let _ = tokio::fs::remove_file(part_path).await;
            return Err(RipwireInstallError::new(
                "archive_too_large",
                format!("ripwire release archive exceeds {MAX_RIPWIRE_ARCHIVE_BYTES} byte limit"),
            ));
        }

        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(part_path)
            .await
            .map_err(|e| {
                RipwireInstallError::new(
                    "io_error",
                    format!("failed to open {}: {e}", part_path.display()),
                )
            })?;
        file.set_len(file_bytes).await.map_err(|e| {
            RipwireInstallError::new(
                "io_error",
                format!("failed to align {}: {e}", part_path.display()),
            )
        })?;
        file.seek(std::io::SeekFrom::Start(file_bytes))
            .await
            .map_err(|e| {
                RipwireInstallError::new(
                    "io_error",
                    format!("failed to seek {}: {e}", part_path.display()),
                )
            })?;

        let stream_err =
            stream_response_chunks(response, &mut file, &mut file_bytes, part_path, cancel).await;
        file.flush().await.map_err(|e| {
            RipwireInstallError::new(
                "io_error",
                format!("failed to flush {}: {e}", part_path.display()),
            )
        })?;
        drop(file);

        match stream_err {
            Ok(()) => return Ok(()),
            Err(StreamOutcome::Fatal(err)) => return Err(err),
            Err(StreamOutcome::Retryable(msg)) => {
                if retries >= MAX_DOWNLOAD_RETRIES {
                    return Err(RipwireInstallError::new(
                        "download_failed",
                        format!(
                            "download stream for {} failed after {retries} retries: {msg}",
                            redact_url(url)
                        ),
                    ));
                }
                retries += 1;
                cancellable_sleep(retry_delay(retries), cancel).await?;
            }
        }
    }
}

enum StreamOutcome {
    Fatal(RipwireInstallError),
    Retryable(String),
}

async fn stream_response_chunks(
    mut response: Response,
    file: &mut tokio::fs::File,
    file_bytes: &mut u64,
    part_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<(), StreamOutcome> {
    loop {
        let next = if let Some(tok) = cancel {
            tokio::select! {
                () = tok.cancelled() => return Err(StreamOutcome::Fatal(RipwireInstallError::cancelled())),
                chunk = response.chunk() => chunk,
            }
        } else {
            response.chunk().await
        };

        match next {
            Ok(Some(chunk)) => {
                let next_total = file_bytes.saturating_add(chunk.len() as u64);
                if next_total > MAX_RIPWIRE_ARCHIVE_BYTES {
                    let _ = tokio::fs::remove_file(part_path).await;
                    return Err(StreamOutcome::Fatal(RipwireInstallError::new(
                        "archive_too_large",
                        format!(
                            "ripwire release archive exceeds {MAX_RIPWIRE_ARCHIVE_BYTES} byte limit"
                        ),
                    )));
                }
                file.write_all(&chunk).await.map_err(|e| {
                    StreamOutcome::Fatal(RipwireInstallError::new(
                        "io_error",
                        format!("failed writing {}: {e}", part_path.display()),
                    ))
                })?;
                *file_bytes = next_total;
            }
            Ok(None) => return Ok(()),
            Err(err) => return Err(StreamOutcome::Retryable(err.to_string())),
        }
    }
}

fn parse_content_range(header: &str) -> Option<(u64, Option<u64>)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_str, _end_str) = range_part.split_once('-')?;
    let start = start_str.trim().parse::<u64>().ok()?;
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    Some((start, total))
}

async fn send_cancellable(
    req: reqwest::RequestBuilder,
    cancel: Option<&CancellationToken>,
) -> Result<reqwest::Result<Response>, RipwireInstallError> {
    if let Some(tok) = cancel {
        tokio::select! {
            () = tok.cancelled() => Err(RipwireInstallError::cancelled()),
            res = req.send() => Ok(res),
        }
    } else {
        Ok(req.send().await)
    }
}

async fn read_bytes_cancellable(
    mut response: Response,
    cancel: Option<&CancellationToken>,
    max_bytes: usize,
) -> Result<Vec<u8>, RipwireInstallError> {
    let mut buf = Vec::new();
    loop {
        let next = if let Some(tok) = cancel {
            tokio::select! {
                () = tok.cancelled() => return Err(RipwireInstallError::cancelled()),
                chunk = response.chunk() => chunk,
            }
        } else {
            response.chunk().await
        };
        match next {
            Ok(Some(chunk)) => {
                if buf.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(RipwireInstallError::new(
                        "response_too_large",
                        "response exceeded maximum expected size",
                    ));
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(buf),
            Err(err) => {
                return Err(RipwireInstallError::new(
                    "download_failed",
                    format!("failed reading HTTP response body: {err}"),
                ));
            }
        }
    }
}

fn is_transient_status(status: StatusCode) -> bool {
    status.is_server_error()
        || status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
}

fn retry_delay(retry_index: u32) -> Duration {
    let shift = retry_index.saturating_sub(1).min(8);
    RETRY_BASE_DELAY
        .saturating_mul(1_u32 << shift)
        .min(RETRY_MAX_DELAY)
}
