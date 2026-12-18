//! Mission plan-node service (`docs/34-mission-runtime.md` §5.1.1, §9.3).
//!
//! Wraps the store DAG repository with generated event ids and timestamps so
//! every upsert/status change is projected through `mission_event`.

use escape_store::{NewPlanNode, PlanNodeRow};
use escape_types::{EventId, PlanNodeStatus, now_millis};

use crate::runtime::{Runtime, RuntimeError};

impl Runtime {
    /// Upserts one plan node after DAG validation and appends
    /// `plan.node.upserted`. The caller supplies the `pln_…` id; the ledger
    /// event id and timestamps are generated here.
    pub async fn upsert_plan_node(&self, node: NewPlanNode) -> Result<PlanNodeRow, RuntimeError> {
        let created = now_millis();
        let event_id = EventId::new().into_inner();
        Ok(self
            .inner
            .config
            .store
            .upsert_plan_node(node, &event_id, created)
            .await?)
    }

    /// Updates one plan node's status and appends `plan.node.status.changed`.
    pub async fn set_plan_node_status(
        &self,
        mission_id: &str,
        node_id: &str,
        status: PlanNodeStatus,
    ) -> Result<PlanNodeRow, RuntimeError> {
        let created = now_millis();
        let event_id = EventId::new().into_inner();
        Ok(self
            .inner
            .config
            .store
            .set_plan_node_status(mission_id, node_id, status, &event_id, created)
            .await?)
    }

    /// Lists plan nodes for a mission in creation order.
    pub async fn list_plan_nodes(
        &self,
        mission_id: &str,
    ) -> Result<Vec<PlanNodeRow>, RuntimeError> {
        Ok(self.inner.config.store.list_plan_nodes(mission_id).await?)
    }
}
