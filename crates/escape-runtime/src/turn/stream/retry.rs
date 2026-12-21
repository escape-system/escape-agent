//! Provider error classification and retry/key-rotation predicates.

use super::super::types::StreamFailure;

/// Turn a raw provider message into a typed failure when the text names a known
/// class.
///
/// Provider streams report some failures only as opaque text. Classifying it
/// here means a retired model, an exhausted quota or a rate limit is recorded
/// against the model (and can be acted on) instead of surfacing as an
/// unclassifiable `Provider` error. Unrecognized text keeps the historical
/// `Provider` shape byte for byte.
pub(in crate::turn) fn classified_provider_error(message: &str) -> escape_llm::LlmError {
    let kind = escape_llm::classify_provider_message(message);
    if kind == escape_llm::FailureKind::Unknown {
        escape_llm::LlmError::Provider {
            message: message.to_owned(),
        }
    } else {
        escape_llm::LlmError::Failure {
            kind,
            message: message.to_owned(),
        }
    }
}

/// Normalize any [`escape_llm::LlmError`] (pre-stream or in-band) into a typed
/// [`escape_llm::LlmError::Failure`] when its failure class is known so key rotation
/// and model fallback handle transport, timeout, and transient HTTP errors
/// consistently instead of aborting the turn.
pub(in crate::turn) fn classify_llm_error(error: escape_llm::LlmError) -> escape_llm::LlmError {
    match error {
        escape_llm::LlmError::Provider { message } => classified_provider_error(&message),
        escape_llm::LlmError::PolicyBlocked { message } => escape_llm::LlmError::Failure {
            kind: escape_llm::FailureKind::PolicyBlocked,
            message,
        },
        escape_llm::LlmError::QuotaTerminal { message } => escape_llm::LlmError::Failure {
            kind: escape_llm::FailureKind::Quota,
            message,
        },
        escape_llm::LlmError::Transport { message } => escape_llm::LlmError::Failure {
            kind: escape_llm::FailureKind::Transport,
            message,
        },
        escape_llm::LlmError::Timeout { phase } => escape_llm::LlmError::Failure {
            kind: escape_llm::FailureKind::Transport,
            message: format!("request timed out while {phase}"),
        },
        escape_llm::LlmError::Http {
            status,
            message,
            retry_after_ms,
        } => {
            let msg_kind = escape_llm::classify_provider_message(&message);
            let mapped = if msg_kind == escape_llm::FailureKind::Unknown {
                match status {
                    401 | 403 => Some(escape_llm::FailureKind::Auth),
                    402 => Some(escape_llm::FailureKind::Quota),
                    429 => Some(escape_llm::FailureKind::RateLimit),
                    408 | 425 | 500..=599 => Some(escape_llm::FailureKind::Transport),
                    _ => None,
                }
            } else {
                Some(msg_kind)
            };
            if let Some(kind) = mapped {
                escape_llm::LlmError::Failure {
                    kind,
                    message: format!("HTTP {status}: {message}"),
                }
            } else {
                escape_llm::LlmError::Http {
                    status,
                    message,
                    retry_after_ms,
                }
            }
        }
        other => other,
    }
}

/// Re-attaches an explicit provider retry hint (`Retry-After` / `RetryInfo`)
/// to a classified `HTTP ...` failure so the propagated structured error keeps
/// `retryAfterMs` for durable retry scheduling. Non-HTTP failures are returned
/// unchanged.
pub(in crate::turn) fn restore_retry_after_hint(
    error: escape_llm::LlmError,
    retry_after_ms: Option<u64>,
) -> escape_llm::LlmError {
    let Some(ms) = retry_after_ms else {
        return error;
    };
    match error {
        escape_llm::LlmError::Failure { kind, message } => {
            let Some(status) = embedded_http_status(&message) else {
                return escape_llm::LlmError::Failure { kind, message };
            };
            let prefix = format!("HTTP {status}: ");
            let body = message.strip_prefix(&prefix).unwrap_or(&message).to_owned();
            escape_llm::LlmError::Http {
                status,
                message: body,
                retry_after_ms: Some(ms),
            }
        }
        other => other,
    }
}

fn embedded_http_status(message: &str) -> Option<u16> {
    let rest = message.strip_prefix("HTTP ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    (digits.len() == 3)
        .then(|| digits.parse::<u16>().ok())
        .flatten()
}

/// Upper bound on credential attempts for one model candidate.
pub(in crate::turn) const MAX_KEY_ATTEMPTS: usize = 8;

/// Maximum bounded rounds for transient `Transport` / `EmptyResponse` recovery
/// (covers both single-key setups and full-pool transient stream drops).
pub(in crate::turn) const TRANSPORT_MAX_ATTEMPTS: usize = 3;

pub(super) const TRANSPORT_RETRY_BASE_MS: u64 = 1_200;

pub(super) fn is_transport_retryable(error: &escape_llm::LlmError) -> bool {
    matches!(
        error,
        escape_llm::LlmError::Failure {
            kind: escape_llm::FailureKind::Transport | escape_llm::FailureKind::EmptyResponse,
            ..
        } | escape_llm::LlmError::Transport { .. }
            | escape_llm::LlmError::Timeout { .. }
    )
}

/// The failure class that justifies rotating or retrying a credential/attempt.
///
/// Key-level classes (`Auth`, `Quota`, `RateLimit`) and transient transport/empty
/// stream failures rotate across remaining healthy keys (and transport/empty
/// failures additionally retry with bounded backoff when all keys exhaust).
pub(in crate::turn) fn is_key_rotatable(
    error: &escape_llm::LlmError,
) -> Option<escape_llm::FailureKind> {
    match error {
        escape_llm::LlmError::Failure { kind, .. } => matches!(
            kind,
            escape_llm::FailureKind::Auth
                | escape_llm::FailureKind::Quota
                | escape_llm::FailureKind::RateLimit
                | escape_llm::FailureKind::Transport
                | escape_llm::FailureKind::EmptyResponse
        )
        .then_some(*kind),
        escape_llm::LlmError::Http { status, .. } => match status {
            401 | 403 => Some(escape_llm::FailureKind::Auth),
            402 => Some(escape_llm::FailureKind::Quota),
            429 => Some(escape_llm::FailureKind::RateLimit),
            408 | 425 | 500..=599 => Some(escape_llm::FailureKind::Transport),
            _ => None,
        },
        escape_llm::LlmError::Transport { .. } | escape_llm::LlmError::Timeout { .. } => {
            Some(escape_llm::FailureKind::Transport)
        }
        _ => None,
    }
}

pub(super) fn key_failure_kind(failure: &StreamFailure) -> Option<escape_llm::FailureKind> {
    is_key_rotatable(&failure.error).or_else(|| {
        matches!(
            failure.kind,
            escape_llm::FailureKind::Auth
                | escape_llm::FailureKind::Quota
                | escape_llm::FailureKind::RateLimit
                | escape_llm::FailureKind::Transport
                | escape_llm::FailureKind::EmptyResponse
        )
        .then_some(failure.kind)
    })
}
