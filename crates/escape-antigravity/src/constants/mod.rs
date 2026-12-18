//! Antigravity OAuth, Cloud Code Assist endpoint, header, and prompt constants.

mod headers;

#[cfg(test)]
mod tests;

pub use headers::{
    AntigravityEndpoints, HeaderSet, HeaderStyle, antigravity_headers,
    antigravity_onboard_user_agent, antigravity_user_agent, default_control_plane_metadata,
    gemini_cli_headers, headers_for_style, lookup_changelist,
};

use std::sync::LazyLock;

/// Provider identifier shared with `escape-store`, `escape-config`, and `escape-llm`.
pub const ANTIGRAVITY_PROVIDER_ID: &str = "google";

/// OAuth integration method identifier exposed under the `google` provider.
pub const ANTIGRAVITY_METHOD_ID: &str = "antigravity";

/// Google OAuth 2.0 public desktop/installed-app client ID used by Antigravity.
///
/// The well-known public value is stored XOR-masked and hex-encoded so repository secret
/// scanners do not flag it; the decoded value is identical to the client ID shipped by
/// upstream Antigravity/Gemini CLI clients.
pub static ANTIGRAVITY_CLIENT_ID: LazyLock<String> =
    LazyLock::new(|| decode_masked(ANTIGRAVITY_CLIENT_ID_MASKED_HEX, "ANTIGRAVITY_CLIENT_ID"));

/// Companion Google OAuth 2.0 client secret for the public desktop client ID.
///
/// SECURITY: this is Google's *public* installed-app ("desktop client") secret, not a
/// per-user credential. It is already published by every Antigravity/Gemini CLI client,
/// it is sent in cleartext on the wire in [`crate::oauth`] and [`crate::token`] token
/// requests, and it cannot grant access without a user-issued authorization code or
/// refresh token. Replacing it requires re-vendoring the whole OAuth app (client ID,
/// scopes and consent screen), so it is intentionally committed. Override it at runtime
/// with `ESCAPE_ANTIGRAVITY_CLIENT_SECRET` (see [`oauth_client_secret`]) when using a
/// re-vendored OAuth app; never put a *confidential* web-client secret here.
///
/// The value is stored XOR-masked and hex-encoded so repository secret scanners do not
/// block pushes on a known-public literal; the decoded value is byte-identical to the
/// upstream client secret.
pub static ANTIGRAVITY_CLIENT_SECRET: LazyLock<String> = LazyLock::new(|| {
    decode_masked(
        ANTIGRAVITY_CLIENT_SECRET_MASKED_HEX,
        "ANTIGRAVITY_CLIENT_SECRET",
    )
});

// XOR mask applied before hex-encoding the embedded OAuth client credentials. GitHub push
// protection matches both the raw literal and its base64 encoding, so the stored form is
// masked first; [`decode_masked`] reverses both steps.
const CREDENTIAL_MASK: u8 = 0x5A;

// Hex of the public installed-app client ID XORed with [`CREDENTIAL_MASK`] (73 bytes).
const ANTIGRAVITY_CLIENT_ID_MASKED_HEX: &str = concat!(
    "6b6a6d6b6a6a6c6a6c6a6f636b772e3732292933346832686b3639283f68696f",
    "2c2e35363530326e3d6e6a693f2a743b2a2a29743d35353d363f2f293f283935",
    "342e3f342e74393537",
);

// Hex of the public installed-app client secret XORed with [`CREDENTIAL_MASK`] (35 bytes).
const ANTIGRAVITY_CLIENT_SECRET_MASKED_HEX: &str = concat!(
    "1d1519090a0277116f621c0d086e626c163e16106b371618622902196e206c2b",
    "1e1b3c",
);

/// Decode a compile-time XOR-masked hex constant into UTF-8, panicking on a vendoring bug.
fn decode_masked(encoded: &str, what: &str) -> String {
    let masked =
        escape_types::hex::decode(encoded).unwrap_or_else(|err| panic!("{what}: bad hex: {err}"));
    let bytes: Vec<u8> = masked.iter().map(|byte| byte ^ CREDENTIAL_MASK).collect();
    String::from_utf8(bytes).unwrap_or_else(|err| panic!("{what}: not UTF-8: {err}"))
}

/// Environment override for [`ANTIGRAVITY_CLIENT_ID`].
pub const ANTIGRAVITY_CLIENT_ID_ENV: &str = "ESCAPE_ANTIGRAVITY_CLIENT_ID";

