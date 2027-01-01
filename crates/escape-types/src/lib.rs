//! Wire types for the Escape Agent HTTP/SSE protocol.
//!
//! Rules encoded here:
//! - optional fields are omitted, never `null`;
//! - timestamps are epoch milliseconds;
//! - IDs are prefixed, opaque strings;
//! - errors are tagged objects with `_tag`.
//!
//! The phase-1/2 model mirrors `packages/client/src/promise/generated/types.ts`
//! and `packages/schema/src/*` exactly; see `docs/17-interfaces.md`.

pub mod agent;
pub mod audit;
pub mod automation;
pub mod canonical_tool;
pub mod capability;
pub mod config;
pub mod deploy;
pub mod error;
pub mod event;
pub mod external_agent;
pub mod file;
pub mod hex;
pub mod id;
pub mod inbox;
pub mod info;
pub mod location;
pub mod message;
pub mod mission;
pub mod payload;
pub mod permission;
pub mod policy;
pub mod random;
pub mod recipe;
pub mod session;
pub mod verification;
pub mod wait;

pub use agent::{AgentInfo, AgentMode, ProviderRequest};
pub use audit::{
    AuditSeverity, AuditThresholds, AuditWarning, BackgroundAudit, ContextAudit,
    DEFAULT_AUDIT_JOB_LOCK_WAIT_MS, DEFAULT_AUDIT_POLICY_DENIAL_PATTERN,
    DEFAULT_AUDIT_VERIFY_NUDGE_LOOP, JobAudit, LockWaitAudit, LongestWaitAudit, ObserverAudit,
    ObserverRepairsAudit, PolicyAudit, PolicyRecentAudit, ResourceAudit, SessionAuditReport,
    SessionTokensAudit, StepsAudit, TokensAudit, UnverifiedAudit, UsageAudit,
    VerificationRecentAudit, VerifyAudit,
};
pub use automation::{
    AUTOMATION_MAX_OUTPUT_BYTES, AutomationAction, AutomationActionInput, AutomationCreateInput,
    AutomationEventPosition, AutomationInfo, AutomationOutcome, AutomationPatchInput,
    AutomationRunCause, AutomationRunRecord, AutomationStatus, AutomationTarget, AutomationTime,
    AutomationTrigger, SessionTarget, SubagentTarget, automation_run_session_id,
    bound_automation_output, is_automation_run_session,
};
pub use canonical_tool::{
    CanonicalToolKind, NormalizedToolCall, normalize_tool_input, normalize_tool_metadata,
    normalize_vendor_tool_call,
};
pub use capability::{CapabilityAction, CapabilityGrant, CapabilityProfile};
pub use config::{ConfigDirectory, ConfigDocument, ConfigEntry, ConfigPatch};
pub use deploy::DeployPhase;
pub use error::ApiError;
pub use event::{Durable, EventEnvelope};
pub use external_agent::{
    ACP_POLICY_SIGNATURE_METADATA_KEY, ACP_SESSION_ID_METADATA_KEY, ANTIGRAVITY_ACP_PROVIDER_ID,
    CLAUDE_ACP_PROVIDER_ID, CODEX_ACP_PROVIDER_ID, COMPACTION_POLICY_SEGMENT,
    COPILOT_ACP_PROVIDER_ID, EXTERNAL_AGENT_MAX_AUTH_INPUT_BYTES, EXTERNAL_SESSION_METADATA_KEY,
    ExternalAgentAuthDescriptor, ExternalAgentAuthFlowState, ExternalAgentAuthFlowStatus,
    ExternalAgentAuthKind, ExternalAgentAvailability, ExternalAgentDescriptor,
    ExternalAgentInstallKind, ExternalAgentInstallPhase, ExternalAgentInstallState,
    ExternalAgentKind, ExternalAgentProfileSummary, ExternalAgentProtocol, ExternalAgentStatus,
    ExternalAgentUsageSnapshot, ExternalAgentUsageWindow, ExternalSessionBinding,
    GEMINI_CLI_ACP_PROVIDER_ID, GOOSE_ACP_PROVIDER_ID, KIRO_ACP_PROVIDER_ID,
    MCP_BRIDGE_ORCHESTRATOR_SERVER_NAME, MCP_BRIDGE_SERVER_NAME, acp_events, civil_from_days,
    external_agent_events, is_escape_mcp_server_name, utc_date_ymd,
};
pub use file::{FileDiff, FileEntry, FileKind, FileStatus};
pub use id::{
    AutomationId, CheckpointId, ContextBoxId, EventId, GoalId, LaneId, MemoryId, MessageId,
    MissionId, ObservationId, PermissionRequestId, PlanNodeId, ProjectId, RepairId,
    SavedPermissionId, SessionId, VerificationId, WaitId, message_id_from_event,
    project_id_from_directory,
};
pub use inbox::{Delivery, InboxItem, InboxKind};
pub use info::{ServerCapabilities, ServerInfo, ServerPaths};
pub use location::{DataEnvelope, EventLocation, LocationEnvelope, LocationRef, ProjectRef};
pub use message::{
    AgentSwitchedMessage, AssistantMessage, AssistantPart, AssistantRetry, AssistantTime,
    CompactionCompleted, CompactionFailed, CompactionMessage, CompactionReason, CompactionRunning,
    CompactionStatus, CompletedTime, ErrorResponse, FinishReason, IdleMessage,
    LocationSwitchedMessage, Message, MessageBody, MessageTime, ModelSwitchedMessage, Native,
    PreviousLocation, PromptAgentAttachment, PromptFileAttachment, PromptFileSource, PromptMention,
    PromptSkillAttachment, ReasoningPart, ShellExit, ShellMessage, ShellOutput, ShellStatus,
    SkillMessage, SnapshotInfo, StructuredError, SyntheticMessage, SystemMessage, TextPart,
    ToolContent, ToolPart, ToolState, ToolTime, UserMessage,
};
pub use mission::{MissionStatus, PlanNodeStatus};
pub use payload::{
    AutomationFired, AutomationUpdated, CheckpointCreated, CompactionCommandArgs, CompactionLevel,
    CompactionTrigger, DeployPhasePayload, EventPayload, InterruptReason, MissionBudgetUpdated,
    MissionCapabilityDelegated, MissionCapabilityUpdated, MissionConstraintsUpdated,
    MissionCreated, MissionGoalUpdated, MissionStatusChanged, MutationRecorded,
    PlanNodeStatusChanged, PlanNodeUpserted, PolicyDenied, STEP_LIMIT_PREFIX, SessionAgentSelected,
    SessionArchived, SessionCompactionDelta, SessionCompactionEnded, SessionCompactionFailed,
    SessionCompactionStarted, SessionCompactionSuggested, SessionCreated, SessionDeleted,
    SessionExecutionFailed, SessionExecutionInterrupted, SessionExecutionStarted,
    SessionExecutionStepLimit, SessionExecutionSucceeded, SessionIdle, SessionInboxCancelled,
    SessionInboxDelivered, SessionInboxDeliveryChanged, SessionInboxEnqueued,
    SessionMetadataUpdated, SessionModelFallback, SessionModelSelected, SessionMoved,
    SessionPermissions, SessionReasoningDelta, SessionReasoningEnded, SessionReasoningStarted,
    SessionRenamed, SessionRequestEnvelope, SessionRetryScheduled, SessionStatusUpdated,
    SessionStepEnded, SessionStepFailed, SessionStepStarted, SessionStepStreamEnded,
    SessionStepStreamed, SessionSynthetic, SessionTextDelta, SessionTextEnded, SessionTextStarted,
    SessionToolCalled, SessionToolFailed, SessionToolInputDelta, SessionToolInputEnded,
    SessionToolInputStarted, SessionToolProgress, SessionToolSuccess, SessionUnarchived,
    SessionUsageUpdated, SessionViewed, SessionWaitUpdated, VerificationNudge, VerificationQueued,
    VerificationRecorded, VerificationStarted, WaitBackgroundRequested, WaitDetached,
    WaitRegistered, WaitSettled, parse_step_limit, step_limit_reason,
};
pub use payload::{RequestInjection, canonical_message, digest, digest_sequence};
pub use permission::{
    Effect, PermissionReply, PermissionRequest, PermissionRule, PermissionSaved,
    PermissionSavedTime, PermissionSource, PermissionSourceKind,
};
pub use policy::{PolicyAlternative, PolicyDenial};
pub use recipe::{DEFAULT_RECIPE_TIMEOUT_MS, RecipeScope, VerificationRecipe};
pub use session::{
    CacheTokens, Cursor, ForkBoundary, ForkRef, LocationInfo, Metadata, ModelRef, Order,
    RetryAction, SessionInfo, SessionListQuery, SessionListResponse, SessionLocation,
    SessionOutcome, SessionRevert, SessionStatus, SessionTimes, Tokens,
};
pub use verification::{VerificationReceipt, VerifyScope, VerifyStatus};
pub use wait::{WaitInfo, WaitKind, WaitStatus};

