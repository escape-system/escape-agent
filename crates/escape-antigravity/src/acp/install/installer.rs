
impl AntigravityInstaller {
    /// Builds an installer over `config`, inspecting any existing active release on disk.
    #[must_use]
    pub fn new(config: InstallerConfig) -> Self {
        let supported =
            cli_target(std::env::consts::OS, std::env::consts::ARCH, host_is_musl()).is_some();
        let active = read_active_managed(&config.managed_dir);
        let state = InstallState {
            phase: if active.is_some() {
                InstallPhase::Installed
            } else {
                InstallPhase::Idle
            },
            supported,
            active_version: active.as_ref().map(|a| a.1.clone()),
            active_path: active.map(|a| a.0),
            latest_version: None,
            bytes_downloaded: None,
            bytes_total: None,
            error: None,
        };
        let http = build_installer_http_client();
        Self {
            config,
            http,
            install_lock: Arc::new(Mutex::new(())),
            state: Arc::new(RwLock::new(state)),
        }
    }

    /// Root managed runtime directory.
    #[must_use]
    pub fn managed_dir(&self) -> &Path {
        &self.config.managed_dir
    }

    /// Current install state snapshot.
    pub async fn state(&self) -> InstallState {
        self.state.read().await.clone()
    }

    /// Resolves the active managed binary if intact on disk. Never installs anything.
    #[must_use]
    pub fn resolve_active(&self) -> Option<(PathBuf, RuntimeVersion)> {
        let (path, ver_str) = read_active_managed(&self.config.managed_dir)?;
        let version = RuntimeVersion::parse(&ver_str)?;
        Some((path, version))
    }

    /// Builds a [`RuntimeDiscovery`] configured with any active managed binary.
    #[must_use]
    pub fn discovery(
        &self,
        configured: Option<PathBuf>,
        minimum: Option<RuntimeVersion>,
    ) -> RuntimeDiscovery {
        RuntimeDiscovery {
            configured,
            managed: self.resolve_active().map(|(p, _)| p),
            minimum,
        }
    }

    /// Explicitly queries the configured manifest channel for the latest official CLI asset.
    pub async fn check_latest_manifest(&self) -> Result<ReleaseAsset> {
        let musl = host_is_musl();
        let target =
            cli_target(std::env::consts::OS, std::env::consts::ARCH, musl).ok_or_else(|| {
                AcpError::RuntimeNotFound(format!(
                    "unsupported platform {}/{}",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ))
            })?;
        let base = resolve_manifest_base(
            &self.config.manifest_base_url,
            std::env::var(ANTIGRAVITY_CLI_MANIFEST_BASE_ENV)
                .ok()
                .as_deref(),
        );
        let url = format!("{}/{target}.json", base.trim_end_matches('/'));
        let val = self.fetch_json_with_retry(&url, "manifest").await?;

        let asset = if self.config.skip_official_url_check {
            parse_test_manifest(&val)
        } else {
            parse_cli_manifest(&val, std::env::consts::OS, std::env::consts::ARCH, musl)
        }
        .ok_or_else(|| {
            AcpError::Protocol(format!("untrusted or malformed CLI manifest from {url}"))
        })?;
        // Manifest URLs are validated against the official storage prefix before a
        // user-configured mirror rewrites them; digest verification still applies.
        let asset = apply_storage_mirror(
            asset,
            std::env::var(ANTIGRAVITY_CLI_STORAGE_BASE_ENV)
                .ok()
                .as_deref(),
        );

        self.state.write().await.latest_version = Some(asset.version.clone());
        Ok(asset)
    }

    /// Explicitly installs the latest release from the configured manifest channel.
    ///
    /// Tries the official manifest channel first and falls back to the ACP Registry
    /// when the manifest fetch/parse fails or when installing the manifest asset
    /// fails and the registry points at a distinct asset.
    pub async fn install_from_manifest(&self) -> Result<InstallState> {
        match self.check_latest_manifest().await {
            Ok(asset) => match self.install_asset(&asset).await {
                Ok(state) => Ok(state),
                Err(manifest_error) => {
                    self.install_via_registry_fallback(Some(&asset), manifest_error)
                        .await
                }
            },
            Err(manifest_error) => {
                self.install_via_registry_fallback(None, manifest_error)
                    .await
            }
        }
    }

