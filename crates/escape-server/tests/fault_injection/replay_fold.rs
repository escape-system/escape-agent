//! Incident fixture fold metrics (capability loss, deduped background requests,
//! progressed-tool cancellations) and JSONL loader.

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde_json::{Value, json};

pub(crate) const ROOT: &str = "ses_fixture_root";
pub(crate) const MISSION: &str = "mis_fixture_root";
const CORE_TOOLS: [&str; 8] = [
    "read",
    "glob",
    "grep",
    "code_intel",
    "code_map",
    "shell",
    "job",
    "lane",
];
const CORE_ACTIONS: [&str; 5] = ["fs.read", "fs.search", "git.read", "verify", "delegate"];

pub(crate) fn fixture_path() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../escape-testkit/fixtures/mission-runtime/incident.jsonl")
}

pub(crate) fn load_records() -> Vec<Value> {
    let raw = std::fs::read_to_string(fixture_path()).expect("fixture readable");
    raw.lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).expect("fixture JSONL line"))
        .collect()
}

#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct FoldMetrics {
    pub(crate) capability_loss: Vec<String>,
    pub(crate) denials_without_alternative: usize,
    pub(crate) effective_noop_detaches: usize,
    pub(crate) raw_noop_requests: usize,
    pub(crate) background_requests: usize,
    pub(crate) deduped_background_requests: usize,
    pub(crate) progressing_observations: usize,
    pub(crate) progressed_cancelled: usize,
    pub(crate) observer_cancellations: usize,
    pub(crate) policy_denials: usize,
    pub(crate) verify_nudges: usize,
    pub(crate) verify_loops: usize,
    pub(crate) wrapped_verifications: usize,
    pub(crate) tool_inventories: usize,
}

impl FoldMetrics {
    pub(crate) fn to_json(&self) -> Value {
        json!({
            "capabilityLoss": self.capability_loss,
            "denialsWithoutAlternative": self.denials_without_alternative,
            "effectiveNoopDetaches": self.effective_noop_detaches,
            "rawNoopRequests": self.raw_noop_requests,
            "backgroundRequests": self.background_requests,
            "dedupedBackgroundRequests": self.deduped_background_requests,
            "progressingObservations": self.progressing_observations,
            "progressedCancelled": self.progressed_cancelled,
            "observerCancellations": self.observer_cancellations,
            "policyDenials": self.policy_denials,
            "verifyNudges": self.verify_nudges,
            "verifyLoops": self.verify_loops,
            "wrappedVerifications": self.wrapped_verifications,
            "toolInventories": self.tool_inventories,
        })
    }
}

pub(crate) fn fold_records(records: &[Value]) -> FoldMetrics {
    let mut metrics = FoldMetrics::default();
    let mut cancellations: BTreeSet<String> = BTreeSet::new();
    let mut progressing: BTreeSet<String> = BTreeSet::new();
    let mut detached_waits: BTreeSet<String> = BTreeSet::new();
    let mut requests_by_wait: BTreeMap<String, Vec<(bool, String)>> = BTreeMap::new();
    for record in records {
        match record["record"].as_str().unwrap_or_default() {
            "tool_inventory" => {
                metrics.tool_inventories += 1;
                let tools: BTreeSet<&str> = record["tools"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect();
                for core in CORE_TOOLS {
                    if !tools.contains(core) {
                        metrics
                            .capability_loss
                            .push(format!("inventory missing core tool {core}"));
                    }
                }
            }
            "policy_denial" => {
                metrics.policy_denials += 1;
                let action = record["action"].as_str().unwrap_or_default();
                if CORE_ACTIONS.contains(&action) {
                    metrics
                        .capability_loss
                        .push(format!("denial removes core action {action}"));
                }
                let alternative = &record["alternative"];
                let kind = alternative["kind"].as_str().unwrap_or_default();
                let description = alternative["description"].as_str().unwrap_or_default();
                if kind.trim().is_empty() || description.trim().is_empty() {
                    metrics.denials_without_alternative += 1;
                    metrics
                        .capability_loss
                        .push("denial without structured alternative".to_owned());
                }
            }
            "wait_detached" => {
                detached_waits.insert(record["waitID"].as_str().unwrap_or_default().to_owned());
            }
            "background_request" => {
                metrics.background_requests += 1;
                let noop = record["noop"].as_bool().unwrap_or(false);
                if noop {
                    metrics.raw_noop_requests += 1;
                }
                let wait_id = record["waitID"].as_str().unwrap_or_default().to_owned();
                let session = record["sessionID"].as_str().unwrap_or_default().to_owned();
                requests_by_wait
                    .entry(wait_id)
                    .or_default()
                    .push((noop, session));
            }
            "verify_nudge" => {
                metrics.verify_nudges += 1;
                if record["count"].as_u64().unwrap_or(0) >= 3 {
                    metrics.verify_loops += 1;
                }
            }
            "verification_recorded" => {
                let command = record["command"].as_str().unwrap_or_default();
                let wrapped = ["flock", "timeout", "bash -lc", "sh -c", "xargs"]
                    .iter()
                    .any(|wrapper| command.contains(wrapper));
                if wrapped && command.contains("cargo") && record["status"] == "passed" {
                    metrics.wrapped_verifications += 1;
                }
            }
            "observer_repair" => {
                let kind = record["kind"].as_str().unwrap_or_default();
                if matches!(
                    kind,
                    "cancel_tool" | "restart_subagent" | "compact_context" | "interrupt"
                ) {
                    metrics.observer_cancellations += 1;
                    cancellations
                        .insert(record["targetID"].as_str().unwrap_or_default().to_owned());
                }
            }
            "tool_observation" => {
                if record["progressed"].as_bool() == Some(true) {
                    metrics.progressing_observations += 1;
                    progressing
                        .insert(record["toolCallID"].as_str().unwrap_or_default().to_owned());
                }
            }
            _ => {}
        }
    }
    // Dedupe background requests by wait id, keeping the first effective
    // (non-noop) request, else the first noop request. An effective no-op
    // detach is a wait whose deduped request is noop or that never detached.
    for (wait_id, requests) in &requests_by_wait {
        let effective = requests
            .iter()
            .find(|(noop, _)| !noop)
            .or_else(|| requests.first());
        metrics.deduped_background_requests += 1;
        match effective {
            Some((false, _)) if detached_waits.contains(wait_id) => {}
            Some(_) => metrics.effective_noop_detaches += 1,
            None => {}
        }
    }
    metrics.progressed_cancelled = cancellations.intersection(&progressing).count();
    metrics
}
