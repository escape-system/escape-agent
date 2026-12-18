//! Shared capability-broker parsing helpers used by the single runtime PDP
//! (`docs/34-mission-runtime.md` §5.2): path canonicalization/glob scope,
//! shell segment/wrapper/nested parsing, git read vs write classification and
//! patch/symbol-edit target extraction.

mod git;
mod invocations;
mod lexer;
mod paths;
mod shaper;
mod targets;

pub use git::{BinKind, GitCommandKind, classify_bin, git_subcommand_kind};
pub use invocations::{ParsedShell, ShellInvocation, nested_shell_commands, parse_shell_command};
pub use lexer::{
    ShellSegment, split_shell_pipeline_segments, strip_command_wrappers, strip_inert_heredocs,
    tokenize_shell,
};
pub use paths::{canonical_path, normalize_path, path_matches_any, path_matches_glob};
pub use shaper::is_piped_stream_shaper;
pub use targets::{patch_target_paths, symbol_edit_target_paths};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs_resolve_relative_and_symlink_paths() {
        let dir = "/repo";
        assert!(path_matches_any(
            dir,
            "crates/escape-tools/src/lib.rs",
            &["crates/**".into()]
        ));
        assert!(path_matches_any(
            dir,
            "/repo/docs/a/b.md",
            &["docs/**".into()]
        ));
        assert!(!path_matches_any(dir, "src/main.rs", &["crates/**".into()]));
        assert!(path_matches_glob(dir, "/repo/a/b.rs", "**/b.rs"));
    }

    #[test]
    fn shell_parser_handles_wrappers_nested_git_and_heredocs() {
        let parsed = parse_shell_command("cd crates && env FOO=1 timeout 5 git commit -m x");
        assert!(parsed.segments.len() >= 2);
        let git = parsed
            .invocations
            .iter()
            .find(|inv| inv.bin == "git")
            .expect("git invocation");
        assert_eq!(
            git_subcommand_kind(&git.bin, &git.args),
            Some(GitCommandKind::Write)
        );
        let read = parse_shell_command("bash -lc 'git status --short'");
        let git = read
            .invocations
            .iter()
            .find(|inv| inv.bin == "git")
            .expect("nested git");
        assert_eq!(
            git_subcommand_kind(&git.bin, &git.args),
            Some(GitCommandKind::Read)
        );
        let written = strip_inert_heredocs("cat > out.txt <<'EOF'\nhello; ls /\nEOF");
        assert!(written.contains("tee out.txt"), "{written}");
        assert!(!written.contains("ls /"), "{written}");
        assert!(is_piped_stream_shaper("head -n 20"));
        assert!(!is_piped_stream_shaper("head -n 20 Cargo.toml"));
    }

    #[test]
    fn patched_and_symbol_edit_targets_are_extracted() {
        let patch = "*** Begin Patch\n*** Update File: crates/a.rs\n@@\n-x\n+y\n*** End Patch\n";
        assert_eq!(patch_target_paths(patch), vec!["crates/a.rs".to_owned()]);
        let input =
            serde_json::json!({"path": "src/lib.rs", "edits": [{"symbol": "@docs/x.md:10"}]});
        assert_eq!(
            symbol_edit_target_paths(&input),
            vec!["src/lib.rs".to_owned(), "docs/x.md".to_owned()]
        );
    }
}
