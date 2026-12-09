//! Compaction and inbox payloads.

use serde::{Deserialize, Serialize};

use crate::id::{MessageId, SessionId};
use crate::inbox::{Delivery, InboxItem};
use crate::message::{Native, StructuredError};
use crate::session::{ModelRef, Tokens};

use super::EventPayload;

/// Graded intensity level for a compaction run.
///
/// Unified entry points (`/compact`, `/compaction`, `/compress`, and
/// `POST /api/session/:sid/compact`) share this single scale: higher levels
/// trim more stale tool outputs before summarizing and shrink the verbatim tail
/// preserved via `keepID`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionLevel {
    /// Level 1 (`1`, `light`, `soft`, `micro`): aggressive stale-tool trimming
    /// while preserving a generous recent conversation tail verbatim.
    Light = 1,
    /// Level 2 (`2`, `standard`, `normal`, `default`): balanced default compaction.
    #[default]
    Standard = 2,
    /// Level 3 (`3`, `deep`, `high`, `aggressive`): tight tail and aggressive collapse.
    Deep = 3,
    /// Level 4 (`4`, `full`, `max`, `clean`, `reset`): zero verbatim tail (`keepID` omitted),
    /// replacing all prior turns purely with the handoff summary.
    Full = 4,
}

/// Parsed arguments for a unified compaction command (`/compact`, `/compaction`, `/compress`).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompactionCommandArgs {
    /// Selected intensity level (defaults to [`CompactionLevel::Standard`]).
    pub level: CompactionLevel,
    /// Whether the caller explicitly specified a grade token.
    pub explicit_level: bool,
    /// Optional focus / handoff note passed after the command/grade.
    pub note: Option<String>,
}

impl CompactionLevel {
    /// Numeric grade in `1..=4`.
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Canonical wire keyword for this grade.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Light => "light",
            Self::Standard => "standard",
            Self::Deep => "deep",
            Self::Full => "full",
        }
    }

    /// Parameters `(keep_recent_messages, stale_tool_min_chars)` used by deterministic
    /// stale-output pre-compression before summarization.
    #[must_use]
    pub const fn microcompact_params(self) -> (usize, usize) {
        match self {
            Self::Light => (4, 1_500),
            Self::Standard => (6, 4_000),
            Self::Deep => (2, 800),
            Self::Full => (0, 400),
        }
    }

    /// Effective recent-context `keep_tokens` budget derived from the configured base.
    #[must_use]
    pub fn keep_tokens(self, configured: u64) -> u64 {
        match self {
            Self::Light => configured.max(24_000),
            Self::Standard => configured,
            Self::Deep => configured.min(4_000),
            Self::Full => 0,
        }
    }

    /// Parse a single grade token (`1..=4` or named alias like `light`, `standard`, `deep`, `full`).
    #[must_use]
    pub fn parse_token(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "1" | "l1" | "light" | "soft" | "micro" => Some(Self::Light),
            "2" | "l2" | "standard" | "normal" | "default" | "medium" => Some(Self::Standard),
            "3" | "l3" | "deep" | "high" | "aggressive" | "hard" => Some(Self::Deep),
            "4" | "l4" | "full" | "max" | "clean" | "reset" => Some(Self::Full),
            _ => None,
        }
    }

    /// Parse a grade from a JSON wire value (integer `1..=4` or keyword string).
    #[must_use]
    pub fn parse_value(value: &serde_json::Value) -> Option<Self> {
        match value {
            serde_json::Value::Number(num) => match num.as_u64() {
                Some(1) => Some(Self::Light),
                Some(2) => Some(Self::Standard),
                Some(3) => Some(Self::Deep),
                Some(4) => Some(Self::Full),
                _ => None,
            },
            serde_json::Value::String(text) => Self::parse_token(text),
            _ => None,
        }
    }

    /// Parse optional `[level] [note...]` arguments following a compaction command.
    #[must_use]
    pub fn parse_command_args(raw: &str) -> CompactionCommandArgs {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return CompactionCommandArgs::default();
        }
        let split_at = trimmed.find(char::is_whitespace).unwrap_or(trimmed.len());
        let first = &trimmed[..split_at];
        let rest = trimmed[split_at..].trim();
        if let Some(level) = Self::parse_token(first) {
            return CompactionCommandArgs {
                level,
                explicit_level: true,
                note: (!rest.is_empty()).then(|| rest.to_owned()),
            };
        }
        CompactionCommandArgs {
            level: Self::Standard,
            explicit_level: false,
            note: Some(trimmed.to_owned()),
        }
    }

    /// Returns `true` when `name` refers to the unified compaction command
    /// (`compact`, `compaction`, or `compress`, case-insensitive).
    #[must_use]
    pub fn is_command_name(name: &str) -> bool {
        let t = name.trim();
        t.eq_ignore_ascii_case("compact")
            || t.eq_ignore_ascii_case("compaction")
            || t.eq_ignore_ascii_case("compress")
    }

    /// Parse a raw `/compact`, `/compaction`, or `/compress` slash invocation with
    /// optional grade and focus note.
    #[must_use]
    pub fn parse_slash_invocation(raw: &str) -> Option<CompactionCommandArgs> {
        let trimmed = raw.trim();
        let after_slash = trimmed.strip_prefix('/')?;
        let split_at = after_slash
            .find(char::is_whitespace)
            .unwrap_or(after_slash.len());
        let name = &after_slash[..split_at];
        if !Self::is_command_name(name) {
            return None;
        }
        let args = &after_slash[split_at..];
        Some(Self::parse_command_args(args))
    }
}

