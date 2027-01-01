
fn subagent_model_overrides_json(overrides: &KeyHealthSubagentModelOverrides) -> Option<Value> {
    let mut map = Map::new();
    if let Some(default_model) = overrides
        .default_model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert(
            "defaultModel".to_owned(),
            Value::String(default_model.to_owned()),
        );
    }
    if let Some(key) = overrides
        .key
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("key".to_owned(), Value::String(key.to_owned()));
    }
    if !overrides.agents.is_empty() {
        let mut agents = Map::new();
        for (agent, model_ref) in &overrides.agents {
            agents.insert(agent.clone(), Value::String(model_ref.clone()));
        }
        map.insert("agents".to_owned(), Value::Object(agents));
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

fn provider_json(
    provider: &KeyHealthProvider,
    models: Option<&[KeyHealthModel]>,
    stats: Option<&KeyHealthProviderModelStats>,
) -> Value {
    let mut map = Map::new();
    map.insert(
        "providerID".to_owned(),
        Value::String(provider.provider_id.clone()),
    );
    map.insert(
        "keys".to_owned(),
        Value::Array(provider.keys.iter().map(key_json).collect()),
    );
    if let Some(models) = models
        && !models.is_empty()
    {
        map.insert(
            "models".to_owned(),
            Value::Array(models.iter().map(model_json).collect()),
        );
    }
    if let Some(stats) = stats
        && stats.truncated
    {
        map.insert("totalModels".to_owned(), json!(stats.total_models));
        map.insert("truncated".to_owned(), Value::Bool(true));
    }
    Value::Object(map)
}

fn model_json(model: &KeyHealthModel) -> Value {
    let mut map = Map::new();
    map.insert("id".to_owned(), Value::String(model.model_id.clone()));
    map.insert("ref".to_owned(), Value::String(model.reference.clone()));
    map.insert("name".to_owned(), Value::String(model.name.clone()));
    if let Some(limit) = model.context_limit {
        map.insert("contextLimit".to_owned(), json!(limit));
    }
    if let Some(limit) = model.output_limit {
        map.insert("outputLimit".to_owned(), json!(limit));
    }
    map.insert("tools".to_owned(), Value::Bool(model.tools));
    if !model.variants.is_empty() {
        map.insert("variants".to_owned(), json!(model.variants));
    }
    if let (Some(input), Some(output)) = (model.cost_input_usd, model.cost_output_usd) {
        map.insert(
            "costUsdPer1M".to_owned(),
            json!({ "input": input, "output": output }),
        );
    }
    if model.favorite {
        map.insert("favorite".to_owned(), Value::Bool(true));
    }
    if let Some(note) = model
        .note
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        map.insert("note".to_owned(), Value::String(note.to_owned()));
    }
    if let Some(kind) = &model.unavailable_kind {
        let mut unavail = Map::new();
        unavail.insert("kind".to_owned(), Value::String(kind.clone()));
        if let Some(until) = model.unavailable_until_ms {
            unavail.insert("untilMs".to_owned(), json!(until));
        }
        map.insert("unavailable".to_owned(), Value::Object(unavail));
    }
    if model.remaining_percent.is_some()
        || model.remaining_requests.is_some()
        || model.quota_limited.is_some()
    {
        let mut quota = Map::new();
        if let Some(pct) = model.remaining_percent {
            quota.insert("remainingPercent".to_owned(), json!(pct));
        }
        if let Some(reqs) = model.remaining_requests {
            quota.insert("remainingRequests".to_owned(), json!(reqs));
        }
        if let Some(reserve) = model.quota_reserve_percent.filter(|pct| *pct > 0) {
            quota.insert("reservePercent".to_owned(), json!(reserve));
        }
        if let Some(limited) = model.quota_limited {
            quota.insert("limited".to_owned(), json!(limited));
        }
        map.insert("quota".to_owned(), Value::Object(quota));
    }
    if !model.allowed_agents.is_empty() {
        map.insert("allowedAgents".to_owned(), json!(model.allowed_agents));
    }
    Value::Object(map)
}

