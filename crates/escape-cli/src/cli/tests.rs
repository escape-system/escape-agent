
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