/// Why a compaction was started or suggested.
///
/// The wire literal is the true cause; it never collapses distinct causes into
/// `auto`. `reason` stays on the events for upstream compatibility, while
/// `trigger` explains the decision to the user. [`Self::from_reason`] maps the
/// legacy reason strings a caller still holds to their trigger; `auto` yields
/// `None` because it is exactly the collapsed value this enum replaces, so the
/// caller must supply the real cause instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum CompactionTrigger {
    /// The configured context ceiling was reached.
    Guard,
    /// The provider rejected a request as too large.
    Overflow,
    /// A user or model request.
    Manual,
    /// An observer suggestion.
    Observer,
    /// A `/compress`-style command.
    Command,
}

impl CompactionTrigger {
    /// Parse a legacy compaction `reason` into its true trigger.
    ///
    /// `auto` is not a cause and yields `None`; so does any unknown string.
    #[must_use]
    pub fn from_reason(reason: &str) -> Option<Self> {
        match reason {
            "guard" => Some(Self::Guard),
            "overflow" => Some(Self::Overflow),
            "manual" => Some(Self::Manual),
            "observer" => Some(Self::Observer),
            "command" => Some(Self::Command),
            _ => None,
        }
    }
}

/// `session.compaction.started`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionStarted {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    pub reason: String,
    #[serde(rename = "inputID", skip_serializing_if = "Option::is_none")]
    pub input_id: Option<MessageId>,
    /// Inbox row that requested/admitted this compaction, when there is one.
    #[serde(rename = "inboxID", skip_serializing_if = "Option::is_none")]
    pub inbox_id: Option<MessageId>,
    /// The true cause of this compaction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CompactionTrigger>,
    /// Token estimate that crossed the trigger.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub estimate_tokens: Option<u64>,
    /// The trigger threshold in force.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger_tokens: Option<u64>,
    /// The configured hard ceiling, when one is configured.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ceiling_tokens: Option<u64>,
}

impl_event_payload!(
    SessionCompactionStarted,
    "session.compaction.started",
    true,
    1
);

/// `session.compaction.ended`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionEnded {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    pub reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub native: Option<Native>,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    /// Inbox row that requested/admitted this compaction, when there is one.
    #[serde(rename = "inboxID", skip_serializing_if = "Option::is_none")]
    pub inbox_id: Option<MessageId>,
    /// The true cause of this compaction (mirrors `session.compaction.started`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CompactionTrigger>,
    /// Token estimate before the compaction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub before_tokens: Option<u64>,
    /// Token estimate after the compaction.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub after_tokens: Option<u64>,
}

impl_event_payload!(SessionCompactionEnded, "session.compaction.ended", true, 1);

/// `session.compaction.failed`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionFailed {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    pub reason: String,
    pub error: StructuredError,
    #[serde(rename = "inputID", skip_serializing_if = "Option::is_none")]
    pub input_id: Option<MessageId>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cost: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tokens: Option<Tokens>,
    /// Inbox row that requested/admitted this compaction, when there is one.
    #[serde(rename = "inboxID", skip_serializing_if = "Option::is_none")]
    pub inbox_id: Option<MessageId>,
    /// The true cause of this compaction (mirrors `session.compaction.started`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CompactionTrigger>,
}

