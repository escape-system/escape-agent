//! Cloud Code Assist header styles, endpoint sets, and control-plane metadata helpers.

use super::{
    ANTIGRAVITY_ENDPOINT_DAILY, ANTIGRAVITY_ENDPOINT_PROD, ANTIGRAVITY_HUB_CHANGELISTS,
    ANTIGRAVITY_HUB_PLATFORM, ANTIGRAVITY_MANIFEST_URL, ANTIGRAVITY_NODE_API_CLIENT,
    GEMINI_CLI_API_CLIENT, GEMINI_CLI_CLIENT_METADATA, GEMINI_CLI_USER_AGENT,
    GOOGLE_OAUTH_AUTH_URL, GOOGLE_OAUTH_TOKEN_URL, GOOGLE_OAUTH_USERINFO_URL,
};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Request header/endpoint profile (`antigravity` Hub vs `gemini-cli` quota pool).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HeaderStyle {
    /// Consumer Antigravity Hub client (`daily-cloudcode-pa.googleapis.com`).
    Antigravity,
    /// Production Gemini CLI client (`cloudcode-pa.googleapis.com`).
    GeminiCli,
}

impl HeaderStyle {
    /// Canonical kebab-case identifier used in logs and quota keys.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Antigravity => "antigravity",
            Self::GeminiCli => "gemini-cli",
        }
    }
}

/// Concrete headers sent on Cloud Code Assist requests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HeaderSet {
    /// `User-Agent` header value.
    pub user_agent: String,
    /// Optional `X-Goog-Api-Client` header value.
    pub goog_api_client: Option<String>,
    /// Optional `Client-Metadata` header value.
    pub client_metadata: Option<String>,
}

impl HeaderSet {
    /// Convert to HTTP header name/value pairs preserving canonical header names.
    #[must_use]
    pub fn to_pairs(&self) -> Vec<(&'static str, String)> {
        let mut pairs = vec![("User-Agent", self.user_agent.clone())];
        if let Some(ref client) = self.goog_api_client {
            pairs.push(("X-Goog-Api-Client", client.clone()));
        }
        if let Some(ref meta) = self.client_metadata {
            pairs.push(("Client-Metadata", meta.clone()));
        }
        pairs
    }
}

/// Look up the known changelist (`cl=...`) for a Hub version string.
#[must_use]
pub fn lookup_changelist(version: &str) -> Option<&'static str> {
    ANTIGRAVITY_HUB_CHANGELISTS
        .iter()
        .find(|(v, _)| *v == version)
        .map(|(_, cl)| *cl)
}

/// Build the Antigravity Hub `User-Agent` string for a given version.
#[must_use]
pub fn antigravity_user_agent(version: &str) -> String {
    let cl_part = lookup_changelist(version)
        .map(|cl| format!("; cl={cl}"))
        .unwrap_or_default();
    format!("antigravity/hub/{version} (aidev_client; {ANTIGRAVITY_HUB_PLATFORM}{cl_part})")
}

/// Build the long Hub `User-Agent` used by `onboardUser` control-plane requests.
#[must_use]
pub fn antigravity_onboard_user_agent(version: &str) -> String {
    format!(
        "{} {ANTIGRAVITY_NODE_API_CLIENT}",
        antigravity_user_agent(version)
    )
}

/// Return the standard Hub headers for Antigravity generate/stream/load/quota calls.
#[must_use]
pub fn antigravity_headers(version: &str) -> HeaderSet {
    HeaderSet {
        user_agent: antigravity_user_agent(version),
        goog_api_client: None,
        client_metadata: None,
    }
}

/// Return Gemini CLI headers.
#[must_use]
pub fn gemini_cli_headers() -> HeaderSet {
    HeaderSet {
        user_agent: GEMINI_CLI_USER_AGENT.to_owned(),
        goog_api_client: Some(GEMINI_CLI_API_CLIENT.to_owned()),
        client_metadata: Some(GEMINI_CLI_CLIENT_METADATA.to_owned()),
    }
}

