//! ACP (Agent Client Protocol) control-plane client for the official Antigravity
//! runtime.
//!
//! This is the ToS-safe path: the official `agy acp` runtime keeps its own
//! agent loop, system prompt, tools and OAuth tokens; this client only manages
//! the process, speaks ACP over stdio, and renders updates. It never reads or
//! forwards OAuth tokens and never turns the runtime into a raw model proxy.
//!
//! See `docs/31-antigravity-acp.md` for the architecture decision.

pub mod archive;
pub mod catalog;
pub mod client;
pub mod discovery;
pub mod edit_location;
pub mod error;
pub mod external_agents;
pub mod install;
pub mod manager;
pub mod normalize;
pub mod outcome;
pub mod process;
pub mod profile;
pub mod protocol;
pub mod session;
pub mod tool_names;
pub mod usage;

pub use archive::{ArchiveFormat, ExpectedDigest, extract_archive, sha256_hex, sha512_hex};
pub use catalog::{
    ACP_PROVIDER_ID, ACP_PROVIDER_NAME, acp_catalog_models, acp_provider_info,
    fallback_resolved_model, normalize_acp_model_id, normalize_provider_model_id,
    overlay_acp_catalog, parse_acp_config_models, parse_acp_config_models_for,
    provider_fallback_resolved_model, resolve_acp_catalog_model, resolve_provider_catalog_model,
    select_acp_model_configs, select_provider_model_configs,
};
pub use client::{AcpClientHandler, AutoApproveClient, DenyAllClient, confine_path, slice_lines};
pub use discovery::{
    AntigravityRuntime, MIN_RUNTIME, RECOMMENDED_RUNTIME, RuntimeDiscovery, RuntimeSource,
    RuntimeVersion, client_info, managed_child_env, which,
};
pub use edit_location::{EditDiffPreview, antigravity_edit_patch, read_pre_edit_file};
pub use error::{AcpError, Result};
pub use external_agents::{
    AntigravityDriver, CodexAppServerDriver, ExternalAgentDriver, ExternalAgentHub,
    ExternalAgentLifecycleEvent, ExternalAgentLifecycleManager, GenericAcpConfig, GenericAcpDriver,
    PrepareExternalSessionRequest, antigravity_auth_methods, builtin_external_agents,
    discover_external_agents, parse_acp_registry_descriptors, probe_external_agent,
};
pub use install::{
    ANTIGRAVITY_CLI_MANIFEST_BASE, AntigravityInstaller, InstallPhase, InstallState,
    InstallerConfig, OFFICIAL_AGENT_NAME, ReleaseAsset,
};
pub use manager::{
    AcpManagerEvent, AcpMcpBridgeTarget, AcpProfileSnapshot, AcpPromptOutcome, AcpSessionPolicy,
    AcpSessionSummary, AntigravityAcpConfig, AntigravityAcpManager, AntigravityAcpStatus,
    AuthFlowSnapshot, AuthProgressStatus, PendingPermissionSnapshot, PendingQuestionSnapshot,
    PermissionChoiceSnapshot, PromptAttachment, prepare_prompt_blocks,
};
pub use normalize::{
    NormalizedElicitationForm, NormalizedQuestion, QuestionChoice, ReadRepair,
    UpdateStepsPlanNormalizer, extract_elicitation_form, extract_security_warning,
    extract_user_input_question, is_user_input_request, normalize_session_update,
    resolve_elicitation_answers, resolve_user_input_answer, strip_inline_data_uris,
    wire_session_mode,
};
pub use outcome::{
    PromptOutcomeBaseline, SessionDisposition, TurnFailureKind, TurnOutcomeClassification,
};
pub use process::RuntimeProcess;
pub use profile::{
    AntigravityAuthConfig, AntigravityAuthMethod, AntigravityProfile, CUSTOM_AGENT_MIN_VERSION,
    CUSTOM_AGENT_NAME, CodeLoginProcess, LoginRedirectKind, ManagedPath, PendingOAuthAuthorization,
    antigravity_managed_path, filter_duplicate_mcp_servers, friendly_auth_error,
    is_sign_in_required_rpc, read_profile_mcp_names, wait_for_profile_mcp_servers,
};
pub use protocol::{
    AgentCapabilities, AuthMethod, CLIENT_NAME, CLIENT_TITLE, CLIENT_VERSION, ContentBlock,
    Implementation, InitializeParams, InitializeResponse, PROTOCOL_VERSION, PermissionOption,
    PromptCapabilities, PromptResponse, RequestPermissionOutcome, RequestPermissionParams,
    RequestPermissionResult, SessionUpdate, ToolCall, ToolCallStatus, ToolCallUpdate,
};
pub use session::{
    AcpClient, AcpClientOptions, AcpConnection, DEFAULT_REQUEST_TIMEOUT, SessionUpdateEvent,
};
pub use usage::{
    ANTIGRAVITY_USAGE_MIN_VERSION, AntigravityUsageReport, AntigravityUsageWindow, UsageWindowKind,
    parse_usage_json, probe_usage,
};
