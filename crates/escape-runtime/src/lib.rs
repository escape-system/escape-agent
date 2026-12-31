//! Session runtime: actor-per-session turn loop.
//!
//! Phase 2 builds the execution engine on top of the pure primitives:
//! expectation contract, instruction prefix, token estimates and compaction
//! templates.
//!
//! # Execution model
//!
//! One actor exists per session. The server owns prompt admission: it writes
//! the inbox row and user message, then calls [`Runtime::notify`]. The actor
//! promotes one deliverable inbox row, loads the session/agent/model/tools,
//! runs the step loop, and settles `session.execution.*` before releasing the
//! (process-local) claim. `start` repairs rows left by a crashed process and
//! wakes sessions with pending input.
//!
//! Durable state is written before the event that describes it. Assistant
//! messages are appended once per step and rewritten at text end, tool call,
//! tool result and step end; assistant text deltas are never persisted.
//! Instruction deltas are the exception: `session.instructions.updated` is
//! stored in the session log (durable, v2) before it is published.
//!
//! # Default prompt
//!
//! When the selected agent has no `system` field the runtime uses
//! [`prompt::default_system_prompt`]: a concise coding-agent prompt that lists
//! the filtered tool names, the working directory and the platform, and
//! explains the `expectation` contract. `agent.system` replaces it; the
//! instruction builtins (date and `<env>`) are always appended as a second
//! system part.
//!
//! # Model adapter
//!
//! [`RuntimeConfig::client`] is a real [`escape_llm::SharedLlmClient`]. It is
//! adapted into [`ModelClient`] by [`LlmClientAdapter`]. Tests construct the
//! runtime with [`Runtime::new_with_model_client`] and a scripted client, so
//! no HTTP request is made offline.
//!
//! # Host wiring
//!
//! Project-scoped and session-scoped knowledge uses unified context boxes
//! (`docs/25-context-boxes.md`), persisted in [`escape_store::Store`] and exposed
//! via [`BoxTools`].
//!
//! The scribe model used by `digest` is host-owned: adapt an `escape-llm`
//! one-shot completion to [`ScribeModel`] and pass it to
//! [`Runtime::with_scribe`].
//!
//! # Subagent tools
//!
//! Every session turn merges [`SubagentTools`] into the registry: `subagent`,
//! `talk`, `roster`, `session_write` and `digest`. Spawning, messaging and
//! writing are decided by `escape_subagents::Policy` with the `subagents` config
//! section; spawn and sibling rate budgets plus the digest cache live in the
//! runtime. Background children report back through a synthetic parent message
//! carrying `metadata.source="subagent"`.
//!
//! # Goal, box, skill and lane tools
//!
//! Every turn also merges the runtime-owned tool sets:
//! [`goal::GoalTools`] (`goal_set`, `goal_update`, `goal_complete`,
//! `goal_status`), [`BoxTools`] (`box_list`, `box_read`, `box_write`,
//! `box_edit`, `box_search`, `box_meta`, `box_delete`, `compact_context`),
//! [`skill::SkillTools`] (`skill`, `skill_write`, `skill_lint`) and
//! [`job::JobTools`] (`job`, plus a conveyor-aware `shell` that shadows the
//! built-in). The job tools dispatch through [`escape_jobs::JobService`] attached
//! with [`Runtime::with_jobs`].
//!
//! Hosts add their own dynamic tools with [`Runtime::add_tool_provider`];
//! providers are merged between [`RuntimeConfig::tools`] and the runtime tool
//! sets on every execution.

pub mod audit;
pub mod automation;
pub mod capability;
pub mod compaction;
mod context_box;
pub mod expectation;
pub mod goal;
mod goal_store;
pub mod instructions;
pub mod job;
mod key_health;
pub mod mission;
mod observer;
pub mod prompt;
mod recover;
mod runtime;
pub mod skill;
mod snapshot;
pub mod subagent;
pub mod tokens;
mod turn;

pub use automation::{
    AUTOMATION_COMMAND_PROMPT, AutomationError, AutomationService, AutomationTools,
};
pub use compaction::{CompactionConfig, CompactionResult, SUMMARY_SECTIONS, summary_prompt};
pub use context_box::{
    BOX_READ_CHUNK, BoxTools, MAX_BOX_WRITE_CHARS, render_box_index, render_project_box_index,
};
pub use expectation::{Expectation, ExpectationError, extract, inject};
pub use goal::GoalTools;
pub use goal_store::StoreGoalStore;
pub use instructions::{
    InstructionDelta, InstructionSet, InstructionSource, SourceKind, hash_text, render,
};
pub use job::{
    DeployExecutor, DeployPlan, DeployPlanError, DeployRequest, JobTools, LaneTools,
    ProcessJobRunner, ProcessLaneRunner, cleanup_stale_job_logs, cleanup_stale_lane_logs,
    recover_deploy_runs, request_from_job, resolve_deploy_plan, session_for_job, validate_version,
};
pub use observer::{ObserverBinding, RepairChannel, RepairCommand};
pub use prompt::{
    InstructionAssembly, InstructionContext, MAX_STEPS_PROMPT, assemble_instructions,
    default_system_prompt, instruction_sources,
};
pub use runtime::update_resume::{
    RuntimeUpdateSnapshot, UpdateJobSnapshot, UpdateResumeContext, UpdateResumeSummary,
    UpdateSessionSnapshot, is_idempotent_command,
};
pub use runtime::{
    CheckpointInfo, EditDiagnosticsHook, EventSink, HarnessAttachment, HarnessCancelToken,
    HarnessPolicyNoteContext, HarnessRegistry, HarnessStreamEvent, HarnessToolStatus,
    HarnessTurnHook, HarnessTurnOutcome, HarnessTurnRequest, LlmClientAdapter,
    MAX_STOP_HOOK_BLOCKS, ModelClient, PendingRetryView, PermissionAsk, PermissionDecision,
    PermissionHandler, PluginHookSink, PostEditDiagnostics, Runtime, RuntimeConfig, RuntimeError,
    ScribeError, ScribeFuture, ScribeModel, StopHookDecision, ToolHookDecision, ToolHookEvent,
    ToolHookOutcome, ToolProvider, TreeRuntimeSnapshot,
};
pub use skill::SkillTools;
pub use subagent::SubagentTools;
pub use subagent::settings::{FallbackPolicy, ModelsPolicy, models_policy};
pub use tokens::{
    IMAGE_TOKENS, PDF_TOKENS, PromptEstimate, compaction_ceiling, estimate_after_anchor,
    estimate_text, precompute_threshold, reserve, should_compact,
};
pub use turn::compaction::{
    FileActivity, HandoffBoxDraft, HandoffLevel, HandoffSummary, StructuredSummary,
    format_summary_or_raw, sanitize_box_key, unique_box_key,
};
pub use turn::verify::QueuedVerification;
pub use turn::{
    is_complex_root_restricted_tool, is_orchestration_mcp_tool, is_orchestrator_allowed_job_action,
    is_orchestrator_blocked_tool, tool_action,
};
