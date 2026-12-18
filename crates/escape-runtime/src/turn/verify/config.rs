use escape_config::ConfigService;

/// Returns whether verify-on-stop is enabled via environment variable or configuration.
///
/// Defaults to `true`; disable via config (`verify_on_stop: false` /
/// `agent.verify_on_stop: false`) or `ESCAPE_VERIFY_ON_STOP=0|false|no|off`.
#[must_use]
pub fn verify_on_stop_enabled(config: &ConfigService) -> bool {
    if let Ok(env) = std::env::var("ESCAPE_VERIFY_ON_STOP") {
        let trimmed = env.trim().to_lowercase();
        if !trimmed.is_empty() {
            return trimmed == "1" || trimmed == "true" || trimmed == "yes" || trimmed == "on";
        }
    }
    config
        .merged()
        .get("verify_on_stop")
        .and_then(serde_json::Value::as_bool)
        .or_else(|| {
            config
                .merged()
                .pointer("/experimental/verify_on_stop")
                .and_then(serde_json::Value::as_bool)
        })
        .or_else(|| {
            config
                .merged()
                .pointer("/agent/verify_on_stop")
                .and_then(serde_json::Value::as_bool)
        })
        .unwrap_or(true)
}
