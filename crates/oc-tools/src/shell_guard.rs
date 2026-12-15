//! Shell Command Safety Guards (Hermes `terminal_tool_guards` + hardline floor port).
//!
//! Provides two essential protection layers before commands reach the OS shell:
//! 1. Hardline Blocklist: refuses irreversible destructive operations (root wipe, raw disk write, fork bombs).
//! 2. Long-Lived Foreground Interceptor: catches servers (e.g. `vite`, `npm run dev`) and shell-level
//!    backgrounding (`&`, `nohup`) that would hang the foreground turn until the 120s timeout.

const SERVER_PATTERNS: &[&str] = &[
    "npm run dev",
    "pnpm dev",
    "pnpm run dev",
    "yarn dev",
    "bun dev",
    "vite",
    "next dev",
    "python -m http.server",
    "python3 -m http.server",
    "cargo watch",
];

/// Checks whether a shell command is safe to execute in foreground.
///
/// Returns `Ok(())` if execution may proceed, or an error description if blocked.
pub fn check_shell_command(command: &str) -> Result<(), &'static str> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return Ok(());
    }

    // 1. Hardline blocklist ALWAYS runs first (never exempt `# --help` / `--version`).
    if is_hardline_blocked(trimmed) {
        return Err(
            "Blocked by hardline safety guard: this command performs an irreversible, \
             destructive system operation (root/home wipe, raw disk write, or system shutdown).",
        );
    }

    // 2. Informational queries for non-hardline commands are exempt.
    if is_help_or_version(trimmed) {
        return Ok(());
    }

    // 3. Foreground long-lived / unmanaged background process check
    if let Some(reason) = check_foreground_long_lived(trimmed) {
        return Err(reason);
    }

    Ok(())
}

fn strip_trailing_comment(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len());
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;
    for ch in cmd.chars() {
        if escaped {
            out.push(ch);
            escaped = false;
            continue;
        }
        match ch {
            '\\' if !in_single => {
                escaped = true;
                out.push(ch);
            }
            '\'' if !in_double => {
                in_single = !in_single;
                out.push(ch);
            }
            '"' if !in_single => {
                in_double = !in_double;
                out.push(ch);
            }
            '#' if !in_single && !in_double => break,
            _ => out.push(ch),
        }
    }
    out
}

fn is_help_or_version(cmd: &str) -> bool {
    let uncommented = strip_trailing_comment(cmd);
    let clauses = split_shell_clauses(uncommented.trim());
    if clauses.len() != 1 || clauses[0].1 != ClauseSep::End {
        return false;
    }
    let lower = clauses[0].0.trim().to_lowercase();
    let before_double_dash = lower.split(" -- ").next().unwrap_or(&lower);
    let mut tokens = before_double_dash.split_whitespace();
    let _cmd = tokens.next();
    tokens.any(|tok| matches!(tok, "--help" | "-h" | "--version" | "-v"))
}