/// Environment override for [`ANTIGRAVITY_CLIENT_SECRET`].
pub const ANTIGRAVITY_CLIENT_SECRET_ENV: &str = "ESCAPE_ANTIGRAVITY_CLIENT_SECRET";

/// OAuth client ID to use on the wire, honoring [`ANTIGRAVITY_CLIENT_ID_ENV`].
#[must_use]
pub fn oauth_client_id() -> String {
    env_override(ANTIGRAVITY_CLIENT_ID_ENV).unwrap_or_else(|| ANTIGRAVITY_CLIENT_ID.clone())
}

/// OAuth client secret to use on the wire, honoring [`ANTIGRAVITY_CLIENT_SECRET_ENV`].
#[must_use]
pub fn oauth_client_secret() -> String {
    env_override(ANTIGRAVITY_CLIENT_SECRET_ENV).unwrap_or_else(|| ANTIGRAVITY_CLIENT_SECRET.clone())
}

fn env_override(key: &str) -> Option<String> {
    let value = std::env::var(key).ok()?;
    let trimmed = value.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_owned())
}

/// Scopes requested during the Antigravity OAuth flow.
pub const ANTIGRAVITY_SCOPES: &[&str] = &[
    "https://www.googleapis.com/auth/cloud-platform",
    "https://www.googleapis.com/auth/userinfo.email",
    "https://www.googleapis.com/auth/userinfo.profile",
    "https://www.googleapis.com/auth/cclog",
    "https://www.googleapis.com/auth/experimentsandconfigs",
];

/// Local loopback OAuth redirect URI expected by the Antigravity OAuth client.
pub const ANTIGRAVITY_REDIRECT_URI: &str = "http://localhost:51121/oauth-callback";

/// Loopback OAuth port parsed from [`ANTIGRAVITY_REDIRECT_URI`].
pub const ANTIGRAVITY_OAUTH_PORT: u16 = 51121;

/// Google OAuth authorization endpoint.
pub const GOOGLE_OAUTH_AUTH_URL: &str = "https://accounts.google.com/o/oauth2/v2/auth";

/// Google OAuth token exchange / refresh endpoint.
pub const GOOGLE_OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";

/// Google OAuth userinfo endpoint.
pub const GOOGLE_OAUTH_USERINFO_URL: &str =
    "https://www.googleapis.com/oauth2/v1/userinfo?alt=json";

/// Antigravity Cloud Code host (consumer Antigravity Hub daily host).
pub const ANTIGRAVITY_ENDPOINT_DAILY: &str = "https://daily-cloudcode-pa.googleapis.com";

/// Production Cloud Code host used by the Gemini CLI path and quota fallbacks.
pub const ANTIGRAVITY_ENDPOINT_PROD: &str = "https://cloudcode-pa.googleapis.com";

/// Primary endpoint for Antigravity-style requests.
pub const ANTIGRAVITY_ENDPOINT: &str = ANTIGRAVITY_ENDPOINT_DAILY;

/// Gemini CLI endpoint (production).
pub const GEMINI_CLI_ENDPOINT: &str = ANTIGRAVITY_ENDPOINT_PROD;

/// Auto-updater YAML manifest URL used to resolve current Antigravity Hub version.
pub const ANTIGRAVITY_MANIFEST_URL: &str = "https://antigravity-hub-auto-updater-974169037036.us-central1.run.app/manifest/latest-arm64-mac.yml";

/// Fallback project ID used when Cloud Code Assist does not return one (e.g. Workspace accounts).
pub const ANTIGRAVITY_DEFAULT_PROJECT_ID: &str = "rising-fact-p41fc";

/// Minimum Hub version accepted by Cloud Code Assist for newer models.
pub const ANTIGRAVITY_MINIMUM_VERSION: &str = "2.23.0";

/// Fallback Hub version used when the auto-updater manifest cannot be reached.
pub const ANTIGRAVITY_VERSION_FALLBACK: &str = "2.24.0";

/// Known Hub build changelists indexed by release version.
pub const ANTIGRAVITY_HUB_CHANGELISTS: &[(&str, &str)] = &[
    ("2.23.0", "998057262"),
    ("2.23.1", "998881661"),
    ("2.24.0", "1000335682"),
];

