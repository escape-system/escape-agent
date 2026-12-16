use serde_json::Value;

use crate::runtime::Runtime;
use crate::subagent::settings::SubagentSettings;
use crate::subagent::spawn::QuotaSnapshot;
use crate::subagent::state::WarmCallerData;

pub(in crate::subagent::spawn::prepare) struct SelectedChildModel {
    pub model_value: Value,
    pub created_model: Option<oc_types::ModelRef>,
    pub source: oc_subagents::ModelSource,
    pub quota_snapshot: Option<QuotaSnapshot>,
    pub key_health: Vec<Value>,
    pub rejected_models: Vec<oc_subagents::ModelSkip>,
}

pub(in crate::subagent::spawn::prepare) struct SelectModelParams<'a> {
    pub runtime: &'a Runtime,
    pub agent: &'a str,
    pub input: &'a Value,
    pub warm: &'a WarmCallerData,
    pub caller_node: &'a oc_subagents::SessionNode,
    pub parent: &'a oc_subagents::SessionNode,
    pub parent_info: &'a oc_types::SessionInfo,
    pub settings: &'a SubagentSettings,
}
