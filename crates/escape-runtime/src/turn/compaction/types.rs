use std::sync::Arc;

use escape_llm::LlmMessage;
use escape_types::payload::CompactionTrigger;
use escape_types::{CompactionLevel, MessageId};

use crate::runtime::CancelToken;

use super::super::types::ResolvedTurn;

/// Everything one compaction run needs besides the context it summarizes.
///
/// Grouped so the trigger, the admitting inbox row and the token evidence
/// travel together: the started/ended/failed payloads must name the same
/// `inboxID` the client's queued badge is keyed by, and `before_tokens` must be
/// the estimate that crossed the trigger rather than re-derived later.
#[derive(Debug, Clone, Copy)]
pub(in crate::turn) struct CompactionRequest<'a> {
    /// True cause of this compaction.
    pub(in crate::turn) trigger: CompactionTrigger,
    /// Graded compaction intensity (defaults to [`CompactionLevel::Standard`]).
    pub(in crate::turn) level: CompactionLevel,
    /// Optional focused handoff note.
    pub(in crate::turn) note: Option<&'a str>,
    /// Inbox row that admitted this run, when there is one.
    pub(in crate::turn) inbox_id: Option<&'a str>,
    /// Token estimate that crossed the trigger.
    pub(in crate::turn) estimate_tokens: Option<u64>,
    /// Trigger threshold in force.
    pub(in crate::turn) trigger_tokens: Option<u64>,
    /// Configured hard ceiling, when one applied.
    pub(in crate::turn) ceiling_tokens: Option<u64>,
}

impl<'a> CompactionRequest<'a> {
    pub(in crate::turn) fn new(trigger: CompactionTrigger) -> Self {
        Self {
            trigger,
            level: CompactionLevel::Standard,
            note: None,
            inbox_id: None,
            estimate_tokens: None,
            trigger_tokens: None,
            ceiling_tokens: None,
        }
    }

    pub(in crate::turn) fn with_level(mut self, level: CompactionLevel) -> Self {
        self.level = level;
        self
    }

    pub(in crate::turn) fn with_note(mut self, note: Option<&'a str>) -> Self {
        self.note = note;
        self
    }

    pub(in crate::turn) fn with_inbox(mut self, inbox_id: Option<&'a str>) -> Self {
        self.inbox_id = inbox_id;
        self
    }

    /// Attach the token evidence behind the decision. `ceiling` is `None` when
    /// the model has no bounded window, so the optional field is omitted rather
    /// than serialized as a meaningless number.
    pub(in crate::turn) fn with_pressure(
        mut self,
        estimate: u64,
        trigger: u64,
        ceiling: Option<u64>,
    ) -> Self {
        self.estimate_tokens = Some(estimate);
        self.trigger_tokens = Some(trigger);
        self.ceiling_tokens = ceiling;
        self
    }
}

/// Compaction `reason` for one trigger.
///
/// `reason` keeps the upstream `auto`/`manual` vocabulary for compatibility
/// while [`trigger`](CompactionTrigger) names the true cause. `manual` and
/// `command` are user intent, everything the guard/overflow path raises is
/// `auto`; the distinction between guard, overflow and observer now lives in
/// `trigger` instead of being collapsed away.
pub(super) fn trigger_wire(trigger: CompactionTrigger) -> &'static str {
    match trigger {
        CompactionTrigger::Guard => "guard",
        CompactionTrigger::Overflow => "overflow",
        CompactionTrigger::Manual => "manual",
        CompactionTrigger::Observer => "observer",
        CompactionTrigger::Command => "command",
    }
}

pub(super) fn event_reason(trigger: CompactionTrigger) -> &'static str {
    match trigger {
        CompactionTrigger::Manual | CompactionTrigger::Command => "manual",
        CompactionTrigger::Guard | CompactionTrigger::Overflow | CompactionTrigger::Observer => {
            "auto"
        }
    }
}

/// The trigger a stored inbox `reason` names, if it names one.
///
/// Queue rows are written by several owners (`/compact`, the tool, the
/// observer, `/compress`); an unknown or absent reason is a manual request,
/// which is what every legacy row meant.
pub(super) fn trigger_for_reason(reason: &str) -> Option<CompactionTrigger> {
    CompactionTrigger::from_reason(reason)
}

