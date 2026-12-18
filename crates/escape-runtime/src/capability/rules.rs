//! Permission rule evaluation (last-match-wins agent/session rules plus the
//! shell pipeline/nested/wrapper splitter) for the single PDP.

use std::path::Path;

use escape_config::{Effect as ConfigEffect, PermissionRule, ShellSearchPolicy};

use super::actions::normalize_tool_name;
use super::denial::command_uses_shell_search;

pub(crate) struct RuleView<'a> {
    pub(crate) config: &'a escape_config::ConfigService,
    pub(crate) agent_id: &'a str,
    pub(crate) session_rules: &'a [PermissionRule],
}

impl<'a> RuleView<'a> {
    pub(crate) fn new(
        config: &'a escape_config::ConfigService,
        agent_id: &'a str,
        session_rules: &'a [PermissionRule],
    ) -> Self {
        Self {
            config,
            agent_id,
            session_rules,
        }
    }

    pub(crate) fn effect(&self, action: &str, resource: &str) -> ConfigEffect {
        let mut effect = self.config.evaluate(Some(self.agent_id), action, resource);
        let mut explicit_session_override = false;
        for rule in self.session_rules {
            if escape_config::wildcard_match(action, &rule.action)
                && escape_config::wildcard_match(resource, &rule.resource)
            {
                effect = rule.effect;
                explicit_session_override = true;
            }
        }
        if !explicit_session_override
            && effect == ConfigEffect::Allow
            && normalize_tool_name(action) == "shell"
            && self.shell_search_policy_denies(resource)
        {
            return ConfigEffect::Deny;
        }
        effect
    }

    pub(crate) fn shell_search_policy_denies(&self, resource: &str) -> bool {
        match self.config.shell_search_policy() {
            ShellSearchPolicy::Allow => false,
            ShellSearchPolicy::DenyReadonly => {
                matches!(self.agent_id, "explore" | "heavy") && command_uses_shell_search(resource)
            }
            ShellSearchPolicy::DenyAll => command_uses_shell_search(resource),
        }
    }

    pub(crate) fn action_effect(&self, action: &str, resource: &str) -> ConfigEffect {
        if normalize_tool_name(action) != "shell" {
            return self.effect(action, resource);
        }
        self.shell_effect(resource, 0)
    }

    fn shell_effect(&self, resource: &str, depth: usize) -> ConfigEffect {
        let normalized = escape_tools::capability::strip_inert_heredocs(resource);
        let resource = normalized.as_str();
        let mut effect = self.effect("shell", resource);
        if depth >= 6 {
            return effect;
        }
        let mut prev_pipeline_ok = true;
        for segment in escape_tools::capability::split_shell_pipeline_segments(resource) {
            let trimmed = segment.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if segment.piped_from_prev
                && prev_pipeline_ok
                && escape_tools::capability::is_piped_stream_shaper(trimmed)
            {
                continue;
            }
            let mut seg_effect = self.effect("shell", trimmed);
            let tokens = escape_tools::capability::tokenize_shell(trimmed);
            let start = escape_tools::capability::strip_command_wrappers(&tokens);
            if start < tokens.len() {
                let tail = &tokens[start..];
                if start > 0 {
                    let unwrapped = tail.join(" ");
                    seg_effect = stricter(seg_effect, self.effect("shell", &unwrapped));
                }
                if let Some(bin) = Path::new(&tail[0]).file_name().and_then(|n| n.to_str())
                    && bin != tail[0]
                {
                    let mut normalized = Vec::with_capacity(tail.len());
                    normalized.push(bin.to_owned());
                    normalized.extend(tail[1..].iter().cloned());
                    seg_effect = stricter(seg_effect, self.effect("shell", &normalized.join(" ")));
                }
            }
            for nested in escape_tools::capability::nested_shell_commands(trimmed) {
                seg_effect = stricter(seg_effect, self.shell_effect(&nested, depth + 1));
            }
            prev_pipeline_ok = seg_effect == ConfigEffect::Allow;
            effect = stricter(effect, seg_effect);
        }
        effect
    }

    pub(crate) fn denial_source(&self, action: &str, resource: &str) -> &'static str {
        let normalized = normalize_tool_name(action);
        let mut last_session_effect = None;
        for rule in self.session_rules {
            if escape_config::wildcard_match(normalized, &rule.action)
                && escape_config::wildcard_match(resource, &rule.resource)
            {
                last_session_effect = Some(rule.effect);
            }
        }
        if last_session_effect == Some(ConfigEffect::Deny) {
            return "session_rule";
        }
        if normalized == "shell" && self.shell_search_policy_denies(resource) {
            return "builtin";
        }
        "agent"
    }
}

pub(crate) fn stricter_effect(left: ConfigEffect, right: ConfigEffect) -> ConfigEffect {
    match (left, right) {
        (ConfigEffect::Deny, _) | (_, ConfigEffect::Deny) => ConfigEffect::Deny,
        (ConfigEffect::Ask, _) | (_, ConfigEffect::Ask) => ConfigEffect::Ask,
        _ => ConfigEffect::Allow,
    }
}

fn stricter(left: ConfigEffect, right: ConfigEffect) -> ConfigEffect {
    stricter_effect(left, right)
}