/// Helper serializers keeping JSON wire invariants (finite costs, required `{}`).
pub mod serde_helpers {
    use serde::{Serializer, ser::SerializeMap};
    use serde_json::{Map, Value};

    /// Clamp non-finite floats (`NaN` / `±Infinity`) to `0.0` so wire JSON never emits `null`.
    #[must_use]
    pub fn finite_f64(value: f64) -> f64 {
        if value.is_finite() { value } else { 0.0 }
    }

    /// Predicate for `#[serde(skip_serializing_if)]` on `Option<f64>` cost fields.
    #[must_use]
    #[allow(clippy::ref_option)]
    pub fn is_none_or_non_finite(value: &Option<f64>) -> bool {
        !value.is_some_and(f64::is_finite)
    }

    #[allow(clippy::trivially_copy_pass_by_ref)]
    pub fn serialize_finite_f64<S>(value: &f64, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        serializer.serialize_f64(finite_f64(*value))
    }

    #[allow(clippy::ref_option)]
    pub fn serialize_finite_opt_f64<S>(
        value: &Option<f64>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value.filter(|v| v.is_finite()) {
            Some(v) => serializer.serialize_some(&v),
            None => serializer.serialize_none(),
        }
    }

    #[allow(clippy::ref_option)]
    pub fn serialize_running_metadata<S>(
        value: &Option<Map<String, Value>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
    {
        match value {
            Some(map) => serializer.serialize_some(map),
            None => serializer.serialize_map(Some(0))?.end(),
        }
    }
}

/// Current Unix time in milliseconds.
#[must_use]
pub fn now_millis() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}