impl_event_payload!(
    SessionCompactionFailed,
    "session.compaction.failed",
    true,
    1
);

/// `session.compaction.suggested` — a durable advisory that a compaction is
/// worth requesting, emitted before an observer suggestion enters the inbox.
///
/// It is durable so a reloading client can still show the advisory row (and
/// its "Compact now" action) instead of only learning about it from a transient
/// toast. The row is advisory: it neither reserves a turn nor consumes tokens.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCompactionSuggested {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    pub trigger: CompactionTrigger,
    pub estimate_tokens: u64,
    pub trigger_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ceiling_tokens: Option<u64>,
}

impl_event_payload!(
    SessionCompactionSuggested,
    "session.compaction.suggested",
    true,
    1
);

/// `session.inbox.enqueued`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInboxEnqueued {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    #[serde(rename = "inboxID")]
    pub inbox_id: MessageId,
    pub item: InboxItem,
}

impl_event_payload!(SessionInboxEnqueued, "session.inbox.enqueued", true, 1);

/// `session.inbox.delivered`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInboxDelivered {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    #[serde(rename = "inboxID")]
    pub inbox_id: MessageId,
}

impl_event_payload!(SessionInboxDelivered, "session.inbox.delivered", true, 1);

/// `session.inbox.cancelled`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInboxCancelled {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    #[serde(rename = "inboxID")]
    pub inbox_id: MessageId,
}

impl_event_payload!(SessionInboxCancelled, "session.inbox.cancelled", true, 1);

/// `session.inbox.delivery.changed`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInboxDeliveryChanged {
    #[serde(rename = "sessionID")]
    pub session_id: SessionId,
    #[serde(rename = "inboxID")]
    pub inbox_id: MessageId,
    pub delivery: Delivery,
}

