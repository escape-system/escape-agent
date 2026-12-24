//! Embedded, ordered migrations.
//!
//! Every migration runs in its own transaction and is recorded in `migration`
//! with a checksum. A checksum mismatch refuses to start the store.

mod core;
mod extensions;
mod wire;

use self::core::{
    ADDITIVE, FORM, LANE_TICKET_MESSAGE, LANE_TICKET_OUTPUT_PATH, LANE_TICKET_QUEUED_IDX,
    MEMORY_FTS, PROJECT_ARCHIVED, SCHEDULE, SNAPSHOT,
};
use self::extensions::{
    AUTOMATION, BLOB_STORE, CONTEXT_BOX, CONTEXT_BOX_PROJECT_RESET_MEMORY, CONTEXT_BOX_SCOPE,
    DEPLOY_AUDIT, GOAL_WAIT_STARTED, GOAL_WAIT_UNTIL, JOB, MESSAGE_ASSISTANT_TIME_IDX, MESSAGE_FTS,
    MISSION_LEDGER, SESSION_IDLE_REASON, STORE_PERF_INDEXES, VERIFICATION_LEDGER,
};
use self::wire::WIRE;

pub(crate) struct Migration {
    pub(crate) id: &'static str,
    pub(crate) sql: &'static str,
    /// When set, the migration is skipped (but still recorded) if the column
    /// already exists, so `ALTER TABLE ... ADD COLUMN` stays idempotent.
    pub(crate) column_guard: Option<(&'static str, &'static str)>,
}

pub(crate) const MIGRATIONS: &[Migration] = &[
    Migration {
        id: "0001_wire",
        sql: WIRE,
        column_guard: None,
    },
    Migration {
        id: "0002_additive",
        sql: ADDITIVE,
        column_guard: None,
    },
    Migration {
        id: "0003_memory_fts",
        sql: MEMORY_FTS,
        column_guard: None,
    },
    Migration {
        id: "0004_project_archived",
        sql: PROJECT_ARCHIVED,
        column_guard: Some(("project", "archived")),
    },
    Migration {
        id: "0005_form",
        sql: FORM,
        column_guard: None,
    },
    Migration {
        id: "0006_lane_ticket_message",
        sql: LANE_TICKET_MESSAGE,
        column_guard: Some(("lane_ticket", "message")),
    },
    Migration {
        id: "0007_lane_ticket_output_path",
        sql: LANE_TICKET_OUTPUT_PATH,
        column_guard: Some(("lane_ticket", "output_path")),
    },
    Migration {
        id: "0008_lane_ticket_queued_idx",
        sql: LANE_TICKET_QUEUED_IDX,
        column_guard: None,
    },
    Migration {
        id: "0009_schedule",
        sql: SCHEDULE,
        column_guard: None,
    },
    Migration {
        id: "0010_snapshot",
        sql: SNAPSHOT,
        column_guard: None,
    },
    Migration {
        id: "0011_context_box",
        sql: CONTEXT_BOX,
        column_guard: None,
    },
    Migration {
        id: "0012_session_idle_reason",
        sql: SESSION_IDLE_REASON,
        column_guard: Some(("session_v2", "idle_reason")),
    },
    Migration {
        id: "0013_context_box_scope",
        sql: CONTEXT_BOX_SCOPE,
        column_guard: Some(("context_box", "scope")),
    },
    Migration {
        id: "0014_message_assistant_time_idx",
        sql: MESSAGE_ASSISTANT_TIME_IDX,
        column_guard: None,
    },
    Migration {
        id: "0015_context_box_project_and_reset_memory",
        sql: CONTEXT_BOX_PROJECT_RESET_MEMORY,
        column_guard: None,
    },
    Migration {
        id: "0016_job",
        sql: JOB,
        column_guard: None,
    },
    Migration {
        id: "0017_goal_wait_started",
        sql: GOAL_WAIT_STARTED,
        column_guard: Some(("goal", "wait_started_ms")),
    },
    Migration {
        id: "0018_goal_wait_until",
        sql: GOAL_WAIT_UNTIL,
        column_guard: Some(("goal", "wait_until_ms")),
    },
    Migration {
        id: "0019_verification_ledger",
        sql: VERIFICATION_LEDGER,
        column_guard: None,
    },
    Migration {
        id: "0020_mission_ledger",
        sql: MISSION_LEDGER,
        column_guard: None,
    },
    Migration {
        id: "0021_deploy_audit",
        sql: DEPLOY_AUDIT,
        column_guard: None,
    },
    Migration {
        id: "0022_automation",
        sql: AUTOMATION,
        column_guard: None,
    },
    Migration {
        id: "0023_message_fts",
        sql: MESSAGE_FTS,
        column_guard: None,
    },
    Migration {
        id: "0024_blob_store",
        sql: BLOB_STORE,
        column_guard: None,
    },
    Migration {
        id: "0025_store_perf_indexes",
        sql: STORE_PERF_INDEXES,
        column_guard: None,
    },
];
