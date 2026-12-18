/// Classification of a `git` invocation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GitCommandKind {
    /// Read-only git inspection (`git.read`).
    Read,
    /// Mutating git command (`fs.write`).
    Write,
    /// Mutating git command that also reaches the network (`fs.write` + `network`).
    WriteNetwork,
}

/// Coarse command families used by the capability parser.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinKind {
    FileRead,
    FileWrite,
    Network,
    ProcessExec,
}

/// Classifies a `git` invocation as read-only or mutating (network for
/// push/pull/fetch/clone).
#[must_use]
pub fn git_subcommand_kind(bin: &str, args: &[String]) -> Option<GitCommandKind> {
    if bin != "git" {
        return None;
    }
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i].as_str();
        if arg == "--" {
            i += 1;
            break;
        }
        if matches!(
            arg,
            "-C" | "-c" | "--git-dir" | "--work-tree" | "--namespace"
        ) && i + 1 < args.len()
        {
            i += 2;
            continue;
        }
        if arg.starts_with('-') {
            i += 1;
            continue;
        }
        break;
    }
    let Some(sub) = args.get(i).map(String::as_str) else {
        return Some(GitCommandKind::Read);
    };
    let kind = match sub {
        "status" | "log" | "diff" | "show" | "rev-parse" | "ls-files" | "ls-tree" | "blame"
        | "cat-file" | "describe" | "grep" | "shortlog" | "merge-base" | "name-rev" | "reflog"
        | "for-each-ref" | "show-ref" | "rev-list" | "version" | "help" | "whatchanged"
        | "count-objects" | "check-ignore" | "check-attr" | "diff-tree" | "diff-index"
        | "diff-files" | "var" | "verify-commit" | "verify-tag" => GitCommandKind::Read,
        "remote" | "config" | "tag" | "branch" | "stash" | "notes" | "worktree" | "submodule" => {
            if git_listing_subcommand(sub, &args[i + 1..]) {
                GitCommandKind::Read
            } else if matches!(sub, "remote" | "submodule")
                && git_network_subcommand(&args[i + 1..])
            {
                GitCommandKind::WriteNetwork
            } else {
                GitCommandKind::Write
            }
        }
        "push" | "pull" | "fetch" | "clone" | "ls-remote" => GitCommandKind::WriteNetwork,
        _ => GitCommandKind::Write,
    };
    Some(kind)
}

fn git_listing_subcommand(sub: &str, rest: &[String]) -> bool {
    let flags: Vec<&str> = rest.iter().filter_map(|a| a.strip_prefix('-')).collect();
    let positionals: Vec<&str> = rest
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    match sub {
        "branch" => {
            positionals.is_empty()
                && flags
                    .iter()
                    .all(|f| !matches!(*f, "d" | "D" | "m" | "M" | "c" | "C"))
        }
        "tag" => positionals.is_empty() || rest.iter().any(|a| a == "-l" || a == "--list"),
        "remote" => {
            positionals.is_empty()
                || rest
                    .iter()
                    .any(|a| matches!(a.as_str(), "-v" | "--verbose" | "show" | "get-url"))
        }
        "config" => rest.iter().any(|a| {
            matches!(
                a.as_str(),
                "--get" | "--get-all" | "--list" | "-l" | "--get-regexp" | "--show-origin"
            )
        }),
        "stash" => positionals
            .first()
            .is_some_and(|s| matches!(*s, "list" | "show")),
        "notes" => positionals
            .first()
            .is_some_and(|s| *s == "list" || *s == "show"),
        "worktree" => positionals.first().is_some_and(|s| *s == "list"),
        "submodule" => positionals
            .first()
            .is_none_or(|s| matches!(*s, "status" | "summary")),
        _ => false,
    }
}

fn git_network_subcommand(rest: &[String]) -> bool {
    rest.iter().any(|a| {
        matches!(
            a.as_str(),
            "update" | "add" | "set-url" | "show" | "prune" | "sync" | "deinit"
        )
    })
}

/// Classifies a non-git command basename into a coarse capability family.
#[must_use]
pub fn classify_bin(bin: &str, args: &[String]) -> BinKind {
    if matches!(
        bin,
        "curl"
            | "wget"
            | "ssh"
            | "scp"
            | "sftp"
            | "nc"
            | "ncat"
            | "socat"
            | "telnet"
            | "ftp"
            | "lftp"
            | "rsync"
            | "ping"
            | "dig"
            | "host"
            | "nslookup"
            | "gh"
    ) {
        return BinKind::Network;
    }
    if matches!(
        bin,
        "rm" | "mv"
            | "cp"
            | "touch"
            | "mkdir"
            | "rmdir"
            | "tee"
            | "chmod"
            | "chown"
            | "chgrp"
            | "ln"
            | "truncate"
            | "dd"
            | "install"
            | "tar"
            | "unzip"
            | "zip"
            | "shred"
    ) {
        return BinKind::FileWrite;
    }
    if matches!(bin, "sed" | "awk" | "perl")
        && args.iter().any(|arg| {
            arg == "-i"
                || arg.starts_with("--in-place")
                || (arg.starts_with('-') && arg.contains('i'))
        })
    {
        return BinKind::FileWrite;
    }
    if matches!(
        bin,
        "cat"
            | "ls"
            | "head"
            | "tail"
            | "wc"
            | "sort"
            | "uniq"
            | "cut"
            | "tr"
            | "grep"
            | "egrep"
            | "fgrep"
            | "rg"
            | "find"
            | "fd"
            | "sed"
            | "awk"
            | "stat"
            | "file"
            | "pwd"
            | "tree"
            | "nl"
            | "bat"
            | "less"
            | "more"
            | "du"
            | "df"
            | "diff"
            | "md5sum"
            | "sha256sum"
    ) {
        return BinKind::FileRead;
    }
    BinKind::ProcessExec
}