/// Return the header set matching a [`HeaderStyle`].
#[must_use]
pub fn headers_for_style(style: HeaderStyle, antigravity_version: &str) -> HeaderSet {
    match style {
        HeaderStyle::Antigravity => antigravity_headers(antigravity_version),
        HeaderStyle::GeminiCli => gemini_cli_headers(),
    }
}

/// Overridable endpoint set so deterministic tests can point at local mock servers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AntigravityEndpoints {
    /// OAuth consent URL (browser login).
    pub oauth_auth_url: String,
    /// OAuth token exchange / refresh URL.
    pub oauth_token_url: String,
    /// OAuth userinfo URL.
    pub oauth_userinfo_url: String,
    /// Antigravity daily Cloud Code endpoint.
    pub antigravity_endpoint: String,
    /// Production Gemini CLI Cloud Code endpoint.
    pub gemini_cli_endpoint: String,
    /// Antigravity Hub auto-updater manifest YAML URL.
    pub manifest_url: String,
}

impl Default for AntigravityEndpoints {
    fn default() -> Self {
        Self {
            oauth_auth_url: GOOGLE_OAUTH_AUTH_URL.to_owned(),
            oauth_token_url: GOOGLE_OAUTH_TOKEN_URL.to_owned(),
            oauth_userinfo_url: GOOGLE_OAUTH_USERINFO_URL.to_owned(),
            antigravity_endpoint: ANTIGRAVITY_ENDPOINT_DAILY.to_owned(),
            gemini_cli_endpoint: ANTIGRAVITY_ENDPOINT_PROD.to_owned(),
            manifest_url: ANTIGRAVITY_MANIFEST_URL.to_owned(),
        }
    }
}

impl AntigravityEndpoints {
    /// Construct endpoints all pointing at the same local mock HTTP origin (plus custom auth URL if needed).
    #[must_use]
    pub fn mock(origin: &str) -> Self {
        let base = origin.trim_end_matches('/');
        Self {
            oauth_auth_url: format!("{base}/o/oauth2/v2/auth"),
            oauth_token_url: format!("{base}/token"),
            oauth_userinfo_url: format!("{base}/userinfo"),
            antigravity_endpoint: base.to_owned(),
            gemini_cli_endpoint: base.to_owned(),
            manifest_url: format!("{base}/manifest/latest-arm64-mac.yml"),
        }
    }

    /// Return the base Cloud Code endpoint(s) for the requested [`HeaderStyle`].
    #[must_use]
    pub fn for_style(&self, style: HeaderStyle) -> Vec<&str> {
        match style {
            HeaderStyle::Antigravity => vec![self.antigravity_endpoint.as_str()],
            HeaderStyle::GeminiCli => vec![self.gemini_cli_endpoint.as_str()],
        }
    }

    /// Endpoints tried in order when calling `loadCodeAssist`.
    #[must_use]
    pub fn load_endpoints(&self) -> Vec<&str> {
        if self.antigravity_endpoint == self.gemini_cli_endpoint {
            vec![self.antigravity_endpoint.as_str()]
        } else {
            vec![
                self.antigravity_endpoint.as_str(),
                self.gemini_cli_endpoint.as_str(),
            ]
        }
    }
}

/// Build the Google API `Client-Metadata` header value (`"ideType=..."` or JSON).
#[must_use]
pub fn default_control_plane_metadata(project_id: Option<&str>) -> BTreeMap<String, String> {
    let mut map = BTreeMap::new();
    map.insert("ideType".to_owned(), "IDE_UNSPECIFIED".to_owned());
    map.insert("platform".to_owned(), "PLATFORM_UNSPECIFIED".to_owned());
    map.insert("pluginType".to_owned(), "GEMINI".to_owned());
    if let Some(pid) = project_id
        && !pid.is_empty()
    {
        map.insert("duetProject".to_owned(), pid.to_owned());
    }
    map
}
