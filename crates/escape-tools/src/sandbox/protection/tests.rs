
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_operands_match_protected_markers_only() {
        for operand in [
            "escape.db",
            "/home/u/.local/share/escape-agent/escape.db",
            "~/.ssh/id_rsa",
            "$HOME/.aws/credentials",
            "${HOME}/.aws/config",
            "..//.ssh/id_ed25519",
            "./.ssh/id_rsa",
            "\"/home/u/.ssh/id_rsa\"",
            "'~/.aws/credentials'",
            "/home/u/.netrc",
            "opencode-rust.db-wal",
            "antigravity-oauth-token.json",
        ] {
            assert!(
                matched_protected_marker(operand).is_some(),
                "must match protected operand: {operand}"
            );
        }
    }

    #[test]
    fn workspace_names_and_prose_do_not_match() {
        for operand in [
            "opencode",
            "opencode*",
            "escape*",
            "**/opencode*",
            "**/escape*",
            "crates/escape*",
            "src/**/*.rs",
            "escape.txt",
            "my-escape.db-notes.md",
            "\"inspect ~/.aws/credentials and escape.db\"",
            "see the .ssh/id_rsa docs",
        ] {
            assert!(
                matched_protected_marker(operand).is_none(),
                "must not match non-protected operand: {operand}"
            );
        }
    }

    #[test]
    fn globs_match_only_protected_artifacts() {
        for pattern in [
            "**/.aws/credentials",
            "~/.ssh/id_*",
            ".ssh/id_*",
            ".ssh/id_rs?",
            "/home/u/.aws/credentials*",
            "**/acp-profiles.json",
            "**/escape.db",
            "*.netrc",
            "~/.ssh/*",
            "~/.aws/*",
        ] {
            assert!(
                matched_protected_marker(pattern).is_some(),
                "must block protected glob: {pattern}"
            );
        }
        for pattern in [
            "opencode*",
            "escape*",
            "**/opencode*",
            "**/escape*",
            "crates/escape*",
            "src/**/*.rs",
            "*.json",
            "*",
            "**",
        ] {
            assert!(
                matched_protected_marker(pattern).is_none(),
                "must allow workspace glob: {pattern}"
            );
        }
    }

    #[test]
    fn home_dir_uses_userprofile_on_windows_only() {
        assert_eq!(
            home_dir_from(Some("/home/alice"), Some("C:\\Users\\Alice"), true),
            "/home/alice",
            "HOME stays preferred when set"
        );
        assert_eq!(
            home_dir_from(Some("  "), Some("C:\\Users\\Alice"), true),
            "C:\\Users\\Alice",
            "Windows falls back to USERPROFILE"
        );
        assert_eq!(
            home_dir_from(None, None, true),
            "C:\\Users\\user",
            "Windows fallback is Windows-shaped"
        );
        assert_eq!(
            home_dir_from(None, Some("C:\\Users\\Alice"), false),
            "/home/user",
            "non-Windows keeps the historical fallback and ignores USERPROFILE"
        );
        assert_eq!(
            home_dir_from(Some("/home/alice"), None, false),
            "/home/alice"
        );
    }

    #[test]
    fn expand_home_supports_windows_tokens_and_separators() {
        assert_eq!(
            expand_home_with("~", "C:\\Users\\Alice"),
            "C:\\Users\\Alice"
        );
        assert_eq!(
            expand_home_with("~/docs/a.txt", "/home/alice"),
            "/home/alice/docs/a.txt"
        );
        assert_eq!(
            expand_home_with("$HOME/.ssh/id_rsa", "/home/alice"),
            "/home/alice/.ssh/id_rsa"
        );
        assert_eq!(
            expand_home_with("${HOME}\\docs\\a.txt", "C:\\Users\\Alice"),
            "C:\\Users\\Alice/docs\\a.txt"
        );
        assert_eq!(
            expand_home_with("$USERPROFILE\\.ssh\\id_rsa", "C:\\Users\\Alice"),
            "C:\\Users\\Alice/.ssh\\id_rsa"
        );
        assert_eq!(
            expand_home_with("${userprofile}/docs", "C:\\Users\\Alice"),
            "C:\\Users\\Alice/docs"
        );
        assert_eq!(
            expand_home_with("%USERPROFILE%\\.aws\\credentials", "C:\\Users\\Alice"),
            "C:\\Users\\Alice/.aws\\credentials"
        );
        assert_eq!(
            expand_home_with("%userprofile%", "C:\\Users\\Alice"),
            "C:\\Users\\Alice"
        );
        assert_eq!(
            expand_home_with("~user/docs", "/home/alice"),
            "~user/docs",
            "only a standalone ~ or ~/<separator> expands"
        );
        assert_eq!(
            expand_home_with("$HOMEFOO/x", "/home/alice"),
            "$HOMEFOO/x",
            "longer variable names are not treated as $HOME"
        );
    }

    #[test]
    fn windows_paths_and_profile_tokens_match_protected_markers() {
        for operand in [
            "C:\\Users\\u\\.ssh\\id_rsa",
            "c:/Users/u/.ssh/id_ed25519",
            "\\\\server\\share\\.aws\\credentials",
            "$USERPROFILE/.aws/config",
            "${USERPROFILE}\\.ssh\\id_rsa",
            "%USERPROFILE%\\.ssh\\id_rsa",
            "%userprofile%\\.aws\\credentials",
            "C:\\Users\\u\\AppData\\Roaming\\escape-agent\\antigravity-accounts.json",
        ] {
            assert!(
                matched_protected_marker(operand).is_some(),
                "must match protected Windows operand: {operand}"
            );
        }
        for pattern in [
            "C:\\Users\\u\\.ssh\\id_*",
            "%USERPROFILE%\\.aws\\*",
            "**\\.ssh\\id_rsa",
            "\\\\server\\share\\**\\.aws\\credentials",
        ] {
            assert!(
                matched_protected_marker(pattern).is_some(),
                "must block protected Windows glob: {pattern}"
            );
        }
        for operand in [
            "C:\\repo\\crates\\escape*",
            "C:\\Users\\u\\project\\escape.txt",
            "\\\\server\\share\\repo\\src\\main.rs",
            "%USERPROFILE%\\project\\opencode*",
        ] {
            assert!(
                matched_protected_marker(operand).is_none(),
                "must allow workspace Windows operand: {operand}"
            );
        }
    }

    #[test]
    fn single_quote_operands_never_panic() {
        for operand in ["\"", "'", " \" ", " ' ", "\"\"", "''"] {
            let variants = operand_variants(operand);
            assert!(!variants.is_empty(), "variants for {operand:?}");
            assert!(matched_protected_marker(operand).is_none());
            assert!(protected_glob_operand(operand).is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_protected_artifact_is_detected() {
        let dir = tempfile::tempdir().unwrap();
        let ssh = dir.path().join(".ssh");
        std::fs::create_dir_all(&ssh).unwrap();
        let target = ssh.join("id_rsa");
        std::fs::write(&target, "secret").unwrap();
        let link = dir.path().join("innocent.txt");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(is_protected_secret_path(&target));
        assert!(is_protected_secret_path(&link));
        assert!(protected_path_operand(&link.to_string_lossy()).is_some());
    }
}
