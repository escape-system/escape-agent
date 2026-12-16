//! Deterministic `post_tool_use` secret redactor for tool outputs.

/// Deterministic `post_tool_use` secret redactor scrubbing known credential token
/// formats before tool outputs re-enter the LLM conversation.
#[must_use]
pub fn redact_sensitive_output(text: &str) -> Option<String> {
    const TOKEN_PREFIXES: &[&str] = &[
        "AIza",
        "sk-ant-",
        "sk-proj-",
        "sk-",
        "ya29.",
        "1//0",
        "ghp_",
        "gho_",
        "github_pat_",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "npm_",
        "eyJ",
    ];
    let has_pem = text.contains("PRIVATE KEY-----") || text.contains("PRIVATE KEY BLOCK-----");
    let has_prefix = TOKEN_PREFIXES.iter().any(|prefix| text.contains(prefix));
    if !has_pem && !has_prefix {
        return None;
    }

    let mut out = text.to_owned();
    let mut changed = false;

    for marker in [
        "-----BEGIN PRIVATE KEY-----",
        "-----BEGIN RSA PRIVATE KEY-----",
        "-----BEGIN EC PRIVATE KEY-----",
        "-----BEGIN OPENSSH PRIVATE KEY-----",
        "-----BEGIN ENCRYPTED PRIVATE KEY-----",
        "-----BEGIN DSA PRIVATE KEY-----",
        "-----BEGIN PGP PRIVATE KEY BLOCK-----",
    ] {
        while let Some(start) = out.find(marker) {
            let end = out[start + marker.len()..]
                .find("-----END")
                .and_then(|rel| {
                    let abs = start + marker.len() + rel;
                    out[abs..]
                        .find("-----\n")
                        .map(|eol| abs + eol + 5)
                        .or_else(|| out[abs..].find("KEY-----").map(|eol| abs + eol + 8))
                        .or_else(|| out[abs..].find("BLOCK-----").map(|eol| abs + eol + 10))
                })
                // If PEM output was truncated before `-----END`, scrub until the
                // next `-----BEGIN` block or EOF rather than leaking base64 lines.
                .unwrap_or_else(|| {
                    out[start + marker.len()..]
                        .find("-----BEGIN ")
                        .map_or(out.len(), |rel| start + marker.len() + rel)
                });
            out.replace_range(start..end, "[REDACTED_PRIVATE_KEY]");
            changed = true;
        }
    }

    for prefix in TOKEN_PREFIXES {
        let mut search_from = 0_usize;
        while let Some(rel) = out[search_from..].find(prefix) {
            let start = search_from + rel;
            // Require word boundary or delimiter ahead of prefix so ordinary words aren't matched.
            let prev_ok = start == 0 || !out.as_bytes()[start - 1].is_ascii_alphanumeric();
            let mut end = start + prefix.len();
            while end < out.len() {
                let b = out.as_bytes()[end];
                if b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/') {
                    end += 1;
                } else {
                    break;
                }
            }
            let slice = &out[start..end];
            let shape_ok = *prefix != "eyJ" || slice.matches('.').count() >= 2;
            if prev_ok && shape_ok && end - start >= 18 {
                out.replace_range(start..end, "[REDACTED_SECRET]");
                search_from = start + "[REDACTED_SECRET]".len();
                changed = true;
            } else {
                search_from = start + prefix.len();
            }
        }
    }

    changed.then_some(out)
}
