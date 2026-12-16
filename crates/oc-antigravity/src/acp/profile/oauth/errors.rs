const NATIVE_CLI_NO_BROWSER_PREFIX: &str = "No browser is available here";

/// True when the JSON-RPC error indicates the profile needs interactive Google sign-in.
#[must_use]
pub fn is_sign_in_required_rpc(code: i64, message: &str) -> bool {
    code == -32000 || (code == -32603 && message.starts_with(NATIVE_CLI_NO_BROWSER_PREFIX))
}

/// Maps cryptic Antigravity RPC auth/session error codes into actionable user messages.
#[must_use]
pub fn friendly_auth_error(method: &str, code: i64, message: &str, uses_browser: bool) -> String {
    if message.contains("SUBSCRIPTION_REQUIRED") {
        return "Google requires an eligible Antigravity subscription for this account.".to_owned();
    }
    let lower = message.to_ascii_lowercase();
    if lower.contains("access_denied")
        || lower.contains("denied access")
        || lower.contains("cancelled")
    {
        return "Google sign-in was not approved. Start sign-in again.".to_owned();
    }
    if method == "session/new" && code == -32603 {
        return "Antigravity authenticated, but could not initialize a session or load models."
            .to_owned();
    }
    if !uses_browser && code == -32602 {
        return "Antigravity rejected the configured credentials. Check your Antigravity ACP settings."
            .to_owned();
    }
    message.to_owned()
}
