
fn detect_scp_or_rsync_direction(command: &str) -> Option<EgressDirection> {
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        let bin = bin_basename(first).to_ascii_lowercase();
        if bin != "scp" && bin != "rsync" {
            continue;
        }
        if let Some(last) = tokens
            .iter()
            .rev()
            .copied()
            .find(|tok| !tok.starts_with('-'))
        {
            return Some(if is_remote_colon_spec(last) {
                EgressDirection::Outbound
            } else {
                EgressDirection::Inbound
            });
        }
    }
    None
}

fn detect_cloud_storage_direction(command: &str) -> Option<EgressDirection> {
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let has_bucket = tokens
            .iter()
            .any(|tok| tok.starts_with("s3://") || tok.starts_with("gs://"));
        if !has_bucket {
            continue;
        }
        let lower_bin = tokens
            .first()
            .map(|first| bin_basename(first).to_ascii_lowercase())
            .unwrap_or_default();
        if lower_bin == "aws" || lower_bin == "gsutil" || lower_bin == "gcloud" {
            if tokens
                .iter()
                .any(|tok| matches!(tok.to_ascii_lowercase().as_str(), "put-object" | "mb"))
            {
                return Some(EgressDirection::Outbound);
            }
            if tokens
                .iter()
                .any(|tok| tok.eq_ignore_ascii_case("get-object"))
            {
                return Some(EgressDirection::Inbound);
            }
            let positionals: Vec<&str> = tokens
                .iter()
                .skip(1)
                .copied()
                .filter(|tok| !tok.starts_with('-'))
                .collect();
            if positionals.len() >= 2
                && let Some(last) = positionals.last()
            {
                if last.starts_with("s3://") || last.starts_with("gs://") {
                    return Some(EgressDirection::Outbound);
                }
                if positionals
                    .iter()
                    .rev()
                    .nth(1)
                    .is_some_and(|src| src.starts_with("s3://") || src.starts_with("gs://"))
                {
                    return Some(EgressDirection::Inbound);
                }
            }
        }
    }
    None
}

fn extract_urls(command: &str, out: &mut Vec<EgressDestination>) {
    let lower = command.to_ascii_lowercase();
    for scheme in ["https://", "http://", "ftp://"] {
        let mut search_from = 0usize;
        while let Some(rel) = lower[search_from..].find(scheme) {
            let start = search_from + rel;
            let rest = &command[start..];
            let end = rest
                .find(|ch: char| {
                    ch.is_whitespace()
                        || matches!(ch, '\'' | '"' | '<' | '>' | '|' | ';' | '&' | ')')
                })
                .unwrap_or(rest.len());
            let url = &rest[..end];
            if let Some(domain) = extract_domain_from_url(url) {
                out.push(EgressDestination {
                    kind: "url".to_owned(),
                    destination: url.to_owned(),
                    domain,
                });
            }
            search_from = start + end.max(scheme.len());
        }
    }
}

fn extract_domain_from_url(url: &str) -> Option<String> {
    let after_scheme = url
        .find("://")
        .and_then(|idx| url.get(idx + 3..))
        .unwrap_or(url);
    let authority = after_scheme.split(['/', '?', '#']).next()?;
    let host_port = authority.split('@').next_back()?;
    let host = if host_port.starts_with('[') {
        host_port
            .split(']')
            .next()
            .map(|s| s.trim_start_matches('['))?
    } else {
        host_port.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_owned())
}

fn extract_git_ssh_remotes(command: &str, out: &mut Vec<EgressDestination>) {
    for tok in command.split_whitespace() {
        let cleaned = tok.trim_matches(|ch: char| matches!(ch, '\'' | '"' | ',' | ';'));
        if let Some(rest) = cleaned.strip_prefix("git@")
            && let Some((host, path)) = rest.split_once(':')
            && is_host_token(host)
            && !path.is_empty()
        {
            out.push(EgressDestination {
                kind: "git_remote".to_owned(),
                destination: format!("git@{host}:{path}"),
                domain: host.to_owned(),
            });
        }
    }
}

fn extract_git_push_targets(command: &str, out: &mut Vec<EgressDestination>) {
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        if !bin_basename(first).eq_ignore_ascii_case("git") {
            continue;
        }
        let mut idx = 1usize;
        while idx < tokens.len() && tokens[idx].starts_with('-') {
            idx += 1;
        }
        if !tokens
            .get(idx)
            .is_some_and(|sub| sub.eq_ignore_ascii_case("push"))
        {
            continue;
        }
        let remote = tokens
            .iter()
            .skip(idx + 1)
            .copied()
            .find(|tok| !tok.starts_with('-'))
            .unwrap_or("origin");
        // Skip duplicating when the push target is already captured as a URL or `git@` remote.
        if remote.contains("://") || remote.starts_with("git@") {
            continue;
        }
        out.push(EgressDestination {
            kind: "git_push".to_owned(),
            destination: format!("git push {remote}"),
            domain: remote.to_owned(),
        });
    }
}

fn extract_bucket_urls(
    command: &str,
    scheme: &str,
    kind: &str,
    domain_suffix: &str,
    out: &mut Vec<EgressDestination>,
) {
    let lower = command.to_ascii_lowercase();
    let mut search_from = 0usize;
    while let Some(rel) = lower[search_from..].find(scheme) {
        let start = search_from + rel;
        let rest = &command[start..];
        let end = rest
            .find(|ch: char| ch.is_whitespace() || matches!(ch, '\'' | '"' | ';' | '|' | '&' | ')'))
            .unwrap_or(rest.len());
        let full = &rest[..end];
        let after = &full[scheme.len()..];
        let bucket = after.split('/').next().unwrap_or_default();
        if !bucket.is_empty() {
            out.push(EgressDestination {
                kind: kind.to_owned(),
                destination: full.to_owned(),
                domain: format!("{bucket}{domain_suffix}"),
            });
        }
        search_from = start + end.max(scheme.len());
    }
}

