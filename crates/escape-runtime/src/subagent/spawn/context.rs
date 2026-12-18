use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::super::settings::SubagentSettings;

impl SpawnContext {
    /// `{sessionID, status}` plus the resolved-model report.
    pub(super) fn result_metadata(&self, child: &str, status: &str) -> Value {
        let mut map = serde_json::Map::new();
        map.insert("sessionID".to_owned(), Value::String(child.to_owned()));
        map.insert("status".to_owned(), Value::String(status.to_owned()));
        map.extend(self.report_metadata());
        Value::Object(map)
    }

    /// The optional report fields, omitted when unknown (never `null`).
    pub(super) fn report_metadata(&self) -> serde_json::Map<String, Value> {
        let mut map = serde_json::Map::new();
        map.insert("model".to_owned(), self.model_value.clone());
        map.insert(
            "modelSource".to_owned(),
            Value::String(self.model_source.as_str().to_owned()),
        );
        if let Some(quota) = &self.quota_snapshot {
            map.insert("quota".to_owned(), quota.to_json());
        }
        // Only the cooling keys are reported; an all-healthy pool omits the field
        // entirely instead of publishing an empty array.
        if !self.key_health.is_empty() {
            map.insert(
                "keyHealth".to_owned(),
                Value::Array(self.key_health.clone()),
            );
        }
        if !self.rejected_models.is_empty() {
            map.insert(
                "rejectedModels".to_owned(),
                Value::Array(
                    self.rejected_models
                        .iter()
                        .map(|skip| {
                            json!({
                                "reference": skip.reference,
                                "source": skip.source.as_str(),
                                "reason": skip.reason.as_str(),
                            })
                        })
                        .collect(),
                ),
            );
        }
        map
    }

    pub(super) fn annotate_metadata(&self, result: &mut escape_tools::ToolResult) {
        let report = self.report_metadata();
        if report.is_empty() {
            return;
        }
        let mut map = match result.metadata.take() {
            Some(Value::Object(map)) => map,
            _ => serde_json::Map::new(),
        };
        map.extend(report);
        result.metadata = Some(Value::Object(map));
    }
}

/// Per-model quota state at spawn time, reported in tool metadata.
#[derive(Debug, Clone)]
pub(super) struct QuotaSnapshot {
    pub(super) provider_id: String,
    pub(super) remaining_pct: Option<f64>,
    pub(super) limited: bool,
    pub(super) spend_usd: Option<f64>,
    pub(super) window_hours: u32,
}

impl QuotaSnapshot {
    fn to_json(&self) -> Value {
        let mut map = serde_json::Map::new();
        map.insert(
            "providerID".to_owned(),
            Value::String(self.provider_id.clone()),
        );
        if let Some(pct) = self.remaining_pct {
            map.insert("remainingPercent".to_owned(), json!(pct));
        }
        map.insert("limited".to_owned(), Value::Bool(self.limited));
        if let Some(spend) = self.spend_usd {
            map.insert("spendUsd".to_owned(), json!(spend));
        }
        map.insert("windowHours".to_owned(), json!(self.window_hours));
        Value::Object(map)
    }
}

pub(super) struct SpawnContext {
    pub(super) runtime: Runtime,
    pub(super) caller: String,
    /// Physical parent row id in `session_v2` (`None` when placed as a peer of
    /// a root session, `Some(caller)` for nested children, or the coordinator's
    /// logical parent when attaching workers onto the main session).
    pub(super) parent_id: Option<String>,
    /// Logical peer session id when placed beside the caller (`metadata.peerID`).
    pub(super) peer_id: Option<String>,
    /// Owning coordinator id when `parent_id != caller` (`metadata.coordinatorID`).
    pub(super) coordinator_id: Option<String>,
    pub(super) agent: String,
    pub(super) settings: SubagentSettings,
    pub(super) limits: escape_subagents::Limits,
    pub(super) active_children: u32,
    pub(super) plan: escape_subagents::ChildPlan,
    pub(super) parent_root_id: String,
    pub(super) parent_info: escape_types::SessionInfo,
    pub(super) model_value: Value,
    pub(super) created_model: Option<escape_types::ModelRef>,
    pub(super) model_source: escape_subagents::ModelSource,
    pub(super) quota_snapshot: Option<QuotaSnapshot>,
    /// Cooling-down keys of the chosen model's provider at spawn time; empty
    /// when every key is healthy.
    pub(super) key_health: Vec<Value>,
    pub(super) rejected_models: Vec<escape_subagents::ModelSkip>,
    pub(super) role: escape_subagents::Role,
    pub(super) lane: Option<String>,
    pub(super) group: Option<String>,
    pub(super) allow_peers: Vec<String>,
    pub(super) capabilities: Option<Vec<escape_types::CapabilityGrant>>,
}

impl SpawnContext {
    /// Session that receives child completion/failure deliveries and watches.
    pub(in crate::subagent) fn reports_to(&self) -> &str {
        self.coordinator_id
            .as_deref()
            .or(self.peer_id.as_deref())
            .unwrap_or(&self.caller)
    }

    /// Session whose spawn rate window and active-child cap govern this spawn.
    pub(in crate::subagent) fn budget_owner(&self) -> &str {
        self.parent_id.as_deref().unwrap_or(&self.caller)
    }
}

pub(super) struct SpawnedPartitionChild {
    pub(super) session_id: String,
    pub(super) prompt_id: String,
    pub(super) partition_index: usize,
    pub(super) partition_count: usize,
    pub(super) files: Vec<String>,
}

pub(super) struct PartitionMeta {
    pub(super) index: usize,
    pub(super) count: usize,
    pub(super) files: Vec<String>,
}
