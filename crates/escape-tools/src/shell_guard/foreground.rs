use super::parse::{ClauseSep, normalize_clause, split_shell_clauses, strip_data_heredocs};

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

pub(super) fn check_foreground_long_lived(cmd: &str) -> Option<&'static str> {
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