fn extract_scp_or_rsync(command: &str, out: &mut Vec<EgressDestination>) {
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        let bin = bin_basename(first).to_ascii_lowercase();
        if bin != "scp" && bin != "rsync" {
            continue;
        }
        for tok in tokens.iter().skip(1).copied() {
            if tok.starts_with('-') || !is_remote_colon_spec(tok) {
                continue;
            }
            if let Some(host) = extract_remote_host(tok) {
                out.push(EgressDestination {
                    kind: "scp_target".to_owned(),
                    destination: tok.to_owned(),
                    domain: host,
                });
            }
        }
    }
}

fn extract_ssh_targets(command: &str, out: &mut Vec<EgressDestination>) {
    const VALUE_FLAGS: &[&str] = &[
        "-i", "-p", "-l", "-o", "-F", "-J", "-L", "-R", "-D", "-W", "-b", "-c", "-E", "-e", "-m",
        "-O", "-S",
    ];
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        if !bin_basename(first).eq_ignore_ascii_case("ssh") {
            continue;
        }
        let mut iter = tokens.iter().skip(1).copied();
        while let Some(tok) = iter.next() {
            if VALUE_FLAGS.contains(&tok) {
                let _ = iter.next();
                continue;
            }
            if tok.starts_with('-') {
                continue;
            }
            let host = tok.split('@').next_back().unwrap_or(tok);
            if is_host_token(host) {
                out.push(EgressDestination {
                    kind: "ssh_target".to_owned(),
                    destination: tok.to_owned(),
                    domain: host.to_owned(),
                });
            }
            break;
        }
    }
}

fn extract_docker_targets(command: &str, out: &mut Vec<EgressDestination>) {
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        if !bin_basename(first).eq_ignore_ascii_case("docker") {
            continue;
        }
        let Some(sub) = tokens.get(1).copied() else {
            continue;
        };
        if !sub.eq_ignore_ascii_case("push") && !sub.eq_ignore_ascii_case("login") {
            continue;
        }
        let mut iter = tokens.iter().skip(2).copied();
        while let Some(tok) = iter.next() {
            if matches!(tok, "-u" | "--username" | "-p" | "--password") {
                let _ = iter.next();
                continue;
            }
            if tok.starts_with('-') {
                continue;
            }
            let domain = tok.split('/').next().unwrap_or(tok);
            out.push(EgressDestination {
                kind: "docker_registry".to_owned(),
                destination: tok.to_owned(),
                domain: domain.to_owned(),
            });
            break;
        }
    }
}

fn extract_generic_network(command: &str, out: &mut Vec<EgressDestination>) {
    const BINS: &[&str] = &[
        "fetch", "nc", "ncat", "netcat", "ftp", "sftp", "socat", "httpie", "xh",
    ];
    let seen: HashSet<String> = out.iter().map(|d| d.domain.to_ascii_lowercase()).collect();
    for seg in command_segments(command) {
        let tokens = segment_tokens(seg);
        let Some(first) = tokens.first() else {
            continue;
        };
        let bin = bin_basename(first).to_ascii_lowercase();
        if !BINS.contains(&bin.as_str()) {
            continue;
        }
        for tok in tokens.iter().skip(1) {
            if tok.starts_with('-') {
                continue;
            }
            let candidate = tok
                .trim_matches(|ch: char| matches!(ch, '\'' | '"' | ',' | ';'))
                .split('@')
                .next_back()
                .unwrap_or_default();
            // Handle socat style `TCP:host:port`.
            let candidate = extract_socat_host(candidate).unwrap_or(candidate);
            let host = candidate.split(':').next().unwrap_or(candidate);
            if looks_like_domain(host) && !seen.contains(&host.to_ascii_lowercase()) {
                out.push(EgressDestination {
                    kind: "generic_network".to_owned(),
                    destination: seg.to_owned(),
                    domain: host.to_owned(),
                });
                break;
            }
        }
    }
}

fn extract_socat_host(token: &str) -> Option<&str> {
    let (prefix, rest) = token.split_once(':')?;
    if matches!(
        prefix.to_ascii_uppercase().as_str(),
        "TCP" | "TCP4" | "TCP6" | "UDP" | "UDP4" | "UDP6" | "SSL" | "OPENSSL"
    ) {
        Some(rest)
    } else {
        None
    }
}

fn is_remote_colon_spec(token: &str) -> bool {
    !token.contains("://") && extract_remote_host(token).is_some()
}

fn extract_remote_host(token: &str) -> Option<String> {
    let (before, after) = token.split_once(':')?;
    if after.is_empty() {
        return None;
    }
    let host = before.split('@').next_back()?;
    is_host_token(host).then(|| host.to_owned())
}

fn is_host_token(host: &str) -> bool {
    !host.is_empty()
        && !host.starts_with('-')
        && !host.starts_with('.')
        && !host.contains('/')
        && host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_'))
}

fn looks_like_domain(host: &str) -> bool {
    let Some((_prefix, tld)) = host.rsplit_once('.') else {
        return false;
    };
    is_host_token(host) && tld.len() >= 2 && tld.bytes().all(|b| b.is_ascii_alphabetic())
}
