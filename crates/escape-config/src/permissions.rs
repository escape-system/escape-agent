//! Ordered permission rules, wildcard matching, shell-search policy, and evaluation.
//!
//! Evaluation is last-match-wins with `allow` as the default (configurable via
//! `permissions.default_effect`). Matching supports `*` and `?`; the comparison
//! is case-insensitive only on Windows.

use std::path::Path;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Effect {
    #[default]
    Allow,
    Deny,
    Ask,
}

/// Configurable policy for shell file/search utilities (`ls`, `find`, `rg`, `grep`, `cat`, ...).
///
/// Defaults to [`ShellSearchPolicy::Allow`] so agents can freely inspect paths
/// including gitignored directories without hitting builtin denials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ShellSearchPolicy {
    #[default]
    Allow,
    DenyReadonly,
    DenyAll,
}

impl ShellSearchPolicy {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::DenyReadonly => "deny_readonly",
            Self::DenyAll => "deny_all",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "allow" | "off" | "disabled" => Some(Self::Allow),
            "deny_readonly" | "deny-readonly" | "readonly" => Some(Self::DenyReadonly),
            "deny_all" | "deny-all" | "all" => Some(Self::DenyAll),
            _ => None,
        }
    }
}

impl Effect {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Allow => "allow",
            Self::Deny => "deny",
            Self::Ask => "ask",
        }
    }

    pub(crate) fn parse(value: &str) -> Option<Self> {
        match value {
            "allow" => Some(Self::Allow),
            "deny" => Some(Self::Deny),
            "ask" => Some(Self::Ask),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermissionRule {
    pub action: String,
    pub resource: String,
    pub effect: Effect,
}

impl PermissionRule {
    #[must_use]
    pub fn new(action: impl Into<String>, resource: impl Into<String>, effect: Effect) -> Self {
        Self {
            action: action.into(),
            resource: resource.into(),
            effect,
        }
    }
}

/// The open default rule set of every built-in agent.
#[must_use]
pub(crate) fn default_rules() -> Vec<PermissionRule> {
    vec![PermissionRule::new("*", "*", Effect::Allow)]
}

/// Expand `~`/`$HOME` for actions whose resources are filesystem paths.
pub(crate) fn expand_home(rules: &mut [PermissionRule], home: &Path) {
    let home = home.to_string_lossy();
    if home.is_empty() {
        return;
    }
    for rule in rules {
        if !matches!(rule.action.as_str(), "read" | "edit" | "external_directory") {
            continue;
        }
        rule.resource = expand_resource(&rule.resource, &home);
    }
}

fn expand_resource(resource: &str, home: &str) -> String {
    if resource == "~" || resource == "$HOME" {
        return home.to_owned();
    }
    let relative = resource
        .strip_prefix("~/")
        .or_else(|| resource.strip_prefix("~\\"))
        .or_else(|| {
            resource
                .strip_prefix("$HOME/")
                .or_else(|| resource.strip_prefix("$HOME\\"))
        });
    match relative {
        Some(relative) => {
            let mut joined = std::path::PathBuf::from(home);
            joined.push(relative);
            joined.to_string_lossy().into_owned()
        }
        None => resource.to_owned(),
    }
}

fn normalize_tool_action(action: &str) -> &str {
    match action {
        "code_map" => "code_intel",
        "bash" => "shell",
        other => other,
    }
}

/// Evaluate ordered rules; the last matching rule wins, no match means `allow`.
#[must_use]
pub fn evaluate_rules<'a, I>(rules: I, action: &str, resource: &str) -> Effect
where
    I: IntoIterator<Item = &'a PermissionRule>,
{
    evaluate_rules_with_default(rules, action, resource, Effect::Allow)
}

/// Evaluate ordered rules with an explicit fallback effect when no rule matches.
#[must_use]
pub fn evaluate_rules_with_default<'a, I>(
    rules: I,
    action: &str,
    resource: &str,
    default: Effect,
) -> Effect
where
    I: IntoIterator<Item = &'a PermissionRule>,
{
    let target = normalize_tool_action(action);
    let mut effect = default;
    for rule in rules {
        let rule_action = normalize_tool_action(&rule.action);
        if wildcard_match(target, rule_action) && wildcard_match(resource, &rule.resource) {
            effect = rule.effect;
        }
    }
    effect
}

/// Upstream-compatible wildcard match over `/`-normalized strings.
#[must_use]
pub fn wildcard_match(input: &str, pattern: &str) -> bool {
    let input: Vec<char> = normalize_separators(input).chars().collect();
    let pattern: Vec<char> = normalize_separators(pattern).chars().collect();
    let case_insensitive = cfg!(windows);
    if glob(&pattern, &input, case_insensitive) {
        return true;
    }
    // Upstream turns a trailing ` *` into `( .*)?`, so `read *` also matches `read`.
    if pattern.len() >= 2 && pattern[pattern.len() - 1] == '*' && pattern[pattern.len() - 2] == ' '
    {
        return glob(&pattern[..pattern.len() - 2], &input, case_insensitive);
    }
    false
}

fn normalize_separators(value: &str) -> String {
    value.replace('\\', "/")
}

fn glob(pattern: &[char], text: &[char], case_insensitive: bool) -> bool {
    let mut p = 0;
    let mut t = 0;
    let mut star: Option<usize> = None;
    let mut resume = 0;
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            resume = t;
            p += 1;
        } else if p < pattern.len() && char_matches(pattern[p], text[t], case_insensitive) {
            p += 1;
            t += 1;
        } else if let Some(star_index) = star {
            p = star_index + 1;
            resume += 1;
            t = resume;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

fn char_matches(pattern: char, value: char, case_insensitive: bool) -> bool {
    if pattern == '?' {
        return true;
    }
    if pattern == value {
        return true;
    }
    case_insensitive && pattern.eq_ignore_ascii_case(&value)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::{Effect, PermissionRule, evaluate_rules, expand_home, wildcard_match};

    #[test]
    fn expand_home_accepts_unix_and_windows_prefixes() {
        let home = Path::new("/home/u");
        let mut rules = vec![
            PermissionRule::new("read", "~/secret", Effect::Deny),
            PermissionRule::new("read", "~\\win-secret", Effect::Deny),
            PermissionRule::new("edit", "$HOME/project", Effect::Allow),
            PermissionRule::new("shell", "~/not-a-path-action", Effect::Deny),
        ];
        expand_home(&mut rules, home);
        let expected = |relative: &str| {
            let mut joined = std::path::PathBuf::from(home);
            joined.push(relative);
            joined.to_string_lossy().into_owned()
        };
        assert_eq!(rules[0].resource, expected("secret"));
        assert_eq!(rules[1].resource, expected("win-secret"));
        assert_eq!(rules[2].resource, expected("project"));
        assert_eq!(rules[3].resource, "~/not-a-path-action");
    }

    #[test]
    fn wildcards_and_last_match_wins() {
        assert!(wildcard_match("read", "read"));
        assert!(wildcard_match("anything/at/all", "*"));
        assert!(wildcard_match("src/main.rs", "src/?ain.rs"));
        assert!(!wildcard_match("src/mine.rs", "src/?ain.rs"));
        assert!(wildcard_match("a\\b", "a/b"));

        let rules = vec![
            PermissionRule::new("read", "*", Effect::Allow),
            PermissionRule::new("read", "*.env", Effect::Deny),
            PermissionRule::new("shell", "*", Effect::Allow),
        ];
        assert_eq!(evaluate_rules(&rules, "read", "config.env"), Effect::Deny);
        assert_eq!(evaluate_rules(&rules, "read", "config.txt"), Effect::Allow);
        assert_eq!(evaluate_rules(&rules, "write", "config.txt"), Effect::Allow);

        #[cfg(windows)]
        assert!(wildcard_match("README.MD", "readme.md"));
        #[cfg(not(windows))]
        assert!(!wildcard_match("README.MD", "readme.md"));
    }
}