fn is_hardline_blocked(cmd: &str) -> bool {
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

fn strip_data_heredocs(cmd: &str) -> String {
    let mut out = String::with_capacity(cmd.len());
    let mut pending_delim: Option<String> = None;

    for line in cmd.lines() {
        if let Some(delim) = &pending_delim {
            if line.trim() == delim.as_str() {
                pending_delim = None;
            }
            continue;
        }
        out.push_str(line);
        out.push('\n');
        if let Some(delim) = detect_heredoc_delimiter(line) {
            pending_delim = Some(delim);
        }
    }
    out
}

fn detect_heredoc_delimiter(line: &str) -> Option<String> {
    let bytes = line.as_bytes();
    let mut i = 0;
    while i + 1 < bytes.len() {
        if bytes[i] == b'<' && bytes[i + 1] == b'<' {
            if i + 2 < bytes.len() && bytes[i + 2] == b'<' {
                i += 3;
                continue;
            }
            let prefix = line[..i].to_lowercase();
            // Do not strip heredocs fed directly into a shell or script interpreter.
            let feeds_shell =
                prefix
                    .split([';', '&', '|', '('])
                    .next_back()
                    .is_some_and(|clause| {
                        let clause_norm = normalize_clause(clause);
                        let tokens: Vec<&str> = clause_norm.split_whitespace().collect();
                        tokens.iter().any(|tok| {
                            let base = tok
                                .rsplit(['/', '\\'])
                                .next()
                                .unwrap_or(tok)
                                .trim_end_matches(".exe");
                            matches!(
                                base,
                                "sh" | "bash"
                                    | "zsh"
                                    | "dash"
                                    | "ksh"
                                    | "ash"
                                    | "mksh"
                                    | "python"
                                    | "python2"
                                    | "python3"
                                    | "perl"
                                    | "ruby"
                                    | "node"
                                    | "pwsh"
                                    | "powershell"
                            )
                        })
                    });
            if feeds_shell {
                return None;
            }
            let mut rest = &line[i + 2..];
            if let Some(stripped) = rest.strip_prefix('-') {
                rest = stripped;
            }
            rest = rest.trim_start_matches([' ', '\t']);
            let token_end = rest
                .find([' ', '\t', ';', '&', '|', ')'])
                .unwrap_or(rest.len());
            let raw_token = rest[..token_end]
                .trim_matches('\'')
                .trim_matches('"')
                .trim_start_matches('\\');
            if !raw_token.is_empty() {
                return Some(raw_token.to_string());
            }
        }
        i += 1;
    }
    None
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClauseSep {
    Seq,
    AndOr,
    Background,
    End,
}

fn split_shell_clauses(cmd: &str) -> Vec<(&str, ClauseSep)> {
    let bytes = cmd.as_bytes();
    let len = bytes.len();
    let mut clauses = Vec::new();
    let mut start = 0;
    let mut i = 0;
    let mut in_single = false;
    let mut in_double = false;
    let mut escaped = false;

    while i < len {
        let b = bytes[i];
        if escaped {
            escaped = false;
            i += 1;
            continue;
        }
        if b == b'\\' && !in_single {
            escaped = true;
            i += 1;
            continue;
        }
        if b == b'\'' && !in_double {
            in_single = !in_single;
            i += 1;
            continue;
        }
        if b == b'"' && !in_single {
            in_double = !in_double;
            i += 1;
            continue;
        }
        if in_single || in_double {
            i += 1;
            continue;
        }
        match b {
            b'|' if i + 1 < len && bytes[i + 1] == b'|' => {
                clauses.push((&cmd[start..i], ClauseSep::AndOr));
                i += 2;
                start = i;
            }
            b';' | b'\n' | b'|' => {
                clauses.push((&cmd[start..i], ClauseSep::Seq));
                i += 1;
                start = i;
            }
            b'&' => {
                if i + 1 < len && bytes[i + 1] == b'&' {
                    clauses.push((&cmd[start..i], ClauseSep::AndOr));
                    i += 2;
                    start = i;
                } else if (i > 0 && (bytes[i - 1] == b'>' || bytes[i - 1] == b'<'))
                    || (i + 1 < len && bytes[i + 1] == b'>')
                {
                    i += 1;
                } else {
                    clauses.push((&cmd[start..i], ClauseSep::Background));
                    i += 1;
                    start = i;
                }
            }
            _ => {
                i += 1;
            }
        }
    }

    if start < len {
        clauses.push((&cmd[start..len], ClauseSep::End));
    }

    clauses
}

fn normalize_clause(raw: &str) -> &str {
    let mut s = raw
        .trim()
        .trim_start_matches('(')
        .trim_end_matches(')')
        .trim();
    loop {
        if let Some(rest) = s.strip_prefix("env ") {
            s = rest.trim_start();
            continue;
        }
        if let Some((first, rest)) = s.split_once(char::is_whitespace)
            && first.contains('=')
            && !first.starts_with('=')
        {
            s = rest.trim_start();
            continue;
        }
        break;
    }
    s
}

fn check_foreground_long_lived(cmd: &str) -> Option<&'static str> {
    let stripped = strip_data_heredocs(cmd);
    let lower = stripped.to_lowercase();
    let trimmed = lower.trim();

    // Shell-level unmanaged backgrounding
    if trimmed.ends_with('&') && !trimmed.ends_with("&&") {
        return Some(
            "Foreground command uses trailing '&' backgrounding. Unmanaged background processes \
             leave untracked zombies and can corrupt workspace state. Run bounded commands in \
             foreground or manage services through the designated supervisor.",
        );
    }

    let clauses = split_shell_clauses(trimmed);
    for (idx, (raw_clause, sep)) in clauses.iter().enumerate() {
        let clause = normalize_clause(raw_clause);
        if clause.is_empty() {
            continue;
        }

        if clause == "disown"
            || clause.starts_with("nohup ")
            || clause.starts_with("disown ")
            || clause.starts_with("setsid ")
        {
            return Some(
                "Foreground command uses shell background wrappers (nohup/disown/setsid). \
                 Run bounded commands in foreground or manage services through the designated supervisor.",
            );
        }

        let matches_server = SERVER_PATTERNS
            .iter()
            .any(|pattern| clause == *pattern || clause.starts_with(&format!("{pattern} ")));
        if matches_server {
            let has_following_command = clauses[idx + 1..]
                .iter()
                .any(|(rest, _)| !normalize_clause(rest).is_empty());
            let is_bounded_inline_bg = *sep == ClauseSep::Background && has_following_command;
            if !is_bounded_inline_bg {
                return Some(
                    "This command appears to start a long-lived foreground server or watcher process. \
                     Running it in the foreground will hang the turn until the 120s timeout. \
                     Run bounded verification commands (such as tests or builds) instead.",
                );
            }
        }
    }

    // docker compose up without -d (detached)
    if trimmed.contains("docker compose up")
        && !trimmed.contains(" -d")
        && !trimmed.contains("--detach")
    {
        return Some(
            "This command runs 'docker compose up' in foreground mode, which blocks indefinitely. \
             Use detached mode ('docker compose up -d') or run bounded container commands.",
        );
    }

    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_safe_commands() {
        assert!(check_shell_command("cargo test --workspace").is_ok());
        assert!(check_shell_command("cargo check").is_ok());
        assert!(check_shell_command("git status").is_ok());
        assert!(check_shell_command("ls -la src/").is_ok());
        assert!(check_shell_command("npm test").is_ok());
        assert!(check_shell_command("pytest tests/").is_ok());
    }

    #[test]
    fn exempts_help_and_version_flags() {
        assert!(check_shell_command("vite --version").is_ok());
        assert!(check_shell_command("npm run dev --help").is_ok());
        assert!(check_shell_command("python3 -m http.server -h").is_ok());
    }

    #[test]
    fn blocks_hardline_catastrophic_commands() {
        assert!(check_shell_command("rm -rf /").is_err());
        assert!(check_shell_command("rm -rf /*").is_err());
        assert!(check_shell_command("rm -rf ~").is_err());
        assert!(check_shell_command("rm -rf $HOME").is_err());
        assert!(check_shell_command(":(){ :|:& };:").is_err());
        assert!(check_shell_command("echo bad > /dev/sda").is_err());
        assert!(check_shell_command("reboot").is_err());
        assert!(check_shell_command("shutdown -h now").is_err());
        // Regression for ses_e3922412df48OEb4ewmuhNpQRy: `rm -f out/...` followed
        // by a README heredoc containing `| URL_PATH | / |` and `--enable-unsafe-swiftshader`
        // must not be mistaken for `rm -rf /`.
        assert!(
            check_shell_command(
                "cd /root/workspace/.verify && rm -f out/cube2.canvas.png out/cube3.canvas.png && cat > README.md <<'EOF'\n\
                 | URL_PATH | / | path to open |\n\
                 --no-sandbox --enable-unsafe-swiftshader\n\
                 python3 -m http.server\n\
                 EOF\n\
                 ls -l /root/workspace/.verify"
            )
            .is_ok()
        );
        // Piped commands containing `/` in downstream filter clauses must not be
        // mistaken for `rm -rf /`.
        assert!(
            check_shell_command("rm -rf /tmp/web-dist-bak-123 2>&1 | awk -F / '{print $NF}'")
                .is_ok()
        );
        // Bypass regressions: `--help`, path-qualified `/bin/rm`, `\rm`, and tab separators.
        assert!(check_shell_command("rm -rf / # --help").is_err());
        assert!(check_shell_command("/bin/rm -rf /").is_err());
        assert!(check_shell_command("/usr/bin/rm -rf /*").is_err());
        assert!(check_shell_command("\\rm -rf ~").is_err());
        assert!(check_shell_command("rm\t-rf /").is_err());
    }

    #[test]
    fn blocks_foreground_dev_servers_and_backgrounding() {
        assert!(check_shell_command("npm run dev").is_err());
        assert!(check_shell_command("pnpm dev").is_err());
        assert!(check_shell_command("vite").is_err());
        assert!(check_shell_command("next dev").is_err());
        assert!(check_shell_command("python3 -m http.server 8080").is_err());
        assert!(check_shell_command("cargo watch -x check").is_err());
        assert!(check_shell_command("docker compose up").is_err());
        // Trailing ampersand
        assert!(check_shell_command("sleep 100 &").is_err());
        assert!(check_shell_command("nohup sleep 100").is_err());
        assert!(
            check_shell_command(
                "cd /root/horse && setsid nohup python3 -m http.server 8123 >/dev/null 2>&1 & sleep 1"
            )
            .is_err()
        );
        assert!(check_shell_command("cd /root/horse && python3 -m http.server 8123").is_err());

        // Bounded verification command with inline ephemeral server is allowed
        assert!(
            check_shell_command(
                "cd /root/horse && python3 -m http.server 8123 > /dev/null 2>&1 & SRV=$!; sleep 1; node verify_test.js; kill $SRV 2>/dev/null || true"
            )
            .is_ok()
        );
        assert!(
            check_shell_command(
                "python3 -m http.server 8123 --directory /root/horse >/dev/null 2>&1 & PID=$!; sleep 1; node /tmp/test_horse.js; kill $PID"
            )
            .is_ok()
        );

        // But docker compose up -d is allowed
        assert!(check_shell_command("docker compose up -d").is_ok());
    }

    #[test]
    fn blocks_shell_guard_bypass_regressions() {
        for blocked in [
            "/bin/bash <<'EOF'\nrm -rf /\nEOF",
            "python3 <<'EOF'\nimport shutil; shutil.rmtree('/')\nEOF",
            "npm run dev -- --help",
            "vite # --help",
            "rm -rf \"/\"",
            "rm -rf //",
            "sh -c \"rm -rf /\"",
            "echo bad >/dev/sda",
            "dd if=/dev/zero of=/dev/nvme0n1",
            "sudo reboot",
            "Remove-Item C:\\ -Recurse -Force",
        ] {
            assert!(
                check_shell_command(blocked).is_err(),
                "must block bypass: {blocked}"
            );
        }
        assert!(check_shell_command("echo \"a; nohup b\"").is_ok());
    }
}