    async fn install_via_registry_fallback(
        &self,
        attempted_manifest_asset: Option<&ReleaseAsset>,
        manifest_error: AcpError,
    ) -> Result<InstallState> {
        let registry_asset = match self.fetch_registry_asset().await {
            Ok(asset) => asset,
            Err(registry_error) => {
                let combined = combine_install_errors(&manifest_error, &registry_error);
                self.record_install_error(&combined).await;
                return Err(combined);
            }
        };
        if let Some(previous) = attempted_manifest_asset
            && previous.url == registry_asset.url
            && previous.sha256 == registry_asset.sha256
            && previous.sha512 == registry_asset.sha512
        {
            // The registry points at the exact asset that just failed; report the
            // original manifest-path error without re-downloading the same bytes.
            return Err(manifest_error);
        }
        match self.install_asset(&registry_asset).await {
            Ok(state) => Ok(state),
            Err(registry_error) => {
                let combined = combine_install_errors(&manifest_error, &registry_error);
                self.record_install_error(&combined).await;
                Err(combined)
            }
        }
    }

    async fn fetch_registry_asset(&self) -> Result<ReleaseAsset> {
        let musl = host_is_musl();
        let target = registry_target(std::env::consts::OS, std::env::consts::ARCH, musl)
            .ok_or_else(|| {
                AcpError::RuntimeNotFound(format!(
                    "unsupported platform {}/{}",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ))
            })?;
        let url = self.config.registry_url.clone();
        let val = self
            .fetch_json_with_retry(&url, "ACP Registry index")
            .await?;
        let asset = parse_acp_registry_asset(&val, &target).ok_or_else(|| {
            AcpError::Protocol(format!(
                "ACP Registry has no verified Antigravity binary for target '{target}' (from {url})"
            ))
        })?;
        let asset = apply_storage_mirror(
            asset,
            std::env::var(ANTIGRAVITY_CLI_STORAGE_BASE_ENV)
                .ok()
                .as_deref(),
        );
        self.state.write().await.latest_version = Some(asset.version.clone());
        Ok(asset)
    }

    async fn record_install_error(&self, error: &AcpError) {
        let mut st = self.state.write().await;
        st.phase = InstallPhase::Failed;
        st.error = Some(error.to_string());
    }

