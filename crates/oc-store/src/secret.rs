//! Secret detector for durable cross-session project boxes.
//!
//! Every shape names a rule and is compiled once. Detection returns the rule,
//! never the matched text, so errors never leak credentials.

use std::sync::LazyLock;

use regex::Regex;

use crate::error::StoreError;

/// Credential shape matched by [`detect_secret`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretRule {
    /// PEM private key block.
    PrivateKey,
    /// OpenAI-style `sk-...` key.
    OpenAiKey,
    /// GitHub personal access token (`ghp_...`).
    GitHubToken,
    /// Slack token (`xox*-...`).
    SlackToken,
    /// AWS access key ID (`AKIA...`).
    AwsAccessKey,
    /// Compact JWT (`eyJ...`).
    Jwt,
    /// `password=...` or `api_key=...` assignment.
    CredentialAssignment,
}

impl SecretRule {
    /// Stable rule name safe to show in error responses.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::PrivateKey => "private_key",
            Self::OpenAiKey => "openai_key",
            Self::GitHubToken => "github_token",
            Self::SlackToken => "slack_token",
            Self::AwsAccessKey => "aws_access_key",
            Self::Jwt => "jwt",
            Self::CredentialAssignment => "credential_assignment",
        }
    }
}

struct Rule {
    rule: SecretRule,
    pattern: Regex,
}

static RULES: LazyLock<Vec<Rule>> = LazyLock::new(|| {
    [
        (
            SecretRule::PrivateKey,
            r"(?i)-----BEGIN(?: [A-Z0-9]+)* PRIVATE KEY-----",
        ),
        (SecretRule::OpenAiKey, r"(?i)\bsk-[A-Za-z0-9_-]{16,}"),
        (SecretRule::GitHubToken, r"(?i)\bghp_[A-Za-z0-9]{20,}"),
        (
            SecretRule::SlackToken,
            r"(?i)\bxox[baprs]-[A-Za-z0-9-]{10,}",
        ),
        (SecretRule::AwsAccessKey, r"(?i)\bAKIA[0-9A-Z]{16}\b"),
        (
            SecretRule::Jwt,
            r"(?i)\beyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{8,}",
        ),
        (
            SecretRule::CredentialAssignment,
            r#"(?i)\b(?:password|api[_-]?key)\s*[=:]\s*["']?[^\s"']{3,}"#,
        ),
    ]
    .into_iter()
    .map(|(rule, source)| Rule {
        rule,
        pattern: Regex::new(source).expect("static secret pattern must compile"),
    })
    .collect()
});

/// Returns the first credential rule matching `text`, if any.
#[must_use]
pub fn detect_secret(text: &str) -> Option<SecretRule> {
    RULES
        .iter()
        .find(|rule| rule.pattern.is_match(text))
        .map(|rule| rule.rule)
}

/// Rejects `text` when it contains a credential shape without echoing it.
pub fn ensure_no_secret(text: &str) -> Result<(), StoreError> {
    match detect_secret(text) {
        Some(rule) => Err(StoreError::Invalid(format!(
            "project box text rejected by secret detector (rule `{}`)",
            rule.as_str()
        ))),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_credential_shapes_without_leaking_text() {
        let aws = "AKIAIOSFODNN7EXAMPLE";
        assert_eq!(detect_secret(aws), Some(SecretRule::AwsAccessKey));
        let err = ensure_no_secret(aws).unwrap_err().to_string();
        assert!(err.contains("aws_access_key"), "{err}");
        assert!(!err.contains(aws), "{err}");
        assert_eq!(
            detect_secret("api_key=abc123"),
            Some(SecretRule::CredentialAssignment)
        );
        assert_eq!(detect_secret("ordinary architecture note"), None);
    }
}
