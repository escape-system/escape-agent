use std::fmt;

use serde::{Deserialize, Serialize};

/// Classification of a provider failure.
///
/// Shared by the retry policy, the fallback chain and the
/// `session.model.fallback` event, so one `snake_case` spelling appears in the
/// log and in configuration (`models.fallback.on`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    EmptyResponse,
    Transport,
    RateLimit,
    Quota,
    Auth,
    InvalidRequest,
    /// The provider no longer serves the requested model (retired, removed
    /// from the account, or unknown to it). Distinct from [`Self::Auth`] and
    /// [`Self::InvalidRequest`] so the caller can advance the model chain.
    ModelUnavailable,
    /// Safety, recitation, blocklist, or policy filter rejected the prompt or
    /// candidate without output. Non-retryable and never triggers fallback.
    PolicyBlocked,
    #[default]
    Unknown,
}

impl FailureKind {
    /// Wire/config string for this failure class.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::EmptyResponse => "empty_response",
            Self::Transport => "transport",
            Self::RateLimit => "rate_limit",
            Self::Quota => "quota",
            Self::Auth => "auth",
            Self::InvalidRequest => "invalid_request",
            Self::ModelUnavailable => "model_unavailable",
            Self::PolicyBlocked => "policy_blocked",
            Self::Unknown => "unknown",
        }
    }

    /// True when the same request may succeed later without changing it.
    /// `Auth` and `InvalidRequest` are permanent; `Unknown` is not guessed at.
    ///
    /// `ModelUnavailable` is deliberately not retryable: the identical request
    /// cannot make a retired model exist again, so a transport retry only burns
    /// quota and delays the inevitable. Chain advancement is a separate
    /// mechanism — `escape-runtime`'s `FallbackPolicy` special-cases this kind and
    /// moves to the next candidate regardless of `models.fallback.on`.
    #[must_use]
    pub fn is_retryable(self) -> bool {
        matches!(
            self,
            Self::EmptyResponse | Self::Transport | Self::RateLimit | Self::Quota
        )
    }
}

impl fmt::Display for FailureKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Lowercased substrings that identify permanent 4xx thinking/reasoning
/// request rejections which must never be retried unchanged.
const PERMANENT_THINKING_MARKERS: &[&str] = &[
    "blocks in the latest assistant message cannot be modified",
    "must remain as they were in the original response",
    "reasoning is mandatory for this endpoint",
    "reasoning is mandatory",
    "thinking.type.disabled",
    "thinking blocks cannot be modified",
    "invalid signature in thinking",
    "invalid thinking signature",
    "encrypted_content could not be decrypted",
    "encrypted content could not be decrypted",
    "invalid encrypted_content",
    "invalid encrypted content",
    "could not verify encrypted reasoning",
    "unable to decrypt reasoning",
    "could not decrypt reasoning",
    "reasoning item was not found",
    "unknown reasoning item",
];

/// Return `true` when `message` matches a known permanent thinking/reasoning
/// rejection that retrying the identical request cannot fix.
#[must_use]
pub fn is_permanent_thinking_error(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    PERMANENT_THINKING_MARKERS
        .iter()
        .any(|needle| lower.contains(needle))
}

/// Substring rules, in evaluation order: the first group with any matching
/// entry decides the kind, so earlier groups win over later ones.
const MESSAGE_RULES: [(&[&str], FailureKind); 8] = [
    (
        &[
            "policy_blocked",
            "prohibited_content",
            "prompt blocked",
            "blocked prompt",
            "finishreason: safety",
            "finishreason: recitation",
            "finishreason: blocklist",
            "finishreason: spii",
            "content_filter",
        ],
        FailureKind::PolicyBlocked,
    ),
    (
        &[
            // Emitted by `escape-antigravity` after its bounded empty-response
            // retries and for an empty stream observed after the first event.
            // Both are empty model output, not a credential-level failure.
            "cloud code returned an empty response after",
            "upstream stream ended unexpectedly",
        ],
        FailureKind::EmptyResponse,
    ),
    (
        &[
            // Broken SSE transport / body decode / chunk timeout / premature EOF
            // emitted by `escape-llm`, `escape-antigravity`, or `escape-runtime`: retryable
            // transport failures, never evidence of empty model output.
            "error decoding response body",
            "stream read failed:",
            "stream read error:",
            "stream transport error:",
            "routed stream failed",
            "stream failed",
            "upstream stream",
            "upstream error",
            "upstream request failed",
            "provider stream closed before completion",
            "provider stream chunk timed out",
            "provider stream exceeded its total timeout",
            "stream closed before finish event",
        ],
        FailureKind::Transport,
    ),
    (
        &[
            "no longer available",
            "not available",
            "model not found",
            "model id not found",
            "unknown model",
            "does not exist",
            "has been deprecated",
            "decommissioned",
            "retired",
            "not supported for this account",
        ],
        FailureKind::ModelUnavailable,
    ),
    (
        &[
            "resource has been exhausted",
            "resource_exhausted",
            "quota",
            "insufficient_quota",
            "out of credits",
            "credit balance",
            "billing",
            // Every Antigravity account is cooling down: the turn has no live
            // account for this model, which the chain recovers from exactly like
            // a quota window (the gateway only emits this once every eligible
            // account failed this request). Without this needle the sentence is
            // `Unknown`, which the default `models.fallback.on` does not list, so
            // the turn died on the only model it tried.
            "cooling down",
        ],
        FailureKind::Quota,
    ),
    (
        &[
            "rate limit",
            "rate_limit",
            "too many requests",
            "overloaded",
        ],
        FailureKind::RateLimit,
    ),
    (
        &[
            "invalid api key",
            "unauthorized",
            "authentication",
            "permission denied",
        ],
        FailureKind::Auth,
    ),
    (
        &[
            "context length",
            "invalid_request",
            "no_credential",
            "could not read request body",
            "request body too large",
            "payload too large",
            "max tokens",
            "blocks in the latest assistant message cannot be modified",
            "must remain as they were in the original response",
            "reasoning is mandatory for this endpoint",
            "reasoning is mandatory",
            "thinking.type.disabled",
            "thinking blocks cannot be modified",
            "invalid signature in thinking",
            "invalid thinking signature",
            "encrypted_content could not be decrypted",
            "encrypted content could not be decrypted",
            "invalid encrypted_content",
            "invalid encrypted content",
            "could not verify encrypted reasoning",
            "unable to decrypt reasoning",
            "could not decrypt reasoning",
            "reasoning item was not found",
            "unknown reasoning item",
        ],
        FailureKind::InvalidRequest,
    ),
];

/// Classify a provider error message into a [`FailureKind`].
///
/// Pure and total: the message is lowercased and matched against
/// [`MESSAGE_RULES`] in order, and an unrecognized message is
/// [`FailureKind::Unknown`]. Callers use this to turn an opaque provider
/// string into a class the fallback chain can act on; the message text itself
/// is preserved by the caller.
///
/// Ordering matters: "Resource has been exhausted (e.g. check quota)." is a
/// quota failure, not a rate limit, and "Claude Opus 4.6 is no longer
/// available." is a retired model, not a transient one.
#[must_use]
pub fn classify_provider_message(message: &str) -> FailureKind {
    let lower = message.to_ascii_lowercase();
    for (needles, kind) in MESSAGE_RULES {
        if needles.iter().any(|needle| lower.contains(needle)) {
            return kind;
        }
    }
    FailureKind::Unknown
}
