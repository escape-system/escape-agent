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
pub(in crate::turn) fn classified_provider_error(message: &str) -> oc_llm::LlmError {
    let kind = oc_llm::classify_provider_message(message);
    if kind == oc_llm::FailureKind::Unknown {
        oc_llm::LlmError::Provider {
            message: message.to_owned(),
        }
    } else {
        oc_llm::LlmError::Failure {
            kind,
            message: message.to_owned(),
        }
    }
}

/// Normalize any [`oc_llm::LlmError`] (pre-stream or in-band) into a typed
/// [`oc_llm::LlmError::Failure`] when its failure class is known so key rotation
/// and model fallback handle transport, timeout, and transient HTTP errors
/// consistently instead of aborting the turn.
pub(in crate::turn) fn classify_llm_error(error: oc_llm::LlmError) -> oc_llm::LlmError {
    match error {
        oc_llm::LlmError::Provider { message } => classified_provider_error(&message),
        oc_llm::LlmError::PolicyBlocked { message } => oc_llm::LlmError::Failure {
            kind: oc_llm::FailureKind::PolicyBlocked,
            message,
        },
        oc_llm::LlmError::QuotaTerminal { message } => oc_llm::LlmError::Failure {
            kind: oc_llm::FailureKind::Quota,
            message,
        },
        oc_llm::LlmError::Transport { message } => oc_llm::LlmError::Failure {
            kind: oc_llm::FailureKind::Transport,
            message,
        },
        oc_llm::LlmError::Timeout { phase } => oc_llm::LlmError::Failure {
            kind: oc_llm::FailureKind::Transport,
            message: format!("request timed out while {phase}"),
        },
        oc_llm::LlmError::Http {
            status,
            message,
            retry_after_ms,
        } => {
            let msg_kind = oc_llm::classify_provider_message(&message);
            let mapped = if msg_kind == oc_llm::FailureKind::Unknown {
                match status {
                    401 | 403 => Some(oc_llm::FailureKind::Auth),
                    402 => Some(oc_llm::FailureKind::Quota),
                    429 => Some(oc_llm::FailureKind::RateLimit),
                    408 | 425 | 500..=599 => Some(oc_llm::FailureKind::Transport),
                    _ => None,
                }
            } else {
                Some(msg_kind)
            };
            if let Some(kind) = mapped {
                oc_llm::LlmError::Failure {
                    kind,
                    message: format!("HTTP {status}: {message}"),
                }
            } else {
                oc_llm::LlmError::Http {
                    status,
                    message,
                    retry_after_ms,
                }
            }
        }
        other => other,
    }
}

/// Upper bound on credential attempts for one model candidate.
pub(in crate::turn) const MAX_KEY_ATTEMPTS: usize = 8;

/// Maximum bounded rounds for transient `Transport` / `EmptyResponse` recovery
/// (covers both single-key setups and full-pool transient stream drops).
pub(in crate::turn) const TRANSPORT_MAX_ATTEMPTS: usize = 3;

pub(super) const TRANSPORT_RETRY_BASE_MS: u64 = 600;

pub(super) fn is_transport_retryable(error: &oc_llm::LlmError) -> bool {
    matches!(
        error,
        oc_llm::LlmError::Failure {
            kind: oc_llm::FailureKind::Transport | oc_llm::FailureKind::EmptyResponse,
            ..
        } | oc_llm::LlmError::Transport { .. }
            | oc_llm::LlmError::Timeout { .. }
    )
}

/// The failure class that justifies rotating or retrying a credential/attempt.
///
/// Key-level classes (`Auth`, `Quota`, `RateLimit`) and transient transport/empty
/// stream failures rotate across remaining healthy keys (and transport/empty
/// failures additionally retry with bounded backoff when all keys exhaust).
pub(in crate::turn) fn is_key_rotatable(error: &oc_llm::LlmError) -> Option<oc_llm::FailureKind> {
    match error {
        oc_llm::LlmError::Failure { kind, .. } => matches!(
            kind,
            oc_llm::FailureKind::Auth
                | oc_llm::FailureKind::Quota
                | oc_llm::FailureKind::RateLimit
                | oc_llm::FailureKind::Transport
                | oc_llm::FailureKind::EmptyResponse
        )
        .then_some(*kind),
        oc_llm::LlmError::Http { status, .. } => match status {
            401 | 403 => Some(oc_llm::FailureKind::Auth),
            402 => Some(oc_llm::FailureKind::Quota),
            429 => Some(oc_llm::FailureKind::RateLimit),
            408 | 425 | 500..=599 => Some(oc_llm::FailureKind::Transport),
            _ => None,
        },
        oc_llm::LlmError::Transport { .. } | oc_llm::LlmError::Timeout { .. } => {
            Some(oc_llm::FailureKind::Transport)
        }
        _ => None,
    }
}

pub(super) fn key_failure_kind(failure: &StreamFailure) -> Option<oc_llm::FailureKind> {
    is_key_rotatable(&failure.error).or_else(|| {
        matches!(
            failure.kind,
            oc_llm::FailureKind::Auth
                | oc_llm::FailureKind::Quota
                | oc_llm::FailureKind::RateLimit
                | oc_llm::FailureKind::Transport
                | oc_llm::FailureKind::EmptyResponse
        )
        .then_some(failure.kind)
    })
}
