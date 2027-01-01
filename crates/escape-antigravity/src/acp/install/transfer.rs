

impl AntigravityInstaller {
    /// Explicitly removes all managed Antigravity CLI versions installed by this manager.
    ///
    /// Removal failures (for example a running `agy.exe` locking its release files
    /// on Windows) are reported with an actionable error instead of being masked;
    /// the active record is only removed once the releases directory is gone, and
    /// state is left `Failed` with the error when managed files remain on disk.
    pub async fn uninstall(&self) -> Result<InstallState> {
        let _guard = self.install_lock.lock().await;
        let releases_dir = self.config.managed_dir.join("releases");
        unlock_tree_if_exists(&releases_dir);
        if tokio::fs::try_exists(&releases_dir).await.unwrap_or(false)
            && let Err(error) = tokio::fs::remove_dir_all(&releases_dir).await
            && tokio::fs::try_exists(&releases_dir).await.unwrap_or(false)
        {
            let message = format_tree_operation_error(
                "remove managed Antigravity runtime files",
                &releases_dir,
                &error,
                cfg!(windows),
            );
            tracing::warn!(path = %releases_dir.display(), %error, "Antigravity uninstall could not remove release files");
            let active = read_active_managed(&self.config.managed_dir);
            let mut st = self.state.write().await;
            st.phase = InstallPhase::Failed;
            st.active_version = active.as_ref().map(|a| a.1.clone());
            st.active_path = active.map(|a| a.0);
            st.error = Some(message.clone());
            return Err(AcpError::Io(io::Error::new(error.kind(), message)));
        }
        let active_path = self.config.managed_dir.join(ACTIVE_FILE);
        if tokio::fs::try_exists(&active_path).await.unwrap_or(false)
            && let Err(error) = tokio::fs::remove_file(&active_path).await
            && tokio::fs::try_exists(&active_path).await.unwrap_or(false)
        {
            let message = format_tree_operation_error(
                "remove managed Antigravity active release record",
                &active_path,
                &error,
                cfg!(windows),
            );
            tracing::warn!(path = %active_path.display(), %error, "Antigravity uninstall could not remove active record");
            let mut st = self.state.write().await;
            st.phase = InstallPhase::Failed;
            st.active_version = None;
            st.active_path = None;
            st.error = Some(message.clone());
            return Err(AcpError::Io(io::Error::new(error.kind(), message)));
        }
        if releases_dir.exists() || active_path.exists() {
            let message = format!(
                "Antigravity runtime files remain after uninstall in {}",
                self.config.managed_dir.display()
            );
            tracing::warn!(path = %self.config.managed_dir.display(), "Antigravity uninstall left managed files on disk");
            let mut st = self.state.write().await;
            st.phase = InstallPhase::Failed;
            st.error = Some(message.clone());
            return Err(AcpError::Protocol(message));
        }
        let mut st = self.state.write().await;
        st.phase = InstallPhase::Idle;
        st.active_version = None;
        st.active_path = None;
        st.bytes_downloaded = None;
        st.bytes_total = None;
        st.error = None;
        Ok(st.clone())
    }

    async fn update_phase(&self, phase: InstallPhase, down: Option<u64>, total: Option<u64>) {
        let mut st = self.state.write().await;
        st.phase = phase;
        if let Some(d) = down {
            st.bytes_downloaded = Some(d);
        }
        if total.is_some() {
            st.bytes_total = total;
        }
        st.error = None;
    }