    async fn fetch_json_with_retry(&self, url: &str, label: &str) -> Result<serde_json::Value> {
        let mut attempt = 0;
        loop {
            match self.fetch_json_once(url, label).await {
                Ok(value) => return Ok(value),
                Err(AttemptError::Fatal(error)) => return Err(error),
                Err(AttemptError::Retryable(error)) => {
                    let Some(delay) = retry_backoff_after_failure(attempt) else {
                        return Err(error);
                    };
                    tracing::warn!(
                        url,
                        attempt = attempt + 1,
                        error = %error,
                        "Antigravity {label} request failed; retrying"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
            }
        }
    }

    async fn fetch_json_once(
        &self,
        url: &str,
        label: &str,
    ) -> std::result::Result<serde_json::Value, AttemptError> {
        let action = format!("failed to fetch {label}");
        let resp = self.http.get(url).send().await.map_err(|error| {
            AttemptError::Retryable(request_transport_error(&action, url, &error))
        })?;
        let status = resp.status();
        if status.is_redirection() {
            return Err(AttemptError::Fatal(AcpError::Transport(format!(
                "{label} HTTP error for {url}: unexpected HTTP redirect ({status})"
            ))));
        }
        if retryable_http_status(status) {
            return Err(AttemptError::Retryable(AcpError::Transport(format!(
                "{label} HTTP error for {url}: HTTP {status}"
            ))));
        }
        let resp = resp.error_for_status().map_err(|error| {
            AttemptError::Fatal(request_http_error(
                &format!("{label} HTTP error"),
                url,
                &error,
            ))
        })?;
        let bytes = resp.bytes().await.map_err(|error| {
            AttemptError::Retryable(request_transport_error(
                &format!("failed to read {label} response from"),
                url,
                &error,
            ))
        })?;
        serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|error| {
            AttemptError::Fatal(AcpError::Protocol(format!(
                "invalid JSON {label} from {url}: {error}"
            )))
        })
    }

    /// Explicitly downloads, verifies, extracts, validates, and activates `asset`.
    pub async fn install_asset(&self, asset: &ReleaseAsset) -> Result<InstallState> {
        let _guard = self.install_lock.lock().await;
        match self.run_install_asset(asset).await {
            Ok(state) => Ok(state),
            Err(err) => {
                let mut st = self.state.write().await;
                st.phase = InstallPhase::Failed;
                st.error = Some(err.to_string());
                Err(err)
            }
        }
    }

    async fn run_install_asset(&self, asset: &ReleaseAsset) -> Result<InstallState> {
        self.update_phase(InstallPhase::Checking, None, None).await;
        tokio::fs::create_dir_all(&self.config.managed_dir).await?;
        if let Some(free) = available_disk_bytes(&self.config.managed_dir).await
            && free < self.config.min_free_bytes
        {
            return Err(AcpError::Protocol(format!(
                "insufficient disk space for Antigravity runtime (need {} MiB free, have {} MiB)",
                self.config.min_free_bytes / (1024 * 1024),
                free / (1024 * 1024)
            )));
        }

        let releases_dir = self.config.managed_dir.join("releases");
        tokio::fs::create_dir_all(&releases_dir).await?;
        let release_id = asset.release_id();
        let target_dir = releases_dir.join(&release_id);
        let staging_dir = releases_dir.join(format!("staging-{release_id}"));
        unlock_tree_if_exists(&staging_dir);
        let _ = tokio::fs::remove_dir_all(&staging_dir).await;
        tokio::fs::create_dir_all(&staging_dir).await?;

        let archive_path = staging_dir.join("download.artifact");
        self.download_to_file(&asset.url, &archive_path).await?;
        let verify_path = archive_path.clone();
        let verify_asset = asset.clone();
        tokio::task::spawn_blocking(move || verify_asset_digest(&verify_path, &verify_asset))
            .await
            .map_err(|e| AcpError::Protocol(format!("digest task failed: {e}")))??;

        self.update_phase(InstallPhase::Extracting, None, None)
            .await;
        let extract_dir = staging_dir.join("unpacked");
        let (exe_abs, exe_rel) =
            extract_release_executable(&archive_path, &extract_dir, asset).await?;

        self.update_phase(InstallPhase::Validating, None, None)
            .await;
        validate_installed_executable(
            &exe_abs,
            &asset.version,
            &staging_dir,
            &self.config.extra_env,
        )
        .await?;

        let managed_dir = self.config.managed_dir.clone();
        let version = asset.version.clone();
        let active_exe = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
            write_install_record(
                &extract_dir,
                &InstalledReleaseRecord {
                    release_id: release_id.clone(),
                    version,
                    executable_rel: exe_rel.to_string_lossy().into_owned(),
                },
            )?;

            unlock_tree_if_exists(&target_dir);
            if target_dir.exists() {
                fs::remove_dir_all(&target_dir).map_err(|error| {
                    tree_operation_error(
                        "remove previous Antigravity runtime release",
                        &target_dir,
                        &error,
                    )
                })?;
            }
            // Move before locking `0o555`: on Linux `rename(2)` across parent directories updates
            // `<dir>/..` and fails with EACCES for non-root users if the directory is read-only.
            fs::rename(&extract_dir, &target_dir).map_err(|error| {
                tree_operation_error(
                    "move new Antigravity runtime release into place",
                    &target_dir,
                    &error,
                )
            })?;
            let _ = fs::remove_dir_all(&staging_dir);
            lock_tree_readonly(&target_dir)?;

            let active_exe = target_dir.join(&exe_rel);
            write_active_record(&managed_dir, &release_id)?;
            cleanup_old_releases(&releases_dir, &release_id);
            Ok(active_exe)
        })
        .await
        .map_err(|e| AcpError::Protocol(format!("install commit task failed: {e}")))??;

        let mut st = self.state.write().await;
        st.phase = InstallPhase::Installed;
        st.active_version = Some(asset.version.clone());
        st.active_path = Some(active_exe);
        st.latest_version = Some(asset.version.clone());
        st.error = None;
        Ok(st.clone())
    }

}
