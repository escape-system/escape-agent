//! `escape-agent config` subcommand: inspect, locate, and migrate configuration.

use std::process::ExitCode;

use anyhow::Context;
use escape_config::{ConfigService, LoadOptions};

use crate::cli::ConfigCommand;

pub(crate) fn run_config(command: ConfigCommand) -> anyhow::Result<ExitCode> {
    let cwd = std::env::current_dir().context("resolve current directory")?;
    let service =
        ConfigService::load(LoadOptions::new(cwd)).context("failed to load configuration")?;
    match command {
        ConfigCommand::Path => {
            println!("{}", service.target_write_path().display());
        }
        ConfigCommand::Show { raw } => {
            if raw {
                let path = service.target_write_path();
                match std::fs::read_to_string(&path) {
                    Ok(text) => print!("{text}"),
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => println!("{{}}"),
                    Err(err) => {
                        return Err(err).with_context(|| format!("read {}", path.display()));
                    }
                }
            } else {
                println!("{}", serde_json::to_string_pretty(&service.state_json())?);
            }
        }
        ConfigCommand::Migrate { overwrite } => {
            let report = service
                .migrate_legacy(overwrite)
                .map_err(|msg| anyhow::anyhow!("{msg}"))?;
            println!("{}", serde_json::to_string_pretty(&report)?);
        }
        ConfigCommand::Schema => {
            println!(
                "{}",
                serde_json::to_string_pretty(&escape_config::schema::schema())?
            );
        }
        ConfigCommand::Check { file } => {
            let path = file.unwrap_or_else(|| service.target_write_path());
            let text = std::fs::read_to_string(&path)
                .with_context(|| format!("read {}", path.display()))?;
            let issues = escape_config::schema::validate_jsonc_str(&text)
                .map_err(|err| anyhow::anyhow!("{}: {err}", path.display()))?;
            if issues.is_empty() {
                println!("OK: {} (no schema issues)", path.display());
            } else {
                println!("{}", serde_json::to_string_pretty(&issues)?);
                return Ok(ExitCode::from(1));
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_check_returns_exit_code_one_on_schema_issues() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.jsonc");
        std::fs::write(&bad, r#"{"permissions":{"default_effect":"bogus"}}"#).unwrap();
        let code = run_config(ConfigCommand::Check { file: Some(bad) }).unwrap();
        assert_eq!(code, ExitCode::from(1));

        let good = dir.path().join("good.jsonc");
        std::fs::write(&good, "{}").unwrap();
        let code = run_config(ConfigCommand::Check { file: Some(good) }).unwrap();
        assert_eq!(code, ExitCode::SUCCESS);
    }
}