    async fn download_to_file(&self, url: &str, dest: &Path) -> Result<()> {
        let mut attempt = 0;
        loop {
            match self.download_to_file_once(url, dest).await {
                Ok(()) => return Ok(()),
                Err(AttemptError::Fatal(error)) => {
                    let _ = tokio::fs::remove_file(dest).await;
                    return Err(error);
                }
                Err(AttemptError::Retryable(error)) => {
                    let _ = tokio::fs::remove_file(dest).await;
                    let Some(delay) = retry_backoff_after_failure(attempt) else {
                        return Err(error);
                    };
                    tracing::warn!(
                        url,
                        attempt = attempt + 1,
                        error = %error,
                        "Antigravity artifact download failed; retrying"
                    );
                    self.update_phase(InstallPhase::Downloading, Some(0), None)
                        .await;
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
            }
        }
    }

    async fn download_to_file_once(
        &self,
        url: &str,
        dest: &Path,
    ) -> std::result::Result<(), AttemptError> {
        let resp = self.http.get(url).send().await.map_err(|error| {
            AttemptError::Retryable(request_transport_error("failed to download", url, &error))
        })?;
        let status = resp.status();
        if status.is_redirection() {
            return Err(AttemptError::Fatal(AcpError::Transport(format!(
                "download HTTP error for {url}: unexpected HTTP redirect ({status})"
            ))));
        }
        if retryable_http_status(status) {
            return Err(AttemptError::Retryable(AcpError::Transport(format!(
                "download HTTP error for {url}: HTTP {status}"
            ))));
        }
        let mut resp = resp.error_for_status().map_err(|error| {
            AttemptError::Fatal(request_http_error("download HTTP error", url, &error))
        })?;

        let total = resp.content_length();
        if let Some(len) = total
            && len > MAX_ARCHIVE_TOTAL_BYTES
        {
            return Err(AttemptError::Fatal(AcpError::Protocol(format!(
                "download content-length {len} exceeds {MAX_ARCHIVE_TOTAL_BYTES} bytes"
            ))));
        }
        self.update_phase(InstallPhase::Downloading, Some(0), total)
            .await;

        // Fresh/truncated temp file for every attempt so a failed stream never leaves
        // stale bytes that could be mistaken for a complete download.
        let mut file = tokio::fs::File::create(dest)
            .await
            .map_err(|error| AttemptError::Fatal(AcpError::Io(error)))?;
        let mut downloaded: u64 = 0;
        let mut last_reported: u64 = 0;
        let mut last_report_at = tokio::time::Instant::now();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    downloaded = downloaded
                        .checked_add(chunk.len() as u64)
                        .filter(|d| *d <= MAX_ARCHIVE_TOTAL_BYTES)
                        .ok_or_else(|| {
                            AttemptError::Fatal(AcpError::Protocol(format!(
                                "download exceeded {MAX_ARCHIVE_TOTAL_BYTES} byte limit"
                            )))
                        })?;
                    file.write_all(&chunk)
                        .await
                        .map_err(|error| AttemptError::Fatal(AcpError::Io(error)))?;
                    if downloaded.saturating_sub(last_reported) >= PROGRESS_MIN_DELTA_BYTES
                        || last_report_at.elapsed() >= PROGRESS_MIN_INTERVAL
                    {
                        self.state.write().await.bytes_downloaded = Some(downloaded);
                        last_reported = downloaded;
                        last_report_at = tokio::time::Instant::now();
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    return Err(AttemptError::Retryable(request_transport_error(
                        "stream read error from",
                        url,
                        &error,
                    )));
                }
            }
        }
        if downloaded != last_reported {
            self.state.write().await.bytes_downloaded = Some(downloaded);
        }
        if let Some(expected) = total
            && downloaded != expected
        {
            return Err(AttemptError::Retryable(AcpError::Transport(format!(
                "download truncated for {url}: expected {expected} bytes, received {downloaded}"
            ))));
        }
        file.flush()
            .await
            .map_err(|error| AttemptError::Fatal(AcpError::Io(error)))?;
        Ok(())
    }
}


async fn extract_release_executable(
    archive_path: &Path,
    extract_dir: &Path,
    asset: &ReleaseAsset,
) -> Result<(PathBuf, PathBuf)> {
    let extract_archive_path = archive_path.to_path_buf();
    let extract_dir_clone = extract_dir.to_path_buf();
    let extract_format = asset.format;
    let extract_exe_name = asset.executable_name.clone();
    tokio::task::spawn_blocking(move || -> Result<(PathBuf, PathBuf)> {
        let extracted = extract_archive(
            &extract_archive_path,
            &extract_dir_clone,
            extract_format,
            &extract_exe_name,
        )?;
        let _ = fs::remove_file(&extract_archive_path);
        let exe_abs = find_executable(&extracted, &extract_exe_name)?;
        super::archive::set_executable_mode(&exe_abs, true)?;
        let exe_rel = exe_abs
            .strip_prefix(&extract_dir_clone)
            .map_err(|e| AcpError::Protocol(e.to_string()))?
            .to_path_buf();
        Ok((exe_abs, exe_rel))
    })
    .await
    .map_err(|e| AcpError::Protocol(format!("extract task failed: {e}")))?
}

enum AttemptError {
    Retryable(AcpError),
    Fatal(AcpError),
}

/// Retry delay after a failed attempt (`0` -> 300 ms, `1` -> 1 s, then give up
/// once [`DOWNLOAD_MAX_ATTEMPTS`] attempts have been made).
fn retry_backoff_after_failure(failed_attempt: usize) -> Option<Duration> {
    if failed_attempt + 1 >= DOWNLOAD_MAX_ATTEMPTS {
        return None;
    }
    RETRY_BACKOFF_MS
        .get(failed_attempt)
        .map(|ms| Duration::from_millis(*ms))
}

/// HTTP statuses that are safe to retry (timeouts, throttling, transient server errors).
fn retryable_http_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500..=599)
}

/// Flattens an error and its full `source()` chain into one readable message.
fn format_error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = current {
        let text = err.to_string();
        if !text.is_empty() && !parts.iter().any(|part| part == &text) {
            parts.push(text);
        }
        current = err.source();
    }
    parts.join(": ")
}

fn transport_troubleshooting_hint(windows: bool) -> &'static str {
    if windows {
        " (Windows: check network connectivity, WinINET/HTTPS_PROXY proxy settings, corporate TLS \
         interception, and SSL_CERT_FILE root certificates)"
    } else {
        " (check network connectivity, proxy settings, and TLS root certificates)"
    }
}

