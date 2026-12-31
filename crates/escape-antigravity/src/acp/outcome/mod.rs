//! Turn outcome inspection via read-only Antigravity conversation SQLite logs.
//!
//! `agy acp` returns `stopReason = "end_turn"` or `"refusal"` for several
//! distinct API failure shapes whose root cause (quota exhaustion + reset timer,
//! Google 403 `VALIDATION_REQUIRED`, broken `INVALID_THINKING_SIGNATURE`, or
//! post-model 404 transient error) is only written to
//! `<profile>/antigravity-acp/conversations/<sessionId>.db` in `steps`.

mod parse;
#[cfg(test)]
mod tests;

pub use parse::{epoch_ms_to_rfc3339, parse_go_duration_ms, parse_rfc3339_utc_ms};

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};
use serde::{Deserialize, Serialize};

use super::profile::antigravity_managed_path;
use parse::{
    contains_quota_exhausted, current_epoch_ms, extract_reset_at, extract_validation_required,
    is_invalid_thinking_signature, parse_api_error,
};

const ERROR_STEP_TYPE: i64 = 17;
const PLANNER_RESPONSE_STEP_TYPE: i64 = 15;
const MAX_ERROR_PAYLOAD_BYTES: usize = 16_384;

/// Classified reason an ACP turn failed or halted unexpectedly.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnFailureKind {
    /// Upstream quota exhausted (`QUOTA_EXHAUSTED` or `stopReason == "refusal"`).
    QuotaExhausted,
    /// Temporary rate limit (`HTTP 429` / `RESOURCE_EXHAUSTED`).
    RateLimited,
    /// Google Cloud Code requires interactive verification (`403 VALIDATION_REQUIRED`).
    ValidationRequired,
    /// Vendor CLI / ACP runtime requires interactive sign-in (JSON-RPC `-32000`).
    AuthRequired,
    /// Saved Claude thinking block signature invalidated; session is broken and must restart.
    InvalidThinkingSignature,
    /// Post-model 404 edge glitch retryable via `"continue"`.
    TransientNotFound,
    /// Unclassified or 5xx/404-before-model provider error.
    ProviderError,
}

/// Disposition indicating whether the existing ACP session ID remains usable.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionDisposition {
    /// Session conversation history can handle future prompts.
    Reusable,
    /// Session history contains an unrecoverable signature/state corruption; open a fresh session.
    Broken,
}

/// Structured outcome classification extracted after a prompt completes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnOutcomeClassification {
    /// Error classification.
    pub kind: TurnFailureKind,
    /// Human-readable error summary safe for UI display.
    pub message: String,
    /// Upstream status/reason code (`QUOTA_EXHAUSTED`, `VALIDATION_REQUIRED`, `INTERNAL`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    /// Whether retrying automatically or on user action makes sense.
    pub retryable: bool,
    /// UTC RFC3339 timestamp when quota/rate limit resets, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_at: Option<String>,
    /// Google account verification URL (`VALIDATION_REQUIRED`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_url: Option<String>,
    /// Whether existing ACP session remains reusable.
    pub disposition: SessionDisposition,
    /// Suggested resume prompt when transient failure happened mid-stream.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_with: Option<String>,
}

/// Snapshot taken right before sending a `session/prompt` so outcome checks inspect only new steps.
#[derive(Debug, Clone)]
pub struct PromptOutcomeBaseline {
    db_path: Option<PathBuf>,
    before_idx: i64,
}

#[derive(Debug)]
struct LastStep {
    step_type: i64,
    payload: Vec<u8>,
    reached_model: bool,
}

impl PromptOutcomeBaseline {
    /// Async wrapper for [`Self::capture`] executing SQLite/fs work off the Tokio runtime.
    pub async fn capture_async(profile_dir: PathBuf, session_id: String) -> Self {
        tokio::task::spawn_blocking(move || Self::capture(&profile_dir, &session_id))
            .await
            .unwrap_or(Self {
                db_path: None,
                before_idx: -1,
            })
    }

    /// Captures current `max(idx)` for `session_id` without following symlinks.
    #[must_use]
    pub fn capture(profile_dir: &Path, session_id: &str) -> Self {
        let db_path = safe_session_db_path(profile_dir, session_id);
        let before_idx = db_path
            .as_deref()
            .and_then(read_last_step_idx)
            .unwrap_or(-1);
        Self {
            db_path,
            before_idx,
        }
    }

    /// Async wrapper for [`Self::classify`] executing SQLite reads off the Tokio runtime.
    pub async fn classify_async(
        &self,
        stop_reason: &str,
        now_epoch_ms: Option<i64>,
    ) -> Option<TurnOutcomeClassification> {
        let cloned = Self {
            db_path: self.db_path.clone(),
            before_idx: self.before_idx,
        };
        let reason = stop_reason.to_owned();
        tokio::task::spawn_blocking(move || cloned.classify(&reason, now_epoch_ms))
            .await
            .ok()
            .flatten()
    }

    /// Evaluates turn outcome after `session/prompt` returns `stop_reason`.
    /// Returns `None` when the turn completed normally without a failing step.
    #[must_use]
    pub fn classify(
        &self,
        stop_reason: &str,
        now_epoch_ms: Option<i64>,
    ) -> Option<TurnOutcomeClassification> {
        let now_ms = now_epoch_ms.or_else(current_epoch_ms);
        let last_step = self
            .db_path
            .as_deref()
            .and_then(|path| read_last_step_after(path, self.before_idx));
        classify_turn_failure(stop_reason, last_step.as_ref(), now_ms)
    }
}