impl_event_payload!(
    SessionInboxDeliveryChanged,
    "session.inbox.delivery.changed",
    true,
    1
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn absent_compaction_optionals_are_omitted_not_null() {
        let started = SessionCompactionStarted {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            reason: "auto".to_owned(),
            input_id: None,
            inbox_id: None,
            trigger: None,
            estimate_tokens: None,
            trigger_tokens: None,
            ceiling_tokens: None,
        };
        let json = serde_json::to_string(&started).unwrap();
        assert!(
            !json.contains("inboxID"),
            "absent inbox id must be omitted, got {json}"
        );
        assert!(!json.contains("trigger"), "got {json}");
        assert!(!json.contains("Tokens"), "got {json}");
        assert!(!json.contains("null"), "got {json}");

        // The compatibility field is untouched by the additions.
        let parsed: SessionCompactionStarted = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, started);

        let ended = SessionCompactionEnded {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            reason: "guard".to_owned(),
            model: None,
            native: None,
            text: "summary".to_owned(),
            cost: None,
            tokens: None,
            inbox_id: None,
            trigger: None,
            before_tokens: None,
            after_tokens: None,
        };
        let json = serde_json::to_string(&ended).unwrap();
        assert!(!json.contains("inboxID"), "got {json}");
        assert!(!json.contains("null"), "got {json}");
        assert_eq!(
            serde_json::from_str::<SessionCompactionEnded>(&json).unwrap(),
            ended
        );

        let failed = SessionCompactionFailed {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            reason: "auto".to_owned(),
            error: StructuredError::new("CompactionError", "boom"),
            input_id: None,
            cost: None,
            tokens: None,
            inbox_id: None,
            trigger: None,
        };
        let json = serde_json::to_string(&failed).unwrap();
        assert!(!json.contains("inboxID"), "got {json}");
        assert!(!json.contains("null"), "got {json}");
        assert_eq!(
            serde_json::from_str::<SessionCompactionFailed>(&json).unwrap(),
            failed
        );
    }

    #[test]
    fn compaction_trigger_uses_the_exact_wire_strings() {
        for (trigger, wire) in [
            (CompactionTrigger::Guard, "guard"),
            (CompactionTrigger::Overflow, "overflow"),
            (CompactionTrigger::Manual, "manual"),
            (CompactionTrigger::Observer, "observer"),
            (CompactionTrigger::Command, "command"),
        ] {
            assert_eq!(serde_json::to_value(trigger).unwrap(), wire);
            assert_eq!(
                serde_json::from_value::<CompactionTrigger>(serde_json::json!(wire)).unwrap(),
                trigger
            );
            assert_eq!(CompactionTrigger::from_reason(wire), Some(trigger));
        }
        assert_eq!(CompactionTrigger::from_reason("auto"), None);
        assert_eq!(CompactionTrigger::from_reason(""), None);
    }

    #[test]
    fn compaction_suggested_round_trips_with_optional_ceiling() {
        let payload = SessionCompactionSuggested {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            trigger: CompactionTrigger::Observer,
            estimate_tokens: 170_500,
            trigger_tokens: 170_000,
            ceiling_tokens: None,
        };
        let data = payload.data();
        assert_eq!(
            data,
            serde_json::json!({
                "sessionID": "ses_0123456789abABCDEFGHIJKLMN",
                "trigger": "observer",
                "estimateTokens": 170_500,
                "triggerTokens": 170_000
            })
        );
        assert_eq!(
            <SessionCompactionSuggested as EventPayload>::TYPE,
            "session.compaction.suggested"
        );
        let round_trip: SessionCompactionSuggested = serde_json::from_value(data).unwrap();
        assert_eq!(round_trip, payload);

        let with_ceiling = SessionCompactionSuggested {
            ceiling_tokens: Some(200_000),
            ..payload
        };
        assert_eq!(with_ceiling.data()["ceilingTokens"], 200_000);
    }

    #[test]
    fn compaction_events_round_trip_with_every_trigger() {
        let started = SessionCompactionStarted {
            session_id: SessionId::from_wire("ses_0123456789abABCDEFGHIJKLMN"),
            reason: "guard".to_owned(),
            input_id: Some(MessageId::from_wire("msg_0123456789abABCDEFGHIJKLMN")),
            inbox_id: Some(MessageId::from_wire("msg_0123456789abABCDEFGHIJKLMN")),
            trigger: Some(CompactionTrigger::Guard),
            estimate_tokens: Some(175_000),
            trigger_tokens: Some(170_000),
            ceiling_tokens: Some(200_000),
        };
        let data = started.data();
        assert_eq!(data["inboxID"], "msg_0123456789abABCDEFGHIJKLMN");
        assert_eq!(data["trigger"], "guard");
        assert_eq!(data["estimateTokens"], 175_000);
        assert_eq!(data["triggerTokens"], 170_000);
        assert_eq!(data["ceilingTokens"], 200_000);
        assert_eq!(
            serde_json::from_value::<SessionCompactionStarted>(data).unwrap(),
            started
        );
    }

    #[test]
    fn compaction_level_parses_unified_slash_commands_and_grades() {
        for bare in ["/compact", "/compaction", "/compress", " /COMPRESS "] {
            let parsed = CompactionLevel::parse_slash_invocation(bare).expect("bare match");
            assert_eq!(parsed.level, CompactionLevel::Standard);
            assert!(!parsed.explicit_level);
            assert_eq!(parsed.note, None);
        }
        assert!(CompactionLevel::parse_slash_invocation("/compactor").is_none());

        let deep = CompactionLevel::parse_slash_invocation("/compaction 3 preserve schema")
            .expect("deep match");
        assert_eq!(deep.level, CompactionLevel::Deep);
        assert!(deep.explicit_level);
        assert_eq!(deep.note.as_deref(), Some("preserve schema"));

        let full = CompactionLevel::parse_slash_invocation("/compress full").expect("full match");
        assert_eq!(full.level, CompactionLevel::Full);
        assert_eq!(full.level.keep_tokens(15_000), 0);

        let light =
            CompactionLevel::parse_slash_invocation("/compact light keep recent").expect("light");
        assert_eq!(light.level, CompactionLevel::Light);
        assert_eq!(light.level.keep_tokens(15_000), 24_000);
        assert_eq!(light.note.as_deref(), Some("keep recent"));

        let note_only =
            CompactionLevel::parse_slash_invocation("/compaction focus on failing test")
                .expect("note only");
        assert_eq!(note_only.level, CompactionLevel::Standard);
        assert!(!note_only.explicit_level);
        assert_eq!(note_only.note.as_deref(), Some("focus on failing test"));
    }
}
