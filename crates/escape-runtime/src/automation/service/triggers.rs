
fn resolve_trigger_tz<F>(
    trigger: &AutomationTrigger,
    existing_tz: Option<&str>,
    default_fn: F,
) -> Result<String, AutomationError>
where
    F: FnOnce() -> String,
{
    if trigger.is_event() {
        return Err(AutomationError::InvalidRequest(
            "MCP event watch delivery is not supported yet".to_owned(),
        ));
    }
    match trigger.tz().map(str::trim).filter(|s| !s.is_empty()) {
        Some(tz) => resolve_timezone(Some(tz))
            .map_err(|err| AutomationError::InvalidRequest(err.to_string())),
        None => Ok(existing_tz.map_or_else(default_fn, str::to_owned)),
    }
}

fn validate_expires(
    raw: Option<&str>,
    tz: &str,
    now_ms: i64,
) -> Result<Option<i64>, AutomationError> {
    let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(None);
    };
    parse_automation_time_ms(text, tz, now_ms)
        .map(Some)
        .map_err(|err| AutomationError::InvalidRequest(err.to_string()))
}

fn validate_and_schedule_trigger(
    trigger: &AutomationTrigger,
    tz: &str,
    now_ms: i64,
) -> Result<(AutomationTrigger, i64), AutomationError> {
    match trigger {
        AutomationTrigger::At { at, .. } => {
            let trimmed = at.trim();
            let due_ms = parse_automation_time_ms(trimmed, tz, now_ms)
                .map_err(|err| AutomationError::InvalidRequest(err.to_string()))?;
            let frozen = if is_relative_in_expr(trimmed) {
                format_iso_in_tz(due_ms, "UTC")
            } else {
                trimmed.to_owned()
            };
            Ok((
                AutomationTrigger::At {
                    at: frozen,
                    tz: Some(tz.to_owned()),
                },
                due_ms,
            ))
        }
        AutomationTrigger::Every { every, .. } => {
            let trimmed = every.trim();
            let interval_ms = parse_duration_ms(trimmed)
                .map_err(|err| AutomationError::InvalidRequest(err.to_string()))?;
            if interval_ms < MIN_PROMPT_INTERVAL_MS {
                return Err(AutomationError::InvalidRequest(format!(
                    "`every` interval must be at least {} seconds",
                    MIN_PROMPT_INTERVAL_MS / 1_000
                )));
            }
            let interval_i64 = i64::try_from(interval_ms).map_err(|_| {
                AutomationError::InvalidRequest("`every` interval overflows i64".to_owned())
            })?;
            let next_due = now_ms.checked_add(interval_i64).ok_or_else(|| {
                AutomationError::InvalidRequest("`every` next due time overflows i64".to_owned())
            })?;
            Ok((
                AutomationTrigger::Every {
                    every: trimmed.to_owned(),
                    tz: Some(tz.to_owned()),
                },
                next_due,
            ))
        }
        AutomationTrigger::Cron { cron, .. } => {
            let trimmed = cron.trim();
            let next_due = next_cron_after_tz(trimmed, tz, now_ms)
                .map_err(|err| AutomationError::InvalidRequest(err.to_string()))?;
            Ok((
                AutomationTrigger::Cron {
                    cron: trimmed.to_owned(),
                    tz: Some(tz.to_owned()),
                },
                next_due,
            ))
        }
        AutomationTrigger::Event { .. } => Err(AutomationError::InvalidRequest(
            "MCP event watch delivery is not supported yet".to_owned(),
        )),
    }
}

fn is_relative_in_expr(raw: &str) -> bool {
    let bytes = raw.as_bytes();
    bytes.len() > 2
        && (bytes[0] == b'i' || bytes[0] == b'I')
        && (bytes[1] == b'n' || bytes[1] == b'N')
        && bytes[2].is_ascii_whitespace()
}

fn parse_session_rules(session: Option<&SessionInfo>) -> Vec<PermissionRule> {
    let Some(info) = session else {
        return Vec::new();
    };
    let Some(perms) = info.permissions.as_ref() else {
        return Vec::new();
    };
    perms
        .iter()
        .map(|rule| PermissionRule {
            action: rule.action.clone(),
            resource: rule.resource.clone(),
            effect: match rule.effect {
                escape_types::Effect::Allow => ConfigEffect::Allow,
                escape_types::Effect::Ask => ConfigEffect::Ask,
                escape_types::Effect::Deny => ConfigEffect::Deny,
            },
        })
        .collect()
}