pub(super) fn safe_session_db_path(profile_dir: &Path, session_id: &str) -> Option<PathBuf> {
    if !super::profile::is_valid_acp_session_id(session_id) {
        return None;
    }
    let filename = format!("{session_id}.db");
    antigravity_managed_path(
        profile_dir,
        &["antigravity-acp", "conversations", &filename],
        true,
    )
    .map(|managed| managed.path)
}

fn open_readonly_steps_db(path: &Path) -> Option<Connection> {
    if !path.is_file() {
        return None;
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    let _ = conn.busy_timeout(Duration::from_millis(100));
    let has_steps: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'steps' LIMIT 1",
            [],
            |row| row.get(0),
        )
        .ok();
    has_steps.map(|_| conn)
}

fn read_last_step_idx(path: &Path) -> Option<i64> {
    let conn = open_readonly_steps_db(path)?;
    conn.query_row("SELECT COALESCE(max(idx), -1) FROM steps", [], |row| {
        row.get::<_, i64>(0)
    })
    .ok()
}

fn read_last_step_after(path: &Path, before_idx: i64) -> Option<LastStep> {
    let conn = open_readonly_steps_db(path)?;
    let (step_type, payload): (i64, Vec<u8>) = conn
        .query_row(
            "SELECT step_type, substr(step_payload, 1, ?1) FROM steps WHERE idx > ?2 ORDER BY idx DESC LIMIT 1",
            rusqlite::params![MAX_ERROR_PAYLOAD_BYTES.cast_signed(), before_idx],
            |row| Ok((row.get(0)?, row.get::<_, Option<Vec<u8>>>(1)?.unwrap_or_default())),
        )
        .ok()?;
    let reached_model: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM steps WHERE idx > ?1 AND step_type = ?2)",
            rusqlite::params![before_idx, PLANNER_RESPONSE_STEP_TYPE],
            |row| row.get(0),
        )
        .unwrap_or(false);
    Some(LastStep {
        step_type,
        payload,
        reached_model,
    })
}

fn classify_turn_failure(
    stop_reason: &str,
    step: Option<&LastStep>,
    now_epoch_ms: Option<i64>,
) -> Option<TurnOutcomeClassification> {
    let error_text = step
        .filter(|s| s.step_type == ERROR_STEP_TYPE)
        .map(|s| String::from_utf8_lossy(&s.payload).into_owned());

    if error_text.is_none() && stop_reason != "refusal" {
        return None;
    }
    let text = error_text.as_deref().unwrap_or("");
    let api_err = parse_api_error(text);

    if stop_reason == "refusal" || contains_quota_exhausted(text) {
        return Some(TurnOutcomeClassification {
            kind: TurnFailureKind::QuotaExhausted,
            message: "You have reached your Antigravity quota for this period.".to_owned(),
            code: api_err
                .as_ref()
                .map(|a| a.status_name.clone())
                .or_else(|| Some("QUOTA_EXHAUSTED".to_owned())),
            retryable: true,
            reset_at: extract_reset_at(text, now_epoch_ms),
            verification_url: None,
            disposition: SessionDisposition::Reusable,
            resume_with: None,
        });
    }

    if is_invalid_thinking_signature(text) {
        return Some(TurnOutcomeClassification {
            kind: TurnFailureKind::InvalidThinkingSignature,
            message: "Antigravity's saved conversation can no longer be sent to the model. The next message starts a fresh Antigravity session."
                .to_owned(),
            code: Some("INVALID_THINKING_SIGNATURE".to_owned()),
            retryable: true,
            reset_at: None,
            verification_url: None,
            disposition: SessionDisposition::Broken,
            resume_with: None,
        });
    }

    if let Some(verification) = extract_validation_required(text) {
        return Some(TurnOutcomeClassification {
            kind: TurnFailureKind::ValidationRequired,
            message: "Verify your Google account, then retry this turn.".to_owned(),
            code: Some("VALIDATION_REQUIRED".to_owned()),
            retryable: false,
            reset_at: None,
            verification_url: verification.url,
            disposition: SessionDisposition::Reusable,
            resume_with: None,
        });
    }

    let Some(parsed) = api_err else {
        return Some(TurnOutcomeClassification {
            kind: TurnFailureKind::ProviderError,
            message: "Antigravity stopped this turn because of an error.".to_owned(),
            code: None,
            retryable: false,
            reset_at: None,
            verification_url: None,
            disposition: SessionDisposition::Reusable,
            resume_with: None,
        });
    };

    let rate_limited = parsed.http_status == 429 || parsed.status_name == "RESOURCE_EXHAUSTED";
    let reached_model = step.is_some_and(|s| s.reached_model);
    let transient_not_found = parsed.http_status == 404 && reached_model;
    let kind = if rate_limited {
        TurnFailureKind::RateLimited
    } else if transient_not_found {
        TurnFailureKind::TransientNotFound
    } else {
        TurnFailureKind::ProviderError
    };
    let retryable = rate_limited || transient_not_found || parsed.http_status >= 500;
    Some(TurnOutcomeClassification {
        kind,
        message: parsed.message,
        code: Some(parsed.status_name),
        retryable,
        reset_at: extract_reset_at(text, now_epoch_ms),
        verification_url: None,
        disposition: SessionDisposition::Reusable,
        resume_with: transient_not_found.then(|| "continue".to_owned()),
    })
}
