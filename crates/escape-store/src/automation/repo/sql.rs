use std::sync::LazyLock;

use escape_types::{
    AUTOMATION_MAX_OUTPUT_BYTES, AutomationId, AutomationRunRecord, ProjectId, SessionId,
    bound_automation_output,
};
use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};

use super::model::{AutomationRow, AutomationSettle, AutomationUpdate, NewAutomation};
use super::row::{decode_automation_row, decode_automation_run_row};
use super::{AUTOMATION_COLUMNS, AUTOMATION_RUN_COLUMNS, DEFAULT_RUN_LIMIT, MAX_RUN_LIMIT};
use crate::db::{self, Store, in_tx};
use crate::error::StoreError;

static GET_AUTOMATION_SQL: LazyLock<String> =
    LazyLock::new(|| format!("SELECT {AUTOMATION_COLUMNS} FROM automation WHERE id = ?1"));
static DUE_AUTOMATIONS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT {AUTOMATION_COLUMNS} FROM automation
         WHERE status = 'active'
           AND next_due_at IS NOT NULL
           AND next_due_at <= ?1
           AND (retry_at IS NULL OR retry_at <= ?1)
         ORDER BY next_due_at ASC, id ASC
         LIMIT ?2"
    )
});
static LIST_RUNS_SQL: LazyLock<String> = LazyLock::new(|| {
    format!(
        "SELECT {AUTOMATION_RUN_COLUMNS} FROM automation_run
         WHERE automation_id = ?1
         ORDER BY started_at DESC, id DESC
         LIMIT ?2"
    )
});