/// Everything one compaction attempt needs.
///
/// Grouped because the attempt is one request/response exchange over a fixed
/// context; carrying seven positional parameters made every call site and
/// signature change a risk.
pub(super) struct CompactionAttempt<'a> {
    /// Session being compacted (used for the key's `cache_key` and event ids).
    pub(super) session: &'a str,
    /// Resolved turn: supplies the tool list and the event directory.
    pub(super) turn: &'a ResolvedTurn,
    /// Candidate model for this attempt.
    pub(super) model: &'a escape_llm::ResolvedModel,
    /// Unshortened conversation, replayed once more if the request overflows.
    pub(super) context: &'a [LlmMessage],
    /// Conversation plus the summary instruction.
    pub(super) messages: &'a [LlmMessage],
    /// System prompt parts.
    pub(super) system: &'a [String],
    /// Cancellation for the stream open and every read.
    pub(super) cancel: &'a Arc<CancelToken>,
    /// Durable compaction row id (`msg_…`) named on progress deltas.
    pub(super) input_id: &'a MessageId,
}

/// Maximum model candidates one compaction may attempt (automatic fallback
/// between models is disabled).
pub(super) const COMPACTION_MAX_ATTEMPTS: usize = 1;

/// What a compaction failure is recorded against.
///
/// A failure on the stream-open path says the model could not serve at all, so
/// it is recorded against the model AND the key; an in-band frame arrives after
/// the request was accepted and only costs the key. `Nothing` exists so the
/// caller's intent is explicit rather than implied by an absent field.
pub(super) enum RecordPolicy {
    /// Mark the model unhealthy and cool the key.
    ModelAndKey,
    /// Cool the key only; the model may still be fine.
    KeyOnly,
}

/// One compaction attempt's classified failure.
pub(super) struct CompactionFailure {
    /// Class the fallback policy decides on.
    pub(super) kind: escape_llm::FailureKind,
    /// Provider text, preserved verbatim for the failed row.
    pub(super) message: String,
    /// Original error, surfaced unchanged when the attempt is the last one.
    pub(super) error: escape_llm::LlmError,
    /// Key the request used, if any; cooled by [`Runtime::mark_compaction_key`].
    pub(super) credential: Option<escape_llm::PoolKey>,
    /// What to record this failure against.
    pub(super) record: RecordPolicy,
}

/// Result of one compaction attempt against one model candidate.
pub(super) enum CompactionOutcome {
    /// The model produced a non-empty summary.
    Produced {
        summary: String,
        usage: Option<escape_llm::Usage>,
    },
    /// The stream hit the output token limit (`FinishReason::Length`), making
    /// the summary unusable even if partial text was emitted. Billing usage is
    /// preserved so it can still be recorded.
    Truncated { usage: Option<escape_llm::Usage> },
    /// The execution was cancelled before or during the stream.
    Cancelled,
    /// The stream completed without any text.
    Empty,
    /// The request failed in a classifiable way.
    Failed(CompactionFailure),
}

/// Classify one failed attempt and keep the provider text verbatim for the row.
pub(super) fn compaction_failure(
    error: escape_llm::LlmError,
    credential: Option<escape_llm::PoolKey>,
    record: RecordPolicy,
) -> CompactionFailure {
    let message = match &error {
        escape_llm::LlmError::Failure { message, .. } => message.clone(),
        other => other.to_string(),
    };
    CompactionFailure {
        kind: failure_kind(&error),
        message,
        error,
        credential,
        record,
    }
}

/// Classify an [`escape_llm::LlmError`] into the class the fallback policy reads.
///
/// [`escape_llm::LlmError::Failure`] is already classified. The remaining variants
/// map onto their closest class so an untyped transport error can still advance
/// a chain entry that a `Failure` would have advanced; anything with no
/// provider meaning stays `Unknown`, which no policy advances.
fn failure_kind(error: &escape_llm::LlmError) -> escape_llm::FailureKind {
    use escape_llm::FailureKind;
    match error {
        escape_llm::LlmError::Failure { kind, .. }
        | escape_llm::LlmError::AllCooling { kind, .. } => *kind,
        escape_llm::LlmError::Http { status, .. } => match status {
            401..=403 => FailureKind::Auth,
            429 => FailureKind::RateLimit,
            408 | 500..=599 => FailureKind::Transport,
            _ => FailureKind::Unknown,
        },
        escape_llm::LlmError::Timeout { .. } | escape_llm::LlmError::Transport { .. } => {
            FailureKind::Transport
        }
        escape_llm::LlmError::Provider { message } => {
            escape_llm::classify_provider_message(message)
        }
        escape_llm::LlmError::PolicyBlocked { .. } => FailureKind::PolicyBlocked,
        escape_llm::LlmError::QuotaTerminal { .. } => FailureKind::Quota,
        escape_llm::LlmError::InvalidRequest { .. } => FailureKind::InvalidRequest,
        _ => FailureKind::Unknown,
    }
}