fn session_selection_json(selection: &KeyHealthSessionSelection) -> Value {
    let mut entry = Map::new();
    entry.insert(
        "sessionID".to_owned(),
        Value::String(selection.session_id.clone()),
    );
    entry.insert("agent".to_owned(), Value::String(selection.agent.clone()));
    if let Some(title) = selection
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        entry.insert("title".to_owned(), Value::String(title.to_owned()));
    }
    if let Some(peer_id) = &selection.peer_id {
        entry.insert("peerID".to_owned(), Value::String(peer_id.clone()));
    }
    if let Some(coordinator_id) = &selection.coordinator_id {
        entry.insert(
            "coordinatorID".to_owned(),
            Value::String(coordinator_id.clone()),
        );
    }
    entry.insert("model".to_owned(), Value::String(selection.model.clone()));
    if let Some(credential_id) = &selection.credential_id {
        entry.insert(
            "credentialID".to_owned(),
            Value::String(credential_id.clone()),
        );
    }
    if let Some(label) = &selection.credential_label {
        entry.insert("credentialLabel".to_owned(), Value::String(label.clone()));
    }
    if let Some(source) = &selection.credential_source {
        entry.insert("credentialSource".to_owned(), Value::String(source.clone()));
    }
    Value::Object(entry)
}

/// One key, with every optional field omitted rather than `null`.
fn key_json(key: &KeyHealthKey) -> Value {
    let mut map = Map::new();
    if let Some(credential_id) = &key.credential_id {
        map.insert(
            "credentialID".to_owned(),
            Value::String(credential_id.clone()),
        );
    }
    if let Some(label) = &key.label {
        map.insert("label".to_owned(), Value::String(label.clone()));
    }
    map.insert("active".to_owned(), Value::Bool(key.active));
    map.insert("limited".to_owned(), Value::Bool(key.limited));
    if key.limited {
        if let Some(until) = key.cooldown_until_ms {
            map.insert("cooldownUntilMs".to_owned(), json!(until));
        }
        if let Some(kind) = &key.kind {
            map.insert("kind".to_owned(), Value::String(kind.clone()));
        }
        if let Some(failures) = key.failures {
            map.insert("failures".to_owned(), json!(failures));
        }
    }
    if let Some(source) = &key.source {
        map.insert("source".to_owned(), Value::String(source.clone()));
    }
    Value::Object(map)
}

/// One-line paraphrase target for the model.
fn summarize(providers: &[KeyHealthProvider], filter: Option<&str>) -> String {
    if providers.is_empty() {
        return match filter {
            Some(id) => format!("no stored keys or cooldowns for provider `{id}`"),
            None => "no provider keys are configured".to_owned(),
        };
    }
    let mut parts = Vec::with_capacity(providers.len());
    for provider in providers {
        let total = provider.keys.len();
        let cooling: Vec<&KeyHealthKey> = provider.keys.iter().filter(|key| key.limited).collect();
        let usable = total.saturating_sub(cooling.len());
        if cooling.is_empty() {
            parts.push(format!(
                "{total} {} for {}, all healthy",
                key_word(total),
                provider.provider_id
            ));
            continue;
        }
        let mut kinds: Vec<&str> = cooling
            .iter()
            .filter_map(|key| key.kind.as_deref())
            .collect();
        kinds.sort_unstable();
        kinds.dedup();
        let kind = if kinds.is_empty() {
            String::new()
        } else {
            format!(" ({})", kinds.join("/"))
        };
        let until = cooling
            .iter()
            .filter_map(|key| key.cooldown_until_ms)
            .min()
            .map_or_else(String::new, |until| format!(" until {}", clock(until)));
        parts.push(format!(
            "{usable} usable {} for {}; {} {} cooling down{kind}{until}",
            key_word(usable),
            provider.provider_id,
            cooling.len(),
            key_word(cooling.len()),
        ));
    }
    parts.join("; ")
}

fn key_word(count: usize) -> &'static str {
    if count == 1 { "key" } else { "keys" }
}

/// `YYYY-MM-DD HH:MM UTC` for cooldowns on another UTC day, or `HH:MM UTC` on the current day.
fn clock(ms: i64) -> String {
    let target_day = ms.div_euclid(86_400_000);
    let today_day = now_ms().div_euclid(86_400_000);
    let minutes = ms.div_euclid(60_000).rem_euclid(1_440);
    if target_day == today_day {
        format!("{:02}:{:02} UTC", minutes / 60, minutes % 60)
    } else {
        let (y, m, d) = civil_from_days(target_day);
        format!(
            "{y:04}-{m:02}-{d:02} {:02}:{:02} UTC",
            minutes / 60,
            minutes % 60
        )
    }
}

/// Howard Hinnant's civil-from-days conversion (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let shifted = z + 719_468;
    let era = if shifted >= 0 {
        shifted
    } else {
        shifted - 146_096
    } / 146_097;
    let doe = u64::try_from(shifted - era * 146_097).unwrap_or(0);
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = i64::try_from(yoe).unwrap_or(0) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (
        year,
        u32::try_from(m).unwrap_or(1),
        u32::try_from(d).unwrap_or(1),
    )
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            i64::try_from(duration.as_millis()).unwrap_or(i64::MAX)
        })
}
