use std::time::Duration;

use url::Url;

use crate::acp::error::{AcpError, Result};

use super::authorization::{MAX_AUTHORIZATION_URL_LEN, PendingOAuthAuthorization};

/// Forwards a validated loopback callback directly to `agy`'s local OAuth listener (no proxy/redirects).
pub async fn forward_loopback_callback(callback: &Url) -> Result<()> {
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|err| AcpError::Transport(err.to_string()))?;
    let resp = client.get(callback.as_str()).send().await.map_err(|_| {
        AcpError::Transport(
            "Could not deliver the sign-in response. Start sign-in again.".to_owned(),
        )
    })?;
    if !resp.status().is_success() {
        return Err(AcpError::Transport(
            "Antigravity callback listener rejected the sign-in response.".to_owned(),
        ));
    }
    Ok(())
}

/// Validates input to `agy acp --login` (either short authorization code or full callback URL).
#[must_use]
pub fn validate_login_code_response(
    pending: &PendingOAuthAuthorization,
    response: &str,
) -> Option<String> {
    let value = response.trim();
    if !value.is_empty()
        && value.len() <= 2048
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'/' | b'~' | b'-'))
    {
        return Some(value.to_owned());
    }
    if value.len() > MAX_AUTHORIZATION_URL_LEN || value.chars().any(char::is_whitespace) {
        return None;
    }
    let url = Url::parse(value).ok()?;
    let base = format!("{}{}", url.origin().ascii_serialization(), url.path());
    if base != pending.redirect_uri || !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    let mut states = Vec::new();
    let mut codes = Vec::new();
    for (k, v) in url.query_pairs() {
        match k.as_ref() {
            "state" => states.push(v.into_owned()),
            "code" => codes.push(v.into_owned()),
            _ => {}
        }
    }
    if states.len() == 1 && states[0] == pending.state && codes.len() == 1 && !codes[0].is_empty() {
        Some(value.to_owned())
    } else {
        None
    }
}
