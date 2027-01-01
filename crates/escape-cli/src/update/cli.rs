
/// Entrypoint for `escape-agent update <command>`.
pub(crate) async fn run_cli(command: UpdateCommand) -> Result<()> {
    let data_dir = crate::paths::data_dir_with(
        |k| std::env::var_os(k),
        &std::env::temp_dir(),
        cfg!(windows),
    );
    match command {
        UpdateCommand::Status => {
            let st = load_state(&data_dir);
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "currentVersion": CURRENT_VERSION,
                    "phase": st.phase.as_str(),
                    "latestAvailable": st.latest_available,
                    "lastCheckedAt": st.last_checked_ms,
                    "quarantinedVersions": st.quarantined_versions,
                    "lastError": st.last_error,
                }))?
            );
            Ok(())
        }
        UpdateCommand::Check => {
            let client = github::build_api_client()?;
            let st = load_state(&data_dir);
            let token = std::env::var("ESCAPE_GITHUB_TOKEN")
                .ok()
                .filter(|s| !s.trim().is_empty());
            match github::check_latest_release(
                &client,
                github::DEFAULT_GITHUB_API_BASE,
                escape_config::UpdateChannel::Stable,
                st.etag.as_deref(),
                token.as_deref(),
                std::env::consts::OS,
                std::env::consts::ARCH,
            )
            .await?
            {
                github::CheckResult::NotModified { .. } => {
                    println!("up to date (304 Not Modified, current {CURRENT_VERSION})");
                }
                github::CheckResult::Release(info) => {
                    let newer = github::is_newer(&info.version, CURRENT_VERSION);
                    println!(
                        "current={CURRENT_VERSION} latest={} update_available={newer} url={}",
                        info.version, info.html_url
                    );
                }
            }
            Ok(())
        }
        UpdateCommand::Apply {
            version,
            force,
            url,
            port,
        } => {
            let client = reqwest::Client::builder()
                .timeout(Duration::from_secs(60))
                .build()?;
            let base = url.unwrap_or_else(|| format!("http://127.0.0.1:{port}"));
            let mut req = client
                .post(format!("{}/api/update/apply", base.trim_end_matches('/')))
                .json(&json!({ "version": version, "force": force }));
            if let Ok(pw) = std::env::var("ESCAPE_PASSWORD")
                .or_else(|_| std::env::var("ESCAPE_SERVER_PASSWORD"))
                && !pw.is_empty()
            {
                req = req.basic_auth("opencode", Some(pw));
            }
            let resp = req.send().await.context("send /api/update/apply")?;
            let status = resp.status();
            let text = resp.text().await.unwrap_or_default();
            if !status.is_success() {
                bail!("/api/update/apply returned HTTP {status}: {text}");
            }
            println!("{text}");
            Ok(())
        }
        UpdateCommand::Rollback => {
            let st = load_state(&data_dir);
            swap::restore_from_backups(&st, false)?;
            println!("rolled back binary/UI from backup");
            Ok(())
        }
        UpdateCommand::Unquarantine { version } => {
            let mut st = load_state(&data_dir);
            let removed = st.unquarantine(&version);
            save_json(&state_path(&data_dir), &st)?;
            println!("unquarantine {version}: removed={removed}");
            Ok(())
        }
    }
}
