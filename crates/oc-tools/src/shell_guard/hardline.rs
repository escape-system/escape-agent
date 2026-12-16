use super::parse::{normalize_clause, split_shell_clauses, strip_data_heredocs};

pub(super) fn is_hardline_blocked(cmd: &str) -> bool {
    let lower = cmd.to_lowercase();

    // Fork bombs
    if lower.contains(":(){ :|:& };:")
        || lower.contains(":(){:|:&};:")
        || lower.contains(":() { :|:& }; :")
    {
        return true;
    }

    let stripped = strip_data_heredocs(&lower);

    // Direct write to raw block devices (with or without whitespace after `>` / `of=`)
    let compact_redir = stripped.replace("> ", ">").replace(">>", ">");
    for dev in ["/dev/sd", "/dev/nvme", "/dev/hd", "/dev/vd"] {
        if compact_redir.contains(&format!(">{dev}")) || stripped.contains(&format!("of={dev}")) {
            return true;
        }
    }

    // System shutdown / halt / reboot across any clause (including sudo/env wrappers)
    for (raw_clause, _) in split_shell_clauses(&stripped) {
        let mut clause = normalize_clause(raw_clause);
        while let Some(rest) = clause
            .strip_prefix("sudo ")
            .or_else(|| clause.strip_prefix("doas "))
        {
            clause = rest.trim_start();
        }
        let mut parts = clause.split_whitespace();
        let Some(first) = parts.next() else {
            continue;
        };
        let cmd_base = first.rsplit(['/', '\\']).next().unwrap_or(first);
        if matches!(cmd_base, "reboot" | "poweroff" | "halt") {
            return true;
        }
        if cmd_base == "init" && parts.next() == Some("0") {
            return true;
        }
        if cmd_base == "shutdown"
            && parts.any(|arg| matches!(arg, "-h" | "-r" | "-p" | "now" | "+0"))
        {
            return true;
        }
    }

    // Root / home directory recursive deletion (rm -rf / or Windows equivalents)
    is_root_or_home_deletion(&lower)
}

fn is_dangerous_delete_target(raw_token: &str) -> bool {
    let unquoted = crate::sandbox::strip_quotes_and_escapes(raw_token);
    let trimmed = unquoted.trim();
    if trimmed.is_empty() {
        return false;
    }
    let normalized = trimmed.replace('\\', "/");
    let collapsed = normalized.trim_end_matches('/');
    // Bare `/`, `//`, `/.`, `/*`
    if normalized.chars().all(|c| c == '/')
        || collapsed == "/."
        || collapsed == "/"
        || (normalized.starts_with('/') && normalized.trim_start_matches('/') == "*")
        || trimmed == "~"
        || collapsed == "~"
        || trimmed == "$home"
        || trimmed == "${home}"
        || trimmed == "$home/*"
        || trimmed == "${home}/*"
        || trimmed == "$env:userprofile"
        || trimmed == "%userprofile%"
    {
        return true;
    }
    // Windows drive root (`c:`, `c:/`, `c:/*`)
    let bytes = normalized.as_bytes();
    bytes.len() >= 2
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && matches!(&normalized[2..], "" | "/" | "/*" | "/.")
}

fn clause_has_root_deletion(raw_clause: &str) -> bool {
    let mut has_rm = false;
    let mut has_recursive = false;
    let mut targets_root_or_home = false;
    let mut is_win_del = false;

    for raw_token in raw_clause.split_whitespace() {
        let unquoted = crate::sandbox::strip_quotes_and_escapes(raw_token);
        let token = unquoted.as_str();
        let cmd_token = token.trim_start_matches('\\');
        let base = cmd_token
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or(cmd_token)
            .trim_end_matches(".exe");

        // Nested shell `-c "..."` invocation
        if matches!(
            base,
            "sh" | "bash" | "zsh" | "dash" | "ksh" | "pwsh" | "powershell" | "cmd"
        ) && raw_clause != raw_token
            && let Some((_, nested)) = raw_clause.split_once("-c ")
            && is_root_or_home_deletion(nested.trim().trim_matches(['"', '\'']))
        {
            return true;
        }

        if !has_rm && !is_win_del {
            if base == "rm" {
                has_rm = true;
                continue;
            }
            if matches!(base, "remove-item" | "rd" | "rmdir" | "del" | "ri") {
                is_win_del = true;
                continue;
            }
        }
        if has_rm
            && token.starts_with('-')
            && (token == "--recursive"
                || (!token.starts_with("--") && (token.contains('r') || token.contains('R'))))
        {
            has_recursive = true;
        }
        if is_win_del
            && (matches!(token, "-recurse" | "-r" | "/s") || token.starts_with("-recurse"))
        {
            has_recursive = true;
        }
        if (has_rm || is_win_del) && is_dangerous_delete_target(raw_token) {
            targets_root_or_home = true;
        }
    }

    (has_rm || is_win_del) && has_recursive && targets_root_or_home
}

fn has_python_root_rmtree(s: &str) -> bool {
    let mut rest = s;
    while let Some(idx) = rest.find("rmtree(") {
        let after = &rest[idx + "rmtree(".len()..];
        let arg = after.split([',', ')']).next().unwrap_or("").trim();
        let unquoted = arg.trim_matches(['"', '\'']);
        if !unquoted.is_empty() && is_dangerous_delete_target(unquoted) {
            return true;
        }
        rest = after;
    }
    false
}

fn is_root_or_home_deletion(lower: &str) -> bool {
    let stripped = strip_data_heredocs(lower);
    if has_python_root_rmtree(&stripped) {
        return true;
    }
    if !stripped.contains("rm")
        && !stripped.contains("remove-item")
        && !stripped.contains("rmdir")
        && !stripped.contains("rd ")
        && !stripped.contains("del ")
    {
        return false;
    }

    split_shell_clauses(&stripped)
        .into_iter()
        .any(|(raw_clause, _)| clause_has_root_deletion(raw_clause))
}