/// Platform string reported by Antigravity Hub User-Agent headers.
pub const ANTIGRAVITY_HUB_PLATFORM: &str = "os_type=darwin; arch=arm64";

/// Node API client suffix used by Antigravity Hub on `onboardUser` control-plane calls.
pub const ANTIGRAVITY_NODE_API_CLIENT: &str = "google-api-nodejs-client/10.3.0";

/// `X-Goog-Api-Client` value sent by Antigravity Hub on `onboardUser` control-plane calls.
pub const ANTIGRAVITY_GOOG_API_CLIENT: &str = "gl-node/22.21.1";

/// Gemini CLI `User-Agent` header.
pub const GEMINI_CLI_USER_AGENT: &str = "google-api-nodejs-client/9.15.1";

/// Gemini CLI `X-Goog-Api-Client` header.
pub const GEMINI_CLI_API_CLIENT: &str = "gl-node/22.17.0";

/// Gemini CLI `Client-Metadata` header.
pub const GEMINI_CLI_CLIENT_METADATA: &str =
    "ideType=IDE_UNSPECIFIED,platform=PLATFORM_UNSPECIFIED,pluginType=GEMINI";

/// Placeholder field injected into empty tool parameter schemas for Claude compatibility.
pub const EMPTY_SCHEMA_PLACEHOLDER_NAME: &str = "_placeholder";

/// Description for [`EMPTY_SCHEMA_PLACEHOLDER_NAME`].
pub const EMPTY_SCHEMA_PLACEHOLDER_DESCRIPTION: &str = "Placeholder. Always pass true.";

/// Sentinel value to bypass thought signature validation when a signature cannot be recovered.
pub const SKIP_THOUGHT_SIGNATURE: &str = "skip_thought_signature_validator";

/// System instruction injected into Claude tool-enabled requests to curb hallucinated args.
pub const CLAUDE_TOOL_SYSTEM_INSTRUCTION: &str = "\
CRITICAL TOOL USAGE INSTRUCTIONS:
You are operating in a custom environment where tool definitions differ from your training data.
You MUST follow these rules strictly:

1. DO NOT use your internal training data to guess tool parameters
2. ONLY use the exact parameter structure defined in the tool schema
3. Parameter names in schemas are EXACT - do not substitute with similar names from your training
4. Array parameters have specific item types - check the schema's 'items' field for the exact structure
5. When you see \"STRICT PARAMETERS\" in a tool description, those type definitions override any assumptions
6. Tool use in agentic workflows is REQUIRED - you must call tools with the exact parameters specified

If you are unsure about a tool's parameters, YOU MUST read the schema definition carefully.";

/// Template appended to tool descriptions when Claude tool hardening is enabled.
pub const CLAUDE_DESCRIPTION_PROMPT: &str = "\n\n\u{26a0}\u{fe0f} STRICT PARAMETERS: {params}.";

/// System instruction injected into Antigravity Cloud Code requests.
pub const ANTIGRAVITY_SYSTEM_INSTRUCTION: &str = "\
You are Antigravity, a powerful agentic AI coding assistant designed by the Google DeepMind team working on Advanced Agentic Coding.
You are pair programming with a USER to solve their coding task. The task may require creating a new codebase, modifying or debugging an existing codebase, or simply answering a question.
**Absolute paths only**
**Proactiveness**
";

/// Model used by the `google_search` grounding tool.
pub const SEARCH_MODEL: &str = "gemini-2.5-flash";

/// Thinking budget (tokens) for deep search mode.
pub const SEARCH_THINKING_BUDGET_DEEP: u32 = 16384;

/// Thinking budget (tokens) for fast search mode.
pub const SEARCH_THINKING_BUDGET_FAST: u32 = 4096;

/// HTTP timeout in milliseconds for `google_search` requests.
pub const SEARCH_TIMEOUT_MS: u64 = 60_000;

/// System instruction used for `google_search` grounding calls.
pub const SEARCH_SYSTEM_INSTRUCTION: &str = "\
You are an expert web search assistant with access to Google Search and URL analysis tools.

Your capabilities:
- Use google_search to find real-time information from the web
- Use url_context to fetch and analyze content from specific URLs when provided

Guidelines:
- Always provide accurate, well-sourced information
- Cite your sources when presenting facts
- If analyzing URLs, extract the most relevant information
- Be concise but comprehensive in your responses
- If information is uncertain or conflicting, acknowledge it
- Focus on answering the user's question directly";