fn format_transport_error(
    action: &str,
    url: &str,
    error: &(dyn std::error::Error + 'static),
    windows: bool,
) -> String {
    format!(
        "{action} {url}: {}{}",
        format_error_chain(error),
        transport_troubleshooting_hint(windows)
    )
}

fn request_transport_error(action: &str, url: &str, error: &reqwest::Error) -> AcpError {
    let message = format_transport_error(action, url, error, cfg!(windows));
    tracing::warn!(
        url,
        action,
        detail = %message,
        "Antigravity installer transport error"
    );
    AcpError::Transport(message)
}

fn request_http_error(context: &str, url: &str, error: &reqwest::Error) -> AcpError {
    let message = format!("{context} for {url}: {}", format_error_chain(error));
    tracing::warn!(
        url,
        context,
        detail = %message,
        "Antigravity installer HTTP error"
    );
    AcpError::Transport(message)
}

fn format_tree_operation_error(
    action: &str,
    path: &Path,
    error: &io::Error,
    windows: bool,
) -> String {
    let base = format!("failed to {action} {}: {error}", path.display());
    if windows {
        format!(
            "{base}; close any running Antigravity/agy process that is using the previous \
             release, then retry"
        )
    } else {
        base
    }
}

fn tree_operation_error(action: &str, path: &Path, error: &io::Error) -> AcpError {
    let message = format_tree_operation_error(action, path, error, cfg!(windows));
    tracing::warn!(
        path = %path.display(),
        %error,
        action,
        "Antigravity managed runtime filesystem operation failed"
    );
    AcpError::Io(io::Error::new(error.kind(), message))
}

fn combine_install_errors(manifest_error: &AcpError, registry_error: &AcpError) -> AcpError {
    AcpError::Transport(format!(
        "official Antigravity manifest path failed: {manifest_error}; ACP Registry fallback \
         failed: {registry_error}"
    ))
}

fn resolve_manifest_base(configured: &str, env_override: Option<&str>) -> String {
    env_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(configured)
        .to_owned()
}

fn rewrite_storage_url(url: &str, storage_base: &str) -> Option<String> {
    let base = storage_base.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(base).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let rest = url.strip_prefix(ANTIGRAVITY_CLI_STORAGE_PREFIX)?;
    Some(format!("{base}/{rest}"))
}

fn apply_storage_mirror(asset: ReleaseAsset, storage_base: Option<&str>) -> ReleaseAsset {
    let Some(base) = storage_base.map(str::trim).filter(|b| !b.is_empty()) else {
        return asset;
    };
    if let Some(rewritten) = rewrite_storage_url(&asset.url, base) {
        tracing::info!(
            original = %asset.url,
            mirror = %rewritten,
            "rewriting Antigravity CLI download URL to configured storage mirror"
        );
        ReleaseAsset {
            url: rewritten,
            ..asset
        }
    } else {
        if asset.url.starts_with(ANTIGRAVITY_CLI_STORAGE_PREFIX) {
            tracing::warn!(
                storage_base = base,
                url = %asset.url,
                "ignoring invalid Antigravity storage mirror base URL"
            );
        }
        asset
    }
}

fn load_extra_root_certificates(
    path: Option<&Path>,
) -> std::result::Result<Vec<reqwest::Certificate>, String> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    let bytes = fs::read(path)
        .map_err(|error| format!("failed to read SSL_CERT_FILE {}: {error}", path.display()))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(format!("SSL_CERT_FILE {} is empty", path.display()));
    }
    let certs = reqwest::Certificate::from_pem_bundle(&bytes).map_err(|error| {
        format!(
            "failed to parse PEM certificates from SSL_CERT_FILE {}: {error}",
            path.display()
        )
    })?;
    if certs.is_empty() {
        return Err(format!(
            "SSL_CERT_FILE {} contained no PEM certificates",
            path.display()
        ));
    }
    Ok(certs)
}

pub(in crate::acp) fn build_installer_http_client() -> reqwest::Client {
    let plan = proxy::ProxyPlan::from_system();
    for warning in plan.warnings() {
        tracing::warn!("{warning}");
    }
    let plan = Arc::new(plan);
    let mut builder = reqwest::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .proxy(reqwest::Proxy::custom(move |url| plan.proxy_for_url(url)));
    let cert_path = std::env::var_os("SSL_CERT_FILE")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    match load_extra_root_certificates(cert_path.as_deref()) {
        Ok(certs) => {
            for cert in certs {
                builder = builder.add_root_certificate(cert);
            }
        }
        Err(error) => {
            tracing::warn!(%error, "ignoring SSL_CERT_FILE for Antigravity installer client");
        }
    }
    builder.build().unwrap_or_else(|error| {
        tracing::warn!(
            %error,
            "failed to build Antigravity installer HTTP client; falling back to default client"
        );
        reqwest::Client::new()
    })
}
