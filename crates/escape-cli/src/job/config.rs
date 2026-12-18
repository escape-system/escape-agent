//! Job conveyor configuration resolution.

use serde_json::Value;

/// Resolves lane concurrency limits from `jobs` config (falling back to `lanes`).
pub(crate) fn job_config(config: &escape_config::ConfigService) -> escape_jobs::JobConfig {
    let merged = config.merged();
    let val = merged.get("jobs").or_else(|| merged.get("lanes"));
    job_config_from_value(val)
}

pub(super) fn job_config_from_value(value: Option<&Value>) -> escape_jobs::JobConfig {
    let Some(value) = value.and_then(Value::as_object) else {
        return escape_jobs::JobConfig::default();
    };
    if value.get("lanes").is_some_and(Value::is_object) {
        return serde_json::from_value(Value::Object(value.clone())).unwrap_or_else(|error| {
            tracing::warn!(%error, "invalid `jobs`/`lanes` configuration; using defaults");
            escape_jobs::JobConfig::default()
        });
    }
    let mut cfg = escape_jobs::JobConfig::default();
    for (lane, value) in value {
        let Some(concurrency) = value.as_u64().and_then(|n| usize::try_from(n).ok()) else {
            tracing::warn!(%lane, "ignoring non-numeric lane concurrency");
            continue;
        };
        match lane.as_str() {
            "default" => cfg.default_concurrency = concurrency,
            "max_queue" => cfg.max_queue = concurrency,
            _ => {
                cfg.lanes.insert(lane.clone(), concurrency);
            }
        }
    }
    cfg
}
